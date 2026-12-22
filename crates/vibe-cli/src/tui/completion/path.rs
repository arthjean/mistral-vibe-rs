use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use vibe_core::sync::lock;

use super::{CompletionCandidate, CompletionKind};
use crate::tui::input::InputError;

mod git;
mod ignore;
mod listing;
mod rank;
mod watch;

use git::list_git_entries;
use ignore::{IgnoreRules, walk_workspace};
use listing::{collect_filesystem_matches, list_current_directory};
#[cfg(test)]
use rank::rank_indexed_paths;
use rank::{
    PathSearchContext, build_ascii_mask, path_search_context, query_ascii_mask, rank_with_context,
};
use watch::{ChangeKind, WatchController};

const MAX_PATH_MATCHES: usize = 100;

const MASS_CHANGE_THRESHOLD: usize = 200;

const WATCH_UNAVAILABLE: &str = "Filesystem watching is unavailable; completion may not reflect \
                                 new files";

#[derive(Debug)]
struct IndexedPath {
    rel: String,
    rel_lower: String,
    name: String,
    is_directory: bool,
    ascii_mask: u128,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct IndexStats {
    pub(super) rebuilds: u64,
    pub(super) incremental_updates: u64,
}

#[derive(Debug, Default)]
pub(super) struct WorkspaceIndex {
    root: Option<PathBuf>,
    rules: IgnoreRules,
    entries: BTreeMap<String, IndexedPath>,
    stats: IndexStats,
    git_backed: bool,
    dirty: bool,
    watcher: WatchController,
    watch_gate: Arc<AtomicBool>,
    notice: Option<String>,
    watch_notice_shown: bool,
}

impl WorkspaceIndex {
    pub(super) fn collect(
        &mut self,
        workspace: &Path,
        raw_query: &str,
    ) -> Result<Vec<CompletionCandidate>, InputError> {
        let partial = raw_query.replace('\\', "/");
        if partial.is_empty() {
            return Ok(list_current_directory(workspace));
        }
        let root = vibe_core::platform::canonicalize(workspace)
            .map_err(|error| InputError::Workspace(error.to_string()))?;
        if let Some(matches) = collect_filesystem_matches(&root, &partial) {
            return Ok(matches);
        }
        self.ensure(&root);
        let context = path_search_context(&partial);
        let mut matches = rank_with_context(self.entries.values(), &context, true);
        if matches.is_empty() && partial.ends_with('/') {
            let prefix = partial.trim_end_matches('/');
            let prefix_is_real_directory = self
                .entries
                .values()
                .any(|entry| entry.is_directory && entry.rel == prefix);
            if !prefix.is_empty() && !prefix_is_real_directory {
                let fallback = PathSearchContext {
                    suffix: "",
                    search_pattern: &partial,
                    path_prefix: "",
                    immediate_only: false,
                    search_pattern_ascii_mask: query_ascii_mask(&partial),
                };
                matches = rank_with_context(self.entries.values(), &fallback, true);
            }
        }
        Ok(matches)
    }

    fn ensure(&mut self, root: &Path) {
        if self.root.as_deref() != Some(root) {
            self.watcher.stop();
        }
        self.drain_changes();
        if self.root.as_deref() != Some(root) || self.dirty {
            self.rebuild(root);
        }
        self.sync_watcher(root);
    }

    fn rebuild(&mut self, root: &Path) {
        if let Some(entries) = list_git_entries(root) {
            self.entries = entries;
            self.git_backed = true;
        } else {
            self.rules.ensure_for_root(root);
            let mut entries = BTreeMap::new();
            walk_workspace(root, "", &self.rules, &mut entries);
            self.entries = entries;
            self.git_backed = false;
        }
        self.root = Some(root.to_path_buf());
        self.dirty = false;
        self.stats.rebuilds = self.stats.rebuilds.saturating_add(1);
    }

    fn reset(&mut self) {
        self.watcher.stop();
        self.entries.clear();
        self.root = None;
        self.git_backed = false;
        self.dirty = false;
        self.rules.reset();
    }

    fn sync_watcher(&mut self, root: &Path) {
        if !self.watch_gate.load(Ordering::Relaxed) {
            self.watcher.stop();
            return;
        }
        if let Err(reason) = self.watcher.start(root)
            && !self.watch_notice_shown
        {
            self.watch_notice_shown = true;
            self.notice = Some(format!("{WATCH_UNAVAILABLE} ({reason})"));
        }
    }

    fn drain_changes(&mut self) {
        while let Some((root, changes)) = self.watcher.next_batch() {
            self.handle_batch(&root, &changes);
        }
    }

    fn handle_batch(&mut self, root: &Path, changes: &[(ChangeKind, PathBuf)]) {
        if changes.is_empty() || self.root.as_deref() != Some(root) {
            return;
        }
        self.apply_changes(changes);
    }

    fn apply_changes(&mut self, changes: &[(ChangeKind, PathBuf)]) {
        let Some(root) = self.root.clone() else {
            return;
        };
        if self.git_backed {
            self.dirty = true;
            return;
        }
        if changes.len() > MASS_CHANGE_THRESHOLD {
            self.rebuild(&root);
            return;
        }
        let mut modified = false;
        for (kind, path) in changes {
            let Some(rel) = relative_key(&root, path) else {
                continue;
            };
            if *kind == ChangeKind::Deleted {
                modified |= self.remove_entry(&rel);
                continue;
            }
            let Ok(metadata) = fs::metadata(path) else {
                continue;
            };
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !metadata.is_dir() {
                if let Some(entry) = self.create_entry(rel.clone(), name.to_owned(), false) {
                    self.entries.insert(rel, entry);
                    modified = true;
                }
                continue;
            }
            if let Some(entry) = self.create_entry(rel.clone(), name.to_owned(), true) {
                self.entries.insert(rel.clone(), entry);
                modified = true;
            }
            let mut descendants = BTreeMap::new();
            walk_workspace(path, &rel, &self.rules, &mut descendants);
            for (key, entry) in descendants {
                self.entries.insert(key, entry);
                modified = true;
            }
        }
        if modified {
            self.stats.incremental_updates = self.stats.incremental_updates.saturating_add(1);
        }
    }

    fn remove_entry(&mut self, rel: &str) -> bool {
        let Some(entry) = self.entries.remove(rel) else {
            return false;
        };
        if entry.is_directory {
            let prefix = format!("{rel}/");
            self.entries.retain(|key, _| !key.starts_with(&prefix));
        }
        true
    }

    fn create_entry(&self, rel: String, name: String, is_directory: bool) -> Option<IndexedPath> {
        if self.rules.should_ignore(&rel, &name, is_directory) {
            return None;
        }
        Some(indexed_path(rel, name, is_directory))
    }

    #[cfg(test)]
    fn candidates(
        &mut self,
        workspace: &Path,
        raw_query: &str,
    ) -> Result<Vec<CompletionCandidate>, InputError> {
        let root = vibe_core::platform::canonicalize(workspace)
            .map_err(|error| InputError::Workspace(error.to_string()))?;
        self.ensure(&root);
        Ok(rank_indexed_paths(self.entries.values(), raw_query, true))
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> IndexStats {
        self.stats
    }

    #[cfg(test)]
    fn is_watching(&self) -> bool {
        self.watcher.is_watching()
    }
}

impl Drop for WorkspaceIndex {
    fn drop(&mut self) {
        self.reset();
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PathIndex {
    inner: Arc<Mutex<WorkspaceIndex>>,
    watch_enabled: Arc<AtomicBool>,
}

impl Default for PathIndex {
    fn default() -> Self {
        let watch_enabled = Arc::new(AtomicBool::new(false));
        let mut index = WorkspaceIndex::default();
        index.watch_gate = Arc::clone(&watch_enabled);
        Self {
            inner: Arc::new(Mutex::new(index)),
            watch_enabled,
        }
    }
}

impl PathIndex {
    pub(crate) fn completer_candidates(
        &self,
        workspace: &Path,
        raw_query: &str,
    ) -> Result<Vec<CompletionCandidate>, InputError> {
        lock(&self.inner).collect(workspace, raw_query)
    }

    pub(crate) fn set_watch_enabled(&self, enabled: bool) {
        self.watch_enabled.store(enabled, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(crate) fn candidates(
        &self,
        workspace: &Path,
        raw_query: &str,
    ) -> Result<Vec<CompletionCandidate>, InputError> {
        lock(&self.inner).candidates(workspace, raw_query)
    }

    #[cfg(test)]
    pub(crate) fn rebuilds(&self) -> u64 {
        lock(&self.inner).stats().rebuilds
    }

    pub(crate) fn take_notice(&self) -> Option<String> {
        let mut index = match self.inner.try_lock() {
            Ok(index) => index,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        index.notice.take()
    }
}

fn relative_key(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut segments = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(segment) => segments.push(segment.to_str()?),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!segments.is_empty()).then(|| segments.join("/"))
}

fn indexed_path(rel: String, name: String, is_directory: bool) -> IndexedPath {
    let rel_lower = rel.to_lowercase();
    IndexedPath {
        ascii_mask: build_ascii_mask(&rel_lower),
        rel_lower,
        rel,
        name,
        is_directory,
    }
}

fn mention_candidate(path: String, is_directory: bool) -> CompletionCandidate {
    let suffix = if is_directory { "/" } else { "" };
    let insertion = format!("@{path}{suffix}");
    CompletionCandidate {
        id: format!("mention:{insertion}"),
        kind: CompletionKind::Mention,
        label: insertion.clone(),
        insertion,
        description: String::new(),
    }
}

#[cfg(test)]
#[path = "path/path_tests.rs"]
mod path_tests;
