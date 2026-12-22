use std::collections::{BTreeSet, HashMap};
use std::fs::{self, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use crate::atomic_file;
use crate::platform::{resolve_lenient, strip_verbatim_prefix};
use crate::sync::lock;

pub const TRUST_FILE: &str = "trusted_folders.toml";

const AGENTS_MD: &str = "AGENTS.md";
const VIBE_DIRECTORY: &str = ".vibe";
const AGENTS_DIRECTORY: &str = ".agents";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    Trusted,
    Session,
    Untrusted,
}

impl TrustStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Session => "session",
            Self::Untrusted => "untrusted",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceTrustDecision {
    TrustRepository,
    TrustDirectory,
    TrustSession,
    Decline,
}

impl WorkspaceTrustDecision {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TrustRepository => "trust_repo",
            Self::TrustDirectory => "trust_cwd",
            Self::TrustSession => "trust_session",
            Self::Decline => "decline",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::TrustRepository,
            Self::TrustDirectory,
            Self::TrustSession,
            Self::Decline,
        ]
        .into_iter()
        .find(|decision| decision.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceTrustPrompt {
    pub cwd: PathBuf,
    pub repo_root: Option<PathBuf>,
    pub detected_files: Vec<String>,
    pub repo_detected_files: Vec<String>,
    pub offer_repo_trust: bool,
    pub repo_explicitly_untrusted: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("`{0}` is not a decision this prompt offers")]
    Unsupported(&'static str),
    #[error("the trust file could not be written: {0}")]
    Io(#[from] io::Error),
}

#[derive(Debug)]
struct Folders {
    path: PathBuf,
    trusted: Vec<String>,
    untrusted: Vec<String>,
    session: Vec<String>,
}

impl Folders {
    fn load(path: PathBuf) -> Self {
        let mut folders = Self {
            path,
            trusted: Vec::new(),
            untrusted: Vec::new(),
            session: Vec::new(),
        };
        if !folders.path.is_file() {
            folders.save_quietly();
            return folders;
        }
        match fs::read_to_string(&folders.path)
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
        {
            Some(table) => {
                folders.trusted = strings(table.get("trusted"));
                folders.untrusted = strings(table.get("untrusted"));
            }
            None => folders.save_quietly(),
        }
        folders
    }

    fn save_quietly(&self) {
        if let Err(error) = self.save() {
            crate::observability::log(
                crate::observability::LogLevel::Warning,
                &format!(
                    "Failed to write the trust file {}: {error}",
                    self.path.display()
                ),
            );
        }
    }

    fn save(&self) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        if !self.path.exists() {
            atomic_file::open_private_for_rewrite(&self.path)?;
        }
        let rendered = render(&self.trusted, &self.untrusted);
        let written = OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&self.path)
            .and_then(|mut file| file.write_all(rendered.as_bytes()));
        if let Err(error) = written {
            crate::observability::log(
                crate::observability::LogLevel::Debug,
                &format!(
                    "Failed to write the trust file {}: {error}",
                    self.path.display()
                ),
            );
        }
        Ok(())
    }

    fn closest_decision(&self, path: &Path) -> Option<(bool, PathBuf)> {
        let resolved = resolve(path);
        resolved.ancestors().find_map(|candidate| {
            self.decision_at_normalized(&candidate.to_string_lossy())
                .map(|trusted| (trusted, candidate.to_path_buf()))
        })
    }

    fn decision_at_normalized(&self, candidate: &str) -> Option<bool> {
        if self.trusted.iter().any(|path| path == candidate)
            || self.session.iter().any(|path| path == candidate)
        {
            Some(true)
        } else if self.untrusted.iter().any(|path| path == candidate) {
            Some(false)
        } else {
            None
        }
    }

    fn trust_status(&self, path: &Path) -> TrustStatus {
        let resolved = resolve(path);
        for candidate in resolved.ancestors() {
            let candidate = candidate.to_string_lossy();
            let listed = |list: &[String]| list.iter().any(|path| *path == candidate);
            if listed(&self.session) {
                return TrustStatus::Session;
            }
            if listed(&self.trusted) {
                return TrustStatus::Trusted;
            }
            if listed(&self.untrusted) {
                return TrustStatus::Untrusted;
            }
        }
        TrustStatus::Untrusted
    }

    fn add(&mut self, path: &Path, trusted: bool) -> io::Result<()> {
        let normalized = normalize(path);
        let (keep, drop) = if trusted {
            (&mut self.trusted, &mut self.untrusted)
        } else {
            (&mut self.untrusted, &mut self.trusted)
        };
        if !keep.contains(&normalized) {
            keep.push(normalized.clone());
        }
        if let Some(index) = drop.iter().position(|candidate| *candidate == normalized) {
            drop.remove(index);
        }
        self.save()
    }
}

fn strings(value: Option<&toml::Value>) -> Vec<String> {
    value
        .and_then(toml::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(ToOwned::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn render(trusted: &[String], untrusted: &[String]) -> String {
    let list = |items: &[String]| {
        toml::Value::Array(items.iter().cloned().map(toml::Value::String).collect())
    };
    let mut document = toml::Table::new();
    document.insert("trusted".to_owned(), list(trusted));
    document.insert("untrusted".to_owned(), list(untrusted));
    crate::config::encode_document(&document)
}

static STORES: LazyLock<Mutex<HashMap<PathBuf, Arc<Mutex<Folders>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone)]
pub struct TrustStore {
    folders: Arc<Mutex<Folders>>,
}

impl TrustStore {
    #[must_use]
    pub fn for_vibe_home(vibe_home: &Path) -> Self {
        let path = vibe_home.join(TRUST_FILE);
        let mut stores = lock(&STORES);
        let folders = stores
            .entry(path.clone())
            .or_insert_with(|| Arc::new(Mutex::new(Folders::load(path))))
            .clone();
        Self { folders }
    }

    fn with<T>(&self, read: impl FnOnce(&mut Folders) -> T) -> T {
        read(&mut lock(&self.folders))
    }

    #[must_use]
    pub fn settings_path(&self) -> PathBuf {
        self.with(|folders| folders.path.clone())
    }

    #[must_use]
    pub fn is_trusted(&self, path: &Path) -> Option<bool> {
        self.with(|folders| folders.closest_decision(path).map(|(trusted, _)| trusted))
    }

    #[must_use]
    pub fn trust_status(&self, path: &Path) -> TrustStatus {
        self.with(|folders| folders.trust_status(path))
    }

    #[must_use]
    pub fn is_explicitly_untrusted(&self, path: &Path) -> bool {
        let normalized = normalize(path);
        self.with(|folders| folders.untrusted.contains(&normalized))
    }

    #[must_use]
    pub fn decision_at(&self, path: &Path) -> Option<bool> {
        let normalized = normalize(path);
        self.with(|folders| folders.decision_at_normalized(&normalized))
    }

    #[must_use]
    pub fn find_trust_root(&self, path: &Path) -> Option<PathBuf> {
        self.with(|folders| match folders.closest_decision(path) {
            Some((true, root)) => Some(root),
            _ => None,
        })
    }

    pub fn add_trusted(&self, path: &Path) -> io::Result<()> {
        self.with(|folders| folders.add(path, true))
    }

    pub fn add_untrusted(&self, path: &Path) -> io::Result<()> {
        self.with(|folders| folders.add(path, false))
    }

    pub fn trust_for_session(&self, path: &Path) {
        let normalized = normalize(path);
        self.with(|folders| folders.session.push(normalized));
    }

    pub fn revoke_session_trust(&self, path: &Path) {
        let normalized = normalize(path);
        self.with(|folders| {
            if let Some(index) = folders
                .session
                .iter()
                .position(|candidate| *candidate == normalized)
            {
                folders.session.remove(index);
            }
        });
    }
}

#[must_use]
pub fn resolve(path: &Path) -> PathBuf {
    let expanded = crate::platform::expand_home(path);
    let absolute = std::path::absolute(&expanded).unwrap_or(expanded);
    let resolved = resolve_lenient(&absolute);
    PathBuf::from(strip_verbatim_prefix(&resolved.to_string_lossy()))
}

fn normalize(path: &Path) -> String {
    resolve(path).to_string_lossy().into_owned()
}

fn home() -> Option<PathBuf> {
    crate::platform::user_home()
}

fn is_strict_ancestor(ancestor: &Path, path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .any(|candidate| candidate == ancestor)
}

#[must_use]
pub fn has_agents_md_file(path: &Path) -> bool {
    path.join(AGENTS_MD).is_file()
}

#[must_use]
pub fn local_config_dirs(root: &Path) -> Vec<PathBuf> {
    let resolved = resolve(root);
    let mut found = Vec::new();
    let vibe = resolved.join(VIBE_DIRECTORY);
    if vibe.is_dir()
        && (["tools", "skills", "plugins", "agents", "prompts"]
            .iter()
            .any(|name| vibe.join(name).is_dir())
            || vibe.join("config.toml").is_file())
    {
        found.push(vibe);
    }
    let agents = resolved.join(AGENTS_DIRECTORY);
    if agents.is_dir() && agents.join("skills").is_dir() {
        found.push(agents);
    }
    found
}

#[must_use]
pub fn find_git_repo_ancestor(path: &Path) -> Option<PathBuf> {
    let resolved = resolve(path);
    let home = home().map(|home| resolve(&home));
    resolved
        .ancestors()
        .take_while(|candidate| Some(*candidate) != home.as_deref() && candidate.parent().is_some())
        .find(|candidate| {
            let git = candidate.join(".git");
            git.is_dir() && git.join("HEAD").is_file()
        })
        .map(Path::to_path_buf)
}

#[must_use]
pub fn find_trustable_files(path: &Path) -> Vec<String> {
    let resolved = resolve(path);
    let mut found = Vec::new();
    if has_agents_md_file(path) {
        found.push(AGENTS_MD.to_owned());
    }
    for directory in local_config_dirs(path) {
        if let Ok(relative) = directory.strip_prefix(&resolved) {
            let label = format!("{}/", relative.to_string_lossy());
            if !found.contains(&label) {
                found.push(label);
            }
        }
    }
    found.sort();
    found
}

#[must_use]
pub fn find_repo_trustable_files_for_cwd(cwd: &Path, repo_root: Option<&Path>) -> Vec<String> {
    let Some(repo_root) = repo_root else {
        return Vec::new();
    };
    let cwd = resolve(cwd);
    let repo_root = resolve(repo_root);
    if !is_strict_ancestor(&repo_root, &cwd) {
        return Vec::new();
    }
    let mut found = find_trustable_files(&repo_root)
        .into_iter()
        .collect::<BTreeSet<_>>();
    for directory in cwd.ancestors().skip(1) {
        if directory == repo_root {
            break;
        }
        if has_agents_md_file(directory)
            && let Ok(relative) = directory.join(AGENTS_MD).strip_prefix(&repo_root)
        {
            found.insert(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    found.into_iter().collect()
}

#[must_use]
pub fn find_untrusted_config_dirs(cwd: &Path, store: &TrustStore) -> Vec<PathBuf> {
    let cwd = resolve(cwd);
    if store.is_trusted(&cwd) != Some(true) {
        return Vec::new();
    }
    let mut found = local_config_dirs(&cwd)
        .into_iter()
        .filter(|directory| store.is_explicitly_untrusted(directory))
        .collect::<Vec<_>>();
    found.sort_by(|left, right| left.to_string_lossy().cmp(&right.to_string_lossy()));
    found
}

#[must_use]
pub fn build_trust_prompt(
    cwd: &Path,
    include_explicitly_untrusted: bool,
    store: &TrustStore,
) -> Option<WorkspaceTrustPrompt> {
    let resolved_cwd = resolve(cwd);
    if home().map(|home| resolve(&home)).as_deref() == Some(resolved_cwd.as_path()) {
        return None;
    }
    if store.is_trusted(cwd) == Some(true) {
        return None;
    }
    if !include_explicitly_untrusted && store.is_explicitly_untrusted(cwd) {
        return None;
    }
    let repo_root = find_git_repo_ancestor(cwd);
    let detected_files = find_trustable_files(cwd);
    let repo_detected_files = find_repo_trustable_files_for_cwd(cwd, repo_root.as_deref());
    if detected_files.is_empty() && repo_detected_files.is_empty() {
        return None;
    }
    let offer_repo_trust = repo_root.as_deref().is_some_and(|root| {
        is_strict_ancestor(root, &resolved_cwd)
            && store.is_trusted(root) != Some(true)
            && (include_explicitly_untrusted || !store.is_explicitly_untrusted(root))
    });
    let repo_explicitly_untrusted = repo_root
        .as_deref()
        .is_some_and(|root| store.is_explicitly_untrusted(root));
    Some(WorkspaceTrustPrompt {
        cwd: cwd.to_path_buf(),
        repo_root,
        detected_files,
        repo_detected_files,
        offer_repo_trust,
        repo_explicitly_untrusted,
    })
}

#[must_use]
pub fn available_decisions(
    prompt: &WorkspaceTrustPrompt,
    include_session: bool,
) -> Vec<WorkspaceTrustDecision> {
    let mut decisions = Vec::with_capacity(4);
    if prompt.offer_repo_trust {
        decisions.push(WorkspaceTrustDecision::TrustRepository);
    }
    decisions.push(WorkspaceTrustDecision::TrustDirectory);
    if include_session {
        decisions.push(WorkspaceTrustDecision::TrustSession);
    }
    decisions.push(WorkspaceTrustDecision::Decline);
    decisions
}

pub fn apply_decision(
    prompt: &WorkspaceTrustPrompt,
    decision: WorkspaceTrustDecision,
    store: &TrustStore,
) -> Result<(), TrustError> {
    match decision {
        WorkspaceTrustDecision::TrustRepository => match &prompt.repo_root {
            Some(root) if prompt.offer_repo_trust => store.add_trusted(root)?,
            _ => return Err(TrustError::Unsupported(decision.as_str())),
        },
        WorkspaceTrustDecision::TrustDirectory => store.add_trusted(&prompt.cwd)?,
        WorkspaceTrustDecision::TrustSession => store.trust_for_session(&prompt.cwd),
        WorkspaceTrustDecision::Decline => store.add_untrusted(&prompt.cwd)?,
    }
    Ok(())
}

#[must_use]
pub fn project_config_trusted(
    store: &TrustStore,
    config_file: &Path,
    working_directory: &Path,
    working_directory_trusted: bool,
) -> bool {
    let Some(directory) = config_file.parent() else {
        return false;
    };
    if let Some(decided) = store.decision_at(directory) {
        return decided;
    }
    if directory.parent() == Some(working_directory) {
        return working_directory_trusted;
    }
    store.is_trusted(directory) == Some(true)
}

#[cfg(test)]
mod trust_tests;
