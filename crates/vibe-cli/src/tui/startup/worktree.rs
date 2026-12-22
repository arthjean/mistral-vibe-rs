use std::io::{BufRead, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use vibe_core::llm::AmbientCredentials;
use vibe_core::provider::config::ModelConfig;
use vibe_core::pycompat;

use vibe_core::worktree::{
    ManagedRoot, ManagedWorktree, PreparedWorktree, WorktreeError, WorktreeRepository,
    inspect_worktree_for_cleanup, naming_model, remove_worktree,
};

use crate::Arguments;

use super::{StartupError, startup_io, vibe_home_directory};

impl From<WorktreeError> for StartupError {
    fn from(error: WorktreeError) -> Self {
        match error {
            WorktreeError::InvalidName => Self::InvalidWorktreeName,
            WorktreeError::InvalidBranch { branch } => Self::InvalidWorktreeBranch { branch },
            WorktreeError::ManagedRootEscape {
                target,
                managed_root,
            } => Self::WorktreeManagedRoot {
                target,
                managed_root,
            },
            WorktreeError::RepositoryRequired => Self::WorktreeRepositoryRequired,
            WorktreeError::GitUnavailable(message) => Self::WorktreeGitUnavailable(message),
            WorktreeError::Failed { name, message } => Self::Worktree { name, message },
            WorktreeError::ListFailed { message } => Self::WorktreeListFailed(message),
            WorktreeError::Io { path, source } => Self::Io { path, source },
            error @ (WorktreeError::Git { .. }
            | WorktreeError::Record { .. }
            | WorktreeError::Noted { .. }) => Self::WorktreeRefused(error.to_string()),
        }
    }
}

#[must_use]
pub fn cli_worktree_holder() -> String {
    format!("cli-{}", std::process::id())
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum WorktreeFlag {
    Named(String),
    Auto,
}

impl WorktreeFlag {
    fn from_arguments(arguments: &Arguments) -> Option<Self> {
        match &arguments.worktree {
            None => None,
            Some(None) => Some(Self::Auto),
            Some(Some(name)) if name.is_empty() => None,
            Some(Some(name)) => Some(Self::Named(name.clone())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchWorkspace {
    pub effective_directory: PathBuf,
    pub worktree: Option<PreparedWorktree>,
}

impl LaunchWorkspace {
    pub fn prepare(
        arguments: &mut Arguments,
        narration: &mut impl Write,
    ) -> Result<Self, StartupError> {
        let requested = match &arguments.workdir {
            Some(path) => path.clone(),
            None => std::env::current_dir().map_err(|_| StartupError::WorkingDirectoryGone)?,
        };
        let expanded = vibe_core::platform::expand_home(&requested);
        let base_directory = match canonical_directory(&expanded) {
            Some(directory) => directory,
            None if arguments.workdir.is_some() => {
                return Err(StartupError::WorkdirNotADirectory(absolute_path(&expanded)));
            }
            None => return Err(StartupError::WorkingDirectoryGone),
        };

        let flag = WorktreeFlag::from_arguments(arguments);
        let Some(flag) = flag.filter(|_| !arguments.setup && !arguments.check_upgrade) else {
            resolve_additional_directories(arguments, &base_directory)?;
            arguments.workdir = Some(base_directory.clone());
            return Ok(Self {
                effective_directory: base_directory,
                worktree: None,
            });
        };

        let managed = ManagedRoot::for_vibe_home(&vibe_home_directory(arguments, &base_directory));
        let requested_name = match &flag {
            WorktreeFlag::Named(name) => format!(" {}", pycompat::repr_str(name)),
            WorktreeFlag::Auto => String::new(),
        };
        writeln!(narration, "Preparing worktree{requested_name}...")
            .map_err(|source| startup_io(Path::new("stderr"), source))?;
        let repository = WorktreeRepository::open(&base_directory, &managed)?;
        let worktree = match &flag {
            WorktreeFlag::Named(name) => repository.prepare(name, None)?,
            WorktreeFlag::Auto => {
                let prompt = naming_prompt(arguments);
                let suggested = suggest_worktree_name(arguments, prompt.as_deref());
                repository.prepare_auto(prompt.as_deref(), suggested.as_deref())?
            }
        };
        writeln!(narration, "Using worktree: {}", worktree.path.display())
            .map_err(|source| startup_io(Path::new("stderr"), source))?;
        if let Some(held) = ManagedWorktree::at(&managed, &worktree.root) {
            held.hold(&cli_worktree_holder(), worktree.pending_hold.as_ref())?;
        }
        resolve_additional_directories(arguments, &worktree.path)?;
        arguments.workdir = Some(worktree.path.clone());
        arguments.trust = true;
        Ok(Self {
            effective_directory: worktree.path.clone(),
            worktree: Some(worktree),
        })
    }

    pub fn release_holder(&self) {
        if let Some(worktree) = &self.worktree
            && let Some(managed) = ManagedRoot::containing(&worktree.root)
            && let Some(held) = ManagedWorktree::at(&managed, &worktree.root)
        {
            let _ = held.release_holder(&cli_worktree_holder());
        }
    }
}

fn naming_prompt(arguments: &Arguments) -> Option<String> {
    arguments
        .prompt
        .clone()
        .filter(|prompt| !prompt.is_empty())
        .or_else(|| arguments.initial_prompt.clone())
        .filter(|prompt| !prompt.is_empty())
}

fn suggest_worktree_name(arguments: &Arguments, prompt: Option<&str>) -> Option<String> {
    prompt.filter(|prompt| !prompt.is_empty())?;
    let provider = utility_provider(arguments)?;
    naming_model::suggest_worktree_name_blocking(
        prompt,
        Some(provider.as_ref()),
        Some(&crate::cli_launch_context()),
    )
}

#[must_use]
pub(crate) fn utility_provider(
    arguments: &Arguments,
) -> Option<Arc<dyn vibe_core::engine::CompletionProvider>> {
    let workspace = vibe_app_server::workspace::WorkspaceService::default();
    let mut routing = crate::bootstrap::model_routing(&workspace).ok()?;
    let launch = crate::bootstrap::launch_provider(arguments, &routing).ok()?;
    let mut active = routing
        .model(Some(arguments.model()))
        .unwrap_or_else(|_| ModelConfig::new(arguments.model(), &launch.name));
    active.provider.clone_from(&launch.name);
    routing
        .providers
        .retain(|provider| provider.name != launch.name);
    routing.providers.insert(0, launch);
    routing.models.retain(|model| model.alias != active.alias);
    routing.active_alias = Some(active.alias.clone());
    routing.models.push(active);
    let credentials = Arc::new(AmbientCredentials::new(
        crate::bootstrap::dotenv_values(arguments),
        vibe_core::auth::KeyringStore::native(),
    ));
    naming_model::utility_provider(&routing, credentials)
}

fn resolve_additional_directories(
    arguments: &mut Arguments,
    effective_directory: &Path,
) -> Result<(), StartupError> {
    for directory in &mut arguments.add_directories {
        let typed = directory.display().to_string();
        let expanded = vibe_core::platform::expand_home(directory);
        let candidate = if expanded.is_absolute() {
            expanded
        } else {
            effective_directory.join(expanded)
        };
        *directory =
            canonical_directory(&candidate).ok_or(StartupError::AddDirNotADirectory(typed))?;
    }
    Ok(())
}

fn absolute_path(path: &Path) -> PathBuf {
    let mut resolved = if path.is_absolute() {
        PathBuf::new()
    } else {
        std::env::current_dir().unwrap_or_default()
    };
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupOutcome {
    NotOwned,
    Kept,
    Removed,
    Failed,
}

#[must_use]
pub fn cleanup_is_offered(
    worktree: Option<&PreparedWorktree>,
    prompt: Option<&str>,
    exit_code: Option<u8>,
) -> bool {
    worktree.is_some_and(|worktree| worktree.created)
        && prompt.is_none()
        && matches!(exit_code, None | Some(0))
}

pub fn cleanup_worktree_terminal(
    worktree: PreparedWorktree,
) -> Result<CleanupOutcome, StartupError> {
    cleanup_worktree(
        worktree,
        &mut std::io::stdin().lock(),
        &mut std::io::stderr().lock(),
    )
}

pub fn cleanup_worktree(
    worktree: PreparedWorktree,
    input: &mut impl BufRead,
    output: &mut impl Write,
) -> Result<CleanupOutcome, StartupError> {
    if !worktree.created {
        return Ok(CleanupOutcome::NotOwned);
    }
    let state = match inspect_worktree_for_cleanup(&worktree) {
        Ok(state) => state,
        Err(error) => {
            writeln!(output, "Could not inspect worktree for cleanup: {error}")
                .map_err(|source| startup_io(&worktree.root, source))?;
            return Ok(CleanupOutcome::Kept);
        }
    };
    if !state.is_clean() {
        writeln!(
            output,
            "Worktree {} has {}.",
            pycompat::repr_str(&worktree.name),
            state.reasons().join(", ")
        )
        .map_err(|source| startup_io(&worktree.root, source))?;
        writeln!(
            output,
            "Remove it along with its branch? Worktree changes, untracked files and commits are lost."
        )
        .map_err(|source| startup_io(&worktree.root, source))?;
        if !confirm(
            input,
            output,
            "Remove worktree? [y/N] ",
            &["y", "yes", "remove"],
        )? {
            writeln!(output, "Keeping worktree: {}", worktree.root.display())
                .map_err(|source| startup_io(&worktree.root, source))?;
            return Ok(CleanupOutcome::Kept);
        }
    }

    let delete_branch = if worktree.branch_created {
        true
    } else {
        writeln!(
            output,
            "Branch {} predates this session: Vibe attached it rather than creating it.",
            pycompat::repr_str(&worktree.branch)
        )
        .map_err(|source| startup_io(&worktree.root, source))?;
        confirm(
            input,
            output,
            &format!(
                "Also delete branch {}? [y/N] ",
                pycompat::repr_str(&worktree.branch)
            ),
            &["y", "yes", "delete"],
        )?
    };

    let managed = ManagedRoot::containing(&worktree.root)
        .and_then(|managed| ManagedWorktree::at(&managed, &worktree.root));
    let holder = cli_worktree_holder();
    let others = managed.as_ref().map_or(0, |managed| {
        managed
            .holders()
            .iter()
            .filter(|held| **held != holder)
            .count()
    });
    if others > 0 {
        writeln!(
            output,
            "Keeping worktree {}: in use by {others} other session(s)",
            worktree.root.display()
        )
        .map_err(|source| startup_io(&worktree.root, source))?;
        return Ok(CleanupOutcome::Kept);
    }

    writeln!(output, "Removing worktree: {}", worktree.root.display())
        .map_err(|source| startup_io(&worktree.root, source))?;
    if let Err(error) = remove_worktree(&worktree, delete_branch) {
        writeln!(output, "Could not remove worktree: {error}")
            .map_err(|source| startup_io(&worktree.root, source))?;
        return Ok(CleanupOutcome::Failed);
    }
    if let Some(managed) = &managed {
        managed.forget();
    }
    writeln!(output, "Removed worktree: {}", worktree.root.display())
        .map_err(|source| startup_io(&worktree.root, source))?;
    if !delete_branch {
        writeln!(output, "Kept branch: {}", worktree.branch)
            .map_err(|source| startup_io(&worktree.root, source))?;
    }
    Ok(CleanupOutcome::Removed)
}

fn confirm(
    input: &mut impl BufRead,
    output: &mut impl Write,
    prompt: &str,
    accepted: &[&str],
) -> Result<bool, StartupError> {
    write!(output, "{prompt}").map_err(|source| startup_io(Path::new("stderr"), source))?;
    output
        .flush()
        .map_err(|source| startup_io(Path::new("stderr"), source))?;
    let mut answer = String::new();
    let read = input
        .read_line(&mut answer)
        .map_err(|source| startup_io(Path::new("stdin"), source))?;
    if read == 0 {
        writeln!(output).map_err(|source| startup_io(Path::new("stderr"), source))?;
        return Ok(false);
    }
    Ok(accepted.contains(&answer.trim().to_ascii_lowercase().as_str()))
}

fn canonical_directory(path: &Path) -> Option<PathBuf> {
    let canonical = vibe_core::platform::canonicalize(path).ok()?;
    canonical.is_dir().then_some(canonical)
}

#[cfg(test)]
mod worktree_tests;
