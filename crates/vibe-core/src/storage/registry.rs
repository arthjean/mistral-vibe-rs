use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::{DEFAULT_SESSION_PREFIX, SessionMetadata};
use crate::sync::lock;

#[derive(Default)]
struct SaveDirectory {
    prefix: Option<String>,
    pending: BTreeMap<String, SessionMetadata>,
}

fn directories() -> MutexGuard<'static, BTreeMap<PathBuf, SaveDirectory>> {
    static DIRECTORIES: OnceLock<Mutex<BTreeMap<PathBuf, SaveDirectory>>> = OnceLock::new();
    lock(DIRECTORIES.get_or_init(Mutex::default))
}

pub fn register_session_prefix(root: &Path, prefix: &str) {
    let mut directories = directories();
    let prefix = (prefix != DEFAULT_SESSION_PREFIX).then(|| prefix.to_owned());
    if prefix.is_some() || directories.contains_key(root) {
        directories.entry(root.to_path_buf()).or_default().prefix = prefix;
    }
}

pub(super) fn prefix(root: &Path) -> String {
    directories()
        .get(root)
        .and_then(|directory| directory.prefix.clone())
        .unwrap_or_else(|| DEFAULT_SESSION_PREFIX.to_owned())
}

pub(super) fn remember_pending(root: &Path, metadata: &SessionMetadata) {
    directories()
        .entry(root.to_path_buf())
        .or_default()
        .pending
        .insert(metadata.id.clone(), metadata.clone());
}

pub(super) fn pending(root: &Path, session_id: &str) -> Option<SessionMetadata> {
    directories().get(root)?.pending.get(session_id).cloned()
}

pub(super) fn discard_pending(root: &Path, session_id: &str) {
    if let Some(directory) = directories().get_mut(root) {
        directory.pending.remove(session_id);
    }
}
