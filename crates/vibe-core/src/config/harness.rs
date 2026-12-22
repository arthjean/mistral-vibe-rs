use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

use super::{CONFIG_FILE, ConfigPaths, ConfigTarget, PROJECT_DIRECTORY};
use crate::platform::resolve_lenient;

const PROMPTS_DIRECTORY: &str = "prompts";

const TOOLS_DIRECTORY: &str = "tools";

const AGENTS_DIRECTORY: &str = "agents";

pub const AGENTS_FILE: &str = "AGENTS.md";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigSource {
    User,
    Project,
}

impl ConfigSource {
    #[must_use]
    pub fn all() -> BTreeSet<Self> {
        BTreeSet::from([Self::User, Self::Project])
    }
}

#[must_use]
pub fn discover_project_config(working_directory: &Path, vibe_home: &Path) -> Option<PathBuf> {
    let stop = vibe_home.parent();
    let mut current = Some(working_directory);
    while let Some(directory) = current {
        if Some(directory) == stop {
            break;
        }
        let candidate = directory.join(PROJECT_DIRECTORY).join(CONFIG_FILE);
        if candidate.is_file() {
            return Some(candidate);
        }
        current = directory.parent();
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessFiles {
    paths: ConfigPaths,
    sources: BTreeSet<ConfigSource>,
    additional_roots: Vec<PathBuf>,
    project_trusted: bool,
    project_file_trust: Option<bool>,
}

impl HarnessFiles {
    #[must_use]
    pub fn new(
        paths: ConfigPaths,
        sources: BTreeSet<ConfigSource>,
        additional_roots: Vec<PathBuf>,
        project_trusted: bool,
    ) -> Self {
        Self {
            paths,
            sources,
            additional_roots,
            project_trusted,
            project_file_trust: None,
        }
    }

    #[must_use]
    pub const fn with_project_file_trust(mut self, trust: Option<bool>) -> Self {
        self.project_file_trust = trust;
        self
    }

    #[must_use]
    pub fn config_file(&self) -> Option<(ConfigTarget, PathBuf)> {
        if self.sources.contains(&ConfigSource::User) {
            return Some((ConfigTarget::User, self.user_config_file()));
        }
        self.trusted_project_config()
            .map(|path| (ConfigTarget::Project, path))
    }

    #[must_use]
    pub fn trusted_project_config(&self) -> Option<PathBuf> {
        if !self.sources.contains(&ConfigSource::Project) {
            return None;
        }
        let file = discover_project_config(&self.paths.working_directory, &self.paths.vibe_home)?;
        let trusted = self.project_file_trust.unwrap_or_else(|| {
            crate::trust::project_config_trusted(
                &crate::trust::TrustStore::for_vibe_home(&self.paths.vibe_home),
                &file,
                &self.paths.working_directory,
                self.project_trusted,
            )
        });
        trusted.then_some(file)
    }

    #[must_use]
    pub fn user_config_file(&self) -> PathBuf {
        self.paths.user_config()
    }

    #[must_use]
    pub fn prompts_dirs(&self) -> Vec<PathBuf> {
        let mut directories: Vec<PathBuf> = self
            .project_roots()
            .into_iter()
            .map(|root| root.join(PROJECT_DIRECTORY).join(PROMPTS_DIRECTORY))
            .filter(|directory| directory.is_dir())
            .collect();
        if self.sources.contains(&ConfigSource::User) {
            let user = self.paths.vibe_home.join(PROMPTS_DIRECTORY);
            if user.is_dir() {
                directories.push(user);
            }
        }
        directories
    }

    #[must_use]
    pub fn project_tools_dirs(&self) -> Vec<PathBuf> {
        self.project_roots()
            .into_iter()
            .map(|root| root.join(PROJECT_DIRECTORY).join(TOOLS_DIRECTORY))
            .filter(|directory| directory.is_dir())
            .collect()
    }

    #[must_use]
    pub fn user_tools_dirs(&self) -> Vec<PathBuf> {
        if !self.sources.contains(&ConfigSource::User) {
            return Vec::new();
        }
        let directory = self.paths.vibe_home.join(TOOLS_DIRECTORY);
        if directory.is_dir() {
            vec![directory]
        } else {
            Vec::new()
        }
    }

    #[must_use]
    pub fn vibe_home(&self) -> &Path {
        &self.paths.vibe_home
    }

    #[must_use]
    pub fn project_agents_dirs(&self) -> Vec<PathBuf> {
        self.project_roots()
            .into_iter()
            .map(|root| root.join(PROJECT_DIRECTORY).join(AGENTS_DIRECTORY))
            .filter(|directory| directory.is_dir())
            .collect()
    }

    #[must_use]
    pub fn user_agents_dirs(&self) -> Vec<PathBuf> {
        if !self.sources.contains(&ConfigSource::User) {
            return Vec::new();
        }
        let directory = self.paths.vibe_home.join(AGENTS_DIRECTORY);
        if directory.is_dir() {
            vec![directory]
        } else {
            Vec::new()
        }
    }

    #[must_use]
    pub fn project_plugins_dirs(&self) -> Vec<PathBuf> {
        self.project_roots()
            .into_iter()
            .map(|root| {
                resolve_lenient(&root)
                    .join(PROJECT_DIRECTORY)
                    .join("plugins")
            })
            .filter(|directory| directory.is_dir())
            .collect()
    }

    #[must_use]
    pub fn user_plugins_dirs(&self) -> Vec<PathBuf> {
        if !self.sources.contains(&ConfigSource::User) {
            return Vec::new();
        }
        let directory = self.paths.vibe_home.join("plugins");
        if directory.is_dir() {
            vec![directory]
        } else {
            Vec::new()
        }
    }

    #[must_use]
    pub fn hook_files(&self) -> Vec<PathBuf> {
        let mut files = self
            .project_roots()
            .into_iter()
            .map(|root| root.join(PROJECT_DIRECTORY).join(crate::hooks::HOOKS_FILE))
            .collect::<Vec<_>>();
        if self.sources.contains(&ConfigSource::User) {
            files.push(self.paths.vibe_home.join(crate::hooks::HOOKS_FILE));
        }
        files
    }

    #[must_use]
    pub fn persist_allowed(&self) -> bool {
        self.sources.contains(&ConfigSource::User)
    }

    #[must_use]
    pub fn project_roots(&self) -> Vec<PathBuf> {
        let additional = self.deduplicated_additional_roots();
        let Some(workdir) = self.open_working_directory() else {
            return additional;
        };
        let mut roots = vec![workdir.clone()];
        roots.extend(additional.into_iter().filter(|root| *root != workdir));
        roots
    }

    #[must_use]
    pub fn cwd_is_user_config_home(&self) -> bool {
        resolve_lenient(
            &self
                .absolutize(&self.paths.working_directory)
                .join(PROJECT_DIRECTORY),
        ) == resolve_lenient(&self.paths.vibe_home)
    }

    #[must_use]
    pub fn project_source_enabled(&self) -> bool {
        self.sources.contains(&ConfigSource::Project) && !self.cwd_is_user_config_home()
    }

    #[must_use]
    pub fn resolved_project_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        for root in self.project_roots() {
            let resolved = resolve_lenient(&root);
            if !roots.contains(&resolved) {
                roots.push(resolved);
            }
        }
        roots
    }

    #[must_use]
    pub fn load_user_doc(&self) -> String {
        if !self.sources.contains(&ConfigSource::User) {
            return String::new();
        }
        read_stripped(&self.paths.vibe_home.join(AGENTS_FILE)).unwrap_or_default()
    }

    #[must_use]
    pub fn user_doc_path(&self) -> PathBuf {
        resolve_lenient(&self.paths.vibe_home).join(AGENTS_FILE)
    }

    #[must_use]
    pub fn load_project_docs(&self, trust: &crate::trust::TrustStore) -> Vec<(PathBuf, String)> {
        let mut documents: Vec<(PathBuf, (PathBuf, String))> = Vec::new();
        for root in self.resolved_project_roots() {
            let stop = trust.find_trust_root(&root).unwrap_or_else(|| root.clone());
            for (directory, content) in collect_agents_docs(&root, &stop) {
                let key = resolve_lenient(&directory);
                if !documents.iter().any(|(known, _)| *known == key) {
                    documents.push((key, (directory, content)));
                }
            }
        }
        documents
            .into_iter()
            .map(|(_, document)| document)
            .collect()
    }

    fn open_working_directory(&self) -> Option<PathBuf> {
        if !self.project_source_enabled() || !self.project_trusted {
            return None;
        }
        Some(self.absolutize(&self.paths.working_directory))
    }

    fn deduplicated_additional_roots(&self) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = Vec::new();
        for root in &self.additional_roots {
            let resolved = self.absolutize(root);
            if !roots.contains(&resolved) {
                roots.push(resolved);
            }
        }
        roots
    }

    fn absolutize(&self, path: &Path) -> PathBuf {
        let anchored = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.paths.working_directory.join(path)
        };
        let mut folded = PathBuf::new();
        for component in anchored.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    if !folded.pop() {
                        folded.push(component.as_os_str());
                    }
                }
                other => folded.push(other.as_os_str()),
            }
        }
        folded
    }
}

fn collect_agents_docs(start: &Path, stop: &Path) -> Vec<(PathBuf, String)> {
    if !start.starts_with(stop) {
        return Vec::new();
    }
    let mut documents = Vec::new();
    let mut current = start.to_path_buf();
    loop {
        if let Some(content) = read_stripped(&current.join(AGENTS_FILE)) {
            documents.push((current.clone(), content));
        }
        if current == stop {
            break;
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => break,
        }
    }
    documents.reverse();
    documents
}

pub(crate) fn read_stripped(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let decoded = crate::workspace::text_file::decode(&bytes);
    let stripped = crate::pycompat::strip(&decoded.text);
    (!stripped.is_empty()).then(|| stripped.to_owned())
}
