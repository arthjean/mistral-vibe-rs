use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Path, PathBuf};

use serde_json::json;
use thiserror::Error;

use crate::atomic_file::{self, open_private_lock};

pub const ACTIVE_DIRECTORY: &str = "active";
const REGISTRY_FILE: &str = ".registry";
const LEASE_VERSION: u32 = 1;

#[derive(Debug, Error)]
pub enum LeaseError {
    #[error("Session is already open: {0}")]
    Busy(String),
    #[error("invalid session ID: {0:?}")]
    InvalidSessionId(String),
    #[error("a symbolic link was found in the session lease path")]
    SymbolicLink,
    #[error("I/O failure at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug)]
pub struct SessionLease {
    session_id: String,
    path: PathBuf,
    diagnostic_path: PathBuf,
    file: Option<File>,
}

impl SessionLease {
    pub fn acquire(root: &Path, session_id: &str) -> Result<Self, LeaseError> {
        if !is_lease_session_id(session_id) {
            return Err(LeaseError::InvalidSessionId(session_id.to_owned()));
        }
        let directory = root.join(ACTIVE_DIRECTORY);
        if is_symlink(root) || is_symlink(&directory) {
            return Err(LeaseError::SymbolicLink);
        }
        atomic_file::ensure_private_directory(&directory).map_err(|source| LeaseError::Io {
            path: directory.clone(),
            source,
        })?;
        let path = directory.join(format!("{session_id}.lock"));
        let diagnostic_path = directory.join(format!("{session_id}.lock.json"));
        let _registry = registry_lock(&directory)?;
        let file = open_private_lock(&path).map_err(|source| LeaseError::Io {
            path: path.clone(),
            source,
        })?;
        if let Err(error) = fs2::FileExt::try_lock_exclusive(&file) {
            return Err(
                if error.kind() == fs2::lock_contended_error().kind()
                    || error.kind() == std::io::ErrorKind::WouldBlock
                {
                    LeaseError::Busy(session_id.to_owned())
                } else {
                    LeaseError::Io {
                        path,
                        source: error,
                    }
                },
            );
        }
        let mut lease = Self {
            session_id: session_id.to_owned(),
            path,
            diagnostic_path,
            file: Some(file),
        };
        if let Err(source) = lease.publish_diagnostic() {
            let path = lease.diagnostic_path.clone();
            lease.unlock();
            let _ = fs::remove_file(&lease.path);
            return Err(LeaseError::Io { path, source });
        }
        Ok(lease)
    }

    #[must_use]
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    fn publish_diagnostic(&self) -> std::io::Result<()> {
        let diagnostic = json!({
            "acquired_at": crate::time::format_iso_millis_z(crate::clock::now_millis()),
            "lease_version": LEASE_VERSION,
            "process_id": std::process::id(),
            "session_id": self.session_id,
        });
        let mut encoded = serde_json::to_vec(&diagnostic)?;
        encoded.push(b'\n');
        let mut file = open_private_lock(&self.diagnostic_path)?;
        file.set_len(0)?;
        file.write_all(&encoded)?;
        file.sync_all()
    }

    fn unlock(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = fs2::FileExt::unlock(&file);
        }
    }

    pub fn release(mut self) {
        self.release_in_place();
    }

    fn release_in_place(&mut self) {
        if self.file.is_none() {
            return;
        }
        let directory = self
            .path
            .parent()
            .map_or_else(PathBuf::new, Path::to_path_buf);
        let registry = registry_lock(&directory).ok();
        self.unlock();
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(&self.diagnostic_path);
        drop(registry);
    }
}

impl Drop for SessionLease {
    fn drop(&mut self) {
        self.release_in_place();
    }
}

fn registry_lock(directory: &Path) -> Result<atomic_file::FileLock, LeaseError> {
    let path = directory.join(REGISTRY_FILE);
    atomic_file::FileLock::acquire(&path).map_err(|source| LeaseError::Io { path, source })
}

fn is_lease_session_id(session_id: &str) -> bool {
    let mut characters = session_id.chars();
    characters
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && session_id.len() <= 128
        && characters
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}
