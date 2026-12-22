use std::cell::OnceCell;
use std::fs;
use std::path::{Path, PathBuf};

use crate::platform::resolve_lenient;

mod error;
pub mod fetch;
pub(crate) mod git;
pub mod lifecycle;
mod managed;
mod naming;
pub mod naming_model;
mod paths;
mod record;
mod slug_table;

pub use error::WorktreeError;
pub use paths::is_portable_worktree_name;
use paths::{
    managed_worktree_root_in, path_text, target_cwd, validate_existing_worktree,
    validate_listed_worktree, validate_worktree_name,
};

pub use git::BranchChanges;

#[must_use]
pub fn trusted_git_executable(cwd: &Path) -> Option<PathBuf> {
    git::git_executable(cwd).ok()
}

#[must_use]
pub fn checkout_base_branch(working_dir: &Path) -> Option<String> {
    git::GitRepo::at(working_dir).ok()?.base_branch()
}
pub use managed::{
    ManagedWorktree, RetainedRepositoryMapping, SNAPSHOT_REF_PREFIX, WorktreeRelease,
    WorktreeReleaseOutcome,
};
pub use naming::{
    MAX_WORKTREE_NAME_LENGTH, random_slug, worktree_name_from_text, worktree_name_with_suffix,
};
pub use record::{
    CLAIMS_DIR_NAME, PendingSessionHold, PruneLock, WorktreeClaim, WorktreeRecord,
    WorktreeRecoveryRecord, managed_bucket_name,
};

use git::{DEFAULT_REMOTE, GitRepo, RepoPaths};

#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod managed_tests;
#[cfg(test)]
mod naming_tests;
#[cfg(test)]
mod worktree_parity_tests;
#[cfg(test)]
mod worktree_tests;

const MANAGED_DIRECTORY: &str = "worktrees";

const REPOSITORY_DIGEST_LENGTH: usize = 12;

pub const AUTO_WORKTREE_BRANCH_PREFIX: &str = "vibe/";

const MAX_AUTO_WORKTREE_ATTEMPTS: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ManagedRoot {
    path: PathBuf,
}

impl ManagedRoot {
    #[must_use]
    pub fn for_vibe_home(vibe_home: &Path) -> Self {
        Self {
            path: managed_worktrees_root(vibe_home),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn claims(&self) -> PathBuf {
        self.path.join(CLAIMS_DIR_NAME)
    }

    #[must_use]
    pub fn containing(worktree_root: &Path) -> Option<Self> {
        let path = worktree_root.parent()?.parent()?;
        Some(Self {
            path: path.to_path_buf(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedWorktree {
    pub name: String,
    pub branch: String,
    pub root: PathBuf,
    pub path: PathBuf,
    pub repo_root: PathBuf,
    pub base_commit: String,
    pub created: bool,
    pub branch_created: bool,
    pub pending_hold: Option<PendingSessionHold>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutStatus {
    pub root: PathBuf,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub repo_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedWorktree {
    pub name: String,
    pub branch: String,
    pub root: PathBuf,
    pub path: PathBuf,
    pub repo_root: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeCleanupState {
    pub has_uncommitted_changes: bool,
    pub has_untracked_files: bool,
    pub new_commit_count: u64,
}

impl WorktreeCleanupState {
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        !self.has_uncommitted_changes && !self.has_untracked_files && self.new_commit_count == 0
    }

    #[must_use]
    pub fn reasons(&self) -> Vec<String> {
        let mut reasons = Vec::new();
        if self.has_uncommitted_changes {
            reasons.push("uncommitted changes".to_owned());
        }
        if self.has_untracked_files {
            reasons.push("untracked files".to_owned());
        }
        if self.new_commit_count > 0 {
            let noun = if self.new_commit_count == 1 {
                "commit"
            } else {
                "commits"
            };
            reasons.push(format!(
                "{} {noun} added during this session",
                self.new_commit_count
            ));
        }
        reasons
    }
}

#[derive(Debug)]
pub struct WorktreeRepository {
    git: GitRepo,
    base: PathBuf,
    managed: ManagedRoot,
    paths: OnceCell<RepoPaths>,
}

impl WorktreeRepository {
    pub fn open(base: &Path, managed: &ManagedRoot) -> Result<Self, WorktreeError> {
        Self::open_at(base, None, managed)
    }

    pub fn open_at(
        base: &Path,
        repository_root: Option<&Path>,
        managed: &ManagedRoot,
    ) -> Result<Self, WorktreeError> {
        let git = GitRepo::open(repository_root.unwrap_or(base))?;
        Ok(Self {
            git,
            base: base.to_path_buf(),
            managed: managed.clone(),
            paths: OnceCell::new(),
        })
    }

    #[must_use]
    pub fn bucket_for(base: &Path, managed: &ManagedRoot) -> Option<String> {
        Self::open(base, managed).ok()?.bucket().ok()
    }

    fn paths(&self) -> Result<&RepoPaths, WorktreeError> {
        if let Some(paths) = self.paths.get() {
            return Ok(paths);
        }
        let paths = self.git.paths()?;
        Ok(self.paths.get_or_init(|| paths))
    }

    pub fn root(&self) -> Result<PathBuf, WorktreeError> {
        Ok(self.paths()?.repo_root.clone())
    }

    pub fn bucket(&self) -> Result<String, WorktreeError> {
        let paths = self.paths()?;
        Ok(managed_bucket_name(&paths.repo_root, &paths.common_git_dir))
    }

    pub fn worktree_root(&self) -> Result<PathBuf, WorktreeError> {
        let paths = self.paths()?;
        managed_worktree_root_in(&self.managed, &paths.repo_root, &paths.common_git_dir)
    }

    fn relative_base(&self) -> Result<PathBuf, WorktreeError> {
        self.git.relative_base(&self.base)
    }

    #[must_use]
    pub fn repository_counterpart(&self) -> Option<PathBuf> {
        let root = self.root().ok()?;
        let relative = self.relative_base().ok()?;
        target_cwd(&root, &relative, "counterpart").ok()
    }

    pub fn repository_mapped_cwd(&self) -> Result<PathBuf, WorktreeError> {
        let root = self.root()?;
        let relative = self.relative_base()?;
        if relative.as_os_str().is_empty() {
            return Ok(root);
        }
        Ok(root.join(relative))
    }

    #[must_use]
    pub fn branch(&self) -> Option<String> {
        self.git.branch()
    }

    pub fn prepare(
        &self,
        name: &str,
        branch: Option<&str>,
    ) -> Result<PreparedWorktree, WorktreeError> {
        validate_worktree_name(name)?;
        let branch = branch.unwrap_or(name);
        self.git.validate_branch(branch)?;
        let paths = self.paths()?.clone();
        let target = self.worktree_root()?.join(name);
        let bucket = self.bucket()?;
        let claim = WorktreeClaim::new(&self.managed, &bucket, name);
        if claim.has_recovery() && !target.exists() {
            return Err(WorktreeError::failed(
                name,
                "the name is reserved by a retained session snapshot",
            ));
        }

        match create_directory(&target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                let pending_hold = ManagedWorktree::new(claim).hold_for_attachment()?;
                let reused = validate_existing_worktree(&target, branch, &paths.common_git_dir)
                    .and_then(|()| {
                        self.build_prepared(
                            name,
                            branch,
                            &target,
                            false,
                            false,
                            pending_hold.clone(),
                        )
                    });
                if reused.is_err()
                    && let Some(hold) = &pending_hold
                {
                    hold.release();
                }
                return reused;
            }
            Err(error) => {
                return Err(WorktreeError::failed(
                    name,
                    format!(
                        "failed to claim worktree directory `{}`: {error}",
                        target.display()
                    ),
                ));
            }
        }

        let branch_created = !self.git.branch_exists(branch)?;
        let record = WorktreeRecord::new(name, branch, &paths.repo_root, branch_created);
        record_starting_claim(&claim, &record, &target)?;
        self.create(&claim, &record, &target, branch_created, None)
    }

    pub fn prepare_auto(
        &self,
        prompt: Option<&str>,
        suggested: Option<&str>,
    ) -> Result<PreparedWorktree, WorktreeError> {
        let repo_root = self.root()?;
        let (name, branch, target) =
            self.claim_auto_name(&auto_worktree_name(prompt, suggested))?;
        let claim = WorktreeClaim::new(&self.managed, &self.bucket()?, &name);
        let record = WorktreeRecord::new(&name, &branch, &repo_root, true);
        record_starting_claim(&claim, &record, &target)?;
        self.create(&claim, &record, &target, true, None)
    }

    #[must_use]
    pub fn status(&self) -> CheckoutStatus {
        CheckoutStatus {
            root: resolve_lenient(self.git.working_dir()),
            branch: self.git.branch(),
            base_branch: self.git.base_branch(),
            repo_url: self.git.remote_url(),
        }
    }

    pub fn checkouts(&self) -> Result<Vec<(PathBuf, Option<String>)>, WorktreeError> {
        Ok(self
            .git
            .records()?
            .into_iter()
            .map(|record| (resolve_lenient(&record.root), record.branch))
            .collect())
    }

    pub fn linked(&self) -> Result<Vec<LinkedWorktree>, WorktreeError> {
        let relative_base = self.relative_base()?;
        let records = self.git.records()?;
        let repo_root = self.root()?;
        let mut linked = Vec::new();
        for record in records.into_iter().skip(1) {
            let (Some(branch), false) = (record.branch, record.prunable) else {
                continue;
            };
            if validate_listed_worktree(&record.root).is_err() {
                continue;
            }
            let root = resolve_lenient(&record.root);
            let Ok(path) = target_cwd(&root, &relative_base, "list") else {
                continue;
            };
            let name = root
                .file_name()
                .map(|value| value.to_string_lossy().into_owned())
                .unwrap_or_default();
            linked.push(LinkedWorktree {
                name,
                branch,
                root,
                path,
                repo_root: repo_root.clone(),
            });
        }
        linked.sort_by(|left, right| {
            left.path
                .to_string_lossy()
                .cmp(&right.path.to_string_lossy())
        });
        Ok(linked)
    }

    #[must_use]
    pub fn changes_on(&self, branch: &str) -> Option<BranchChanges> {
        self.git.changes_on(branch)
    }

    fn base_ref(&self) -> Option<String> {
        let reference = self.git.remote_default_branch_ref(DEFAULT_REMOTE)?;
        let (remote, branch) = reference
            .split_once('/')
            .unwrap_or((reference.as_str(), ""));
        if let Err(error) = fetch::fetch_branch(&self.git, remote, branch) {
            crate::observability::log(
                crate::observability::LogLevel::Warning,
                &format!("Could not refresh {reference} before branching: {error}"),
            );
        }
        Some(reference)
    }

    fn create(
        &self,
        claim: &WorktreeClaim,
        record: &WorktreeRecord,
        target: &Path,
        branch_created: bool,
        start_point: Option<&str>,
    ) -> Result<PreparedWorktree, WorktreeError> {
        let branch = record.branch.as_str();
        let base = match start_point {
            Some(start) => Some(start.to_owned()),
            None if branch_created => self.base_ref(),
            None => None,
        };
        if let Err(error) = self
            .git
            .add_worktree(target, branch, branch_created, base.as_deref())
        {
            self.discard_claim(target, branch, branch_created);
            return Err(error);
        }
        let prepared =
            match self.build_prepared(&record.name, branch, target, true, branch_created, None) {
                Ok(prepared) => prepared,
                Err(error) => {
                    return Err(
                        match self.clean_up_failed_prepare(target, branch, branch_created) {
                            Some(note) => WorktreeError::Noted {
                                name: record.name.clone(),
                                source: Box::new(error),
                                note,
                            },
                            None => error,
                        },
                    );
                }
            };
        let mut completed = record.clone();
        completed.base_commit = Some(prepared.base_commit.clone());
        claim.write(&completed)?;
        Ok(prepared)
    }

    pub(crate) fn restore(
        &self,
        claim: &WorktreeClaim,
        recovery: &WorktreeRecoveryRecord,
    ) -> Result<PreparedWorktree, WorktreeError> {
        if claim.bucket != self.bucket()? || claim.name != recovery.name {
            return Err(WorktreeError::failed(
                &claim.name,
                "the recovery metadata does not match its repository",
            ));
        }
        let target = self.worktree_root()?.join(&claim.name);
        claim.mark_starting().map_err(|_| {
            WorktreeError::failed(
                &claim.name,
                format!(
                    "a restore is already in progress for `{}`",
                    target.display()
                ),
            )
        })?;

        let mut reserved = false;
        let reservation = (|| {
            let branch = self.available_recovery_branch(&recovery.branch)?;
            let record = WorktreeRecord::new(&claim.name, &branch, &self.root()?, true);
            match create_directory(&target) {
                Ok(()) => reserved = true,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    return Err(WorktreeError::failed(
                        &claim.name,
                        format!("cannot restore into occupied path `{}`", target.display()),
                    ));
                }
                Err(error) => {
                    return Err(WorktreeError::failed(
                        &claim.name,
                        format!("failed to reserve `{}`: {error}", target.display()),
                    ));
                }
            }
            claim.write(&record)?;
            Ok(record)
        })();
        let record = match reservation {
            Ok(record) => record,
            Err(error) => {
                claim.finish_starting();
                if reserved {
                    let _ = fs::remove_dir(&target);
                }
                return Err(error);
            }
        };
        self.create(claim, &record, &target, true, Some(&recovery.snapshot_ref))
            .inspect_err(|_| claim.finish_starting())
    }

    fn available_recovery_branch(&self, preferred: &str) -> Result<String, WorktreeError> {
        if !self.git.branch_exists(preferred)? {
            return Ok(preferred.to_owned());
        }
        let base = format!("{preferred}-restored");
        for suffix in 1..=MAX_AUTO_WORKTREE_ATTEMPTS {
            let candidate = if suffix == 1 {
                base.clone()
            } else {
                format!("{base}-{suffix}")
            };
            if !self.git.branch_exists(&candidate)? {
                return Ok(candidate);
            }
        }
        Err(WorktreeError::failed(
            preferred,
            "no unused recovery branch name was found",
        ))
    }

    fn build_prepared(
        &self,
        name: &str,
        branch: &str,
        target: &Path,
        created: bool,
        branch_created: bool,
        pending_hold: Option<PendingSessionHold>,
    ) -> Result<PreparedWorktree, WorktreeError> {
        let path = target_cwd(target, &self.relative_base()?, name)?;
        let repo_root = self.root()?;
        let base_commit = GitRepo::at(target)?.head_commit()?;
        Ok(PreparedWorktree {
            name: name.to_owned(),
            branch: branch.to_owned(),
            root: target.to_path_buf(),
            path,
            repo_root,
            base_commit,
            created,
            branch_created,
            pending_hold,
        })
    }

    fn claim_auto_name(&self, base_name: &str) -> Result<(String, String, PathBuf), WorktreeError> {
        let worktree_root = self.worktree_root()?;
        let bucket = self.bucket()?;
        for name in auto_worktree_candidates(base_name) {
            let branch = format!("{AUTO_WORKTREE_BRANCH_PREFIX}{name}");
            let claim = WorktreeClaim::new(&self.managed, &bucket, &name);
            if self.git.branch_exists(&branch)? || claim.has_recovery() {
                continue;
            }
            let target = worktree_root.join(&name);
            match create_directory(&target) {
                Ok(()) => return Ok((name, branch, target)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(WorktreeError::failed(
                        &name,
                        format!(
                            "failed to claim worktree directory `{}`: {error}",
                            target.display()
                        ),
                    ));
                }
            }
        }
        Err(WorktreeError::failed(
            base_name,
            format!(
                "no unused worktree name was found after {MAX_AUTO_WORKTREE_ATTEMPTS} attempts"
            ),
        ))
    }

    fn discard_claim(&self, target: &Path, branch: &str, branch_created: bool) {
        delete_record_for(&self.managed, target);
        let _ = fs::remove_dir(target);
        if branch_created {
            let _ = self.git.delete_branch(branch, false);
        }
    }

    fn clean_up_failed_prepare(
        &self,
        target: &Path,
        branch: &str,
        branch_created: bool,
    ) -> Option<String> {
        delete_record_for(&self.managed, target);
        let cleaned = self.git.remove_worktree(target).and_then(|()| {
            if branch_created {
                self.git.delete_branch(branch, true)
            } else {
                Ok(())
            }
        });
        cleaned.err().map(|error| {
            format!(
                "failed to clean up worktree `{}` after the preparation failed: {error}",
                target
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default()
            )
        })
    }
}

fn record_starting_claim(
    claim: &WorktreeClaim,
    record: &WorktreeRecord,
    target: &Path,
) -> Result<(), WorktreeError> {
    let started = claim.mark_starting().and_then(|()| claim.write(record));
    if started.is_err() {
        claim.delete();
        let _ = fs::remove_dir(target);
    }
    started
}

fn delete_record_for(managed: &ManagedRoot, target: &Path) {
    if let Some(claim) = WorktreeClaim::locate(managed, target) {
        claim.delete();
    }
}

fn create_directory(target: &Path) -> std::io::Result<()> {
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::create_dir(target)
}

#[must_use]
pub fn auto_worktree_name(prompt: Option<&str>, suggested: Option<&str>) -> String {
    [suggested, prompt]
        .into_iter()
        .flatten()
        .map(worktree_name_from_text)
        .find(|name| is_portable_worktree_name(name))
        .unwrap_or_else(random_slug)
}

fn auto_worktree_candidates(base_name: &str) -> impl Iterator<Item = String> + '_ {
    std::iter::once(base_name.to_owned()).chain(
        (2..=MAX_AUTO_WORKTREE_ATTEMPTS)
            .map(move |suffix| worktree_name_with_suffix(base_name, suffix)),
    )
}

pub fn prepare_worktree(
    name: &str,
    base: &Path,
    vibe_home: &Path,
    branch: Option<&str>,
) -> Result<PreparedWorktree, WorktreeError> {
    WorktreeRepository::open(base, &ManagedRoot::for_vibe_home(vibe_home))?.prepare(name, branch)
}

pub fn list_linked_worktrees(base: &Path) -> Result<Vec<LinkedWorktree>, WorktreeError> {
    let unused = ManagedRoot {
        path: PathBuf::new(),
    };
    WorktreeRepository::open(base, &unused)?.linked()
}

impl PreparedWorktree {
    pub fn inspect_for_cleanup(&self) -> Result<WorktreeCleanupState, WorktreeError> {
        let inspect = |error: WorktreeError| {
            WorktreeError::failed(
                &self.name,
                format!("failed to inspect the worktree: {error}"),
            )
        };
        let repo = GitRepo::at(&self.root)?;
        let status = repo
            .stdout(
                ["status", "--porcelain", "--untracked-files=all"],
                &self.name,
            )
            .map_err(inspect)?;
        let range = format!("{}..HEAD", self.base_commit);
        let new_commit_count = repo
            .stdout(["rev-list", "--count", range.as_str()], &self.name)
            .map_err(inspect)?
            .parse::<u64>()
            .map_err(|error| {
                WorktreeError::failed(&self.name, format!("invalid commit count: {error}"))
            })?;
        Ok(WorktreeCleanupState {
            has_uncommitted_changes: status.lines().any(|line| !line.starts_with("??")),
            has_untracked_files: status.lines().any(|line| line.starts_with("??")),
            new_commit_count,
        })
    }

    pub fn remove(&self, delete_branch: bool) -> Result<(), WorktreeError> {
        let removal = |error: WorktreeError| {
            WorktreeError::failed(
                &self.name,
                format!("failed to remove the worktree: {error}"),
            )
        };
        let repo = GitRepo::at(&self.repo_root)?;
        repo.remove_worktree(&self.root).map_err(removal)?;
        if delete_branch {
            repo.delete_branch(&self.branch, true).map_err(removal)?;
        }
        Ok(())
    }
}

pub fn inspect_worktree_for_cleanup(
    worktree: &PreparedWorktree,
) -> Result<WorktreeCleanupState, WorktreeError> {
    worktree.inspect_for_cleanup()
}

pub fn remove_worktree(
    worktree: &PreparedWorktree,
    delete_branch: bool,
) -> Result<(), WorktreeError> {
    worktree.remove(delete_branch)
}

#[must_use]
pub fn managed_worktrees_root(vibe_home: &Path) -> PathBuf {
    resolve_lenient(&vibe_home.join(MANAGED_DIRECTORY))
}
