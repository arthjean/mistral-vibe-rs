use std::path::{Path, PathBuf};

use crate::storage::short_session_id;

pub const SCRATCHPAD_PREFIX: &str = "vibe-scratchpad-";

const NAME_ATTEMPTS: usize = 16;

#[derive(Debug)]
pub struct Scratchpad {
    path: PathBuf,
}

impl Scratchpad {
    #[must_use]
    pub fn open(session_id: &str) -> Option<Self> {
        let parent = std::env::temp_dir();
        let short = short_session_id(session_id);
        for _ in 0..NAME_ATTEMPTS {
            let random = crate::session_id::random_hex::<4>();
            let path = parent.join(format!("{SCRATCHPAD_PREFIX}{short}-{random}"));
            match crate::atomic_file::create_private_directory(&path) {
                Ok(()) => return Some(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return None,
            }
        }
        None
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratchpad {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[must_use]
pub fn is_scratchpad_path(path: &Path, scratchpad: Option<&Path>) -> bool {
    let Some(scratchpad) = scratchpad else {
        return false;
    };
    let Ok(root) = crate::platform::canonicalize(scratchpad) else {
        return false;
    };
    crate::policy::canonicalize_for_policy(path).is_ok_and(|resolved| resolved.starts_with(&root))
}

#[cfg(test)]
mod scratchpad_tests;
