use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::observability::{self, LogLevel};
use crate::platform::{expand_home, resolve_lenient};

use super::{
    ManagedRoot, ManagedWorktree, PendingSessionHold, PreparedWorktree, RetainedRepositoryMapping,
    WorktreeError, WorktreeRepository,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeRequest {
    UseExisting {
        cwd: PathBuf,
    },
    CreateNamed {
        name: String,
        branch: Option<String>,
    },
    CreateForPrompt {
        prompt: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorktree {
    pub cwd: PathBuf,
    pub prepared: Option<PreparedWorktree>,
    pub pending_hold: Option<PendingSessionHold>,
}

#[derive(Debug, Error)]
pub enum LifecycleError {
    #[error("local project path is not a directory: {0}")]
    BaseNotADirectory(PathBuf),
    #[error("the local project has no linked worktree at {0}")]
    NotLinked(PathBuf),
    #[error("worktree is no longer available: {0}")]
    NoLongerAvailable(PathBuf),
    #[error(transparent)]
    Worktree(#[from] WorktreeError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionWorktrees {
    managed: ManagedRoot,
}

impl SessionWorktrees {
    #[must_use]
    pub fn new(managed: ManagedRoot) -> Self {
        Self { managed }
    }

    #[must_use]
    pub fn managed(&self) -> &ManagedRoot {
        &self.managed
    }

    pub fn resolve(
        &self,
        request: &WorktreeRequest,
        base_cwd: &Path,
        suggested_name: Option<&str>,
    ) -> Result<ResolvedWorktree, LifecycleError> {
        let base_cwd = resolve_lenient(&expand_home(base_cwd));
        if !base_cwd.is_dir() {
            return Err(LifecycleError::BaseNotADirectory(base_cwd));
        }
        let created = match request {
            WorktreeRequest::UseExisting { cwd } => {
                let requested = resolve_lenient(&expand_home(cwd));
                let linked = WorktreeRepository::open(&base_cwd, &self.managed)?.linked()?;
                if !linked.iter().any(|worktree| worktree.path == requested) {
                    return Err(LifecycleError::NotLinked(requested));
                }
                let managed = ManagedWorktree::at(&self.managed, &requested);
                let pending_hold = match &managed {
                    Some(managed) => managed.hold_for_attachment()?,
                    None => None,
                };
                if managed.is_some() && pending_hold.is_none() && !requested.is_dir() {
                    return Err(LifecycleError::NoLongerAvailable(requested));
                }
                return Ok(ResolvedWorktree {
                    cwd: requested,
                    prepared: None,
                    pending_hold,
                });
            }
            WorktreeRequest::CreateNamed { name, branch } => {
                WorktreeRepository::open(&base_cwd, &self.managed)?
                    .prepare(name, branch.as_deref())?
            }
            WorktreeRequest::CreateForPrompt { prompt } => {
                WorktreeRepository::open(&base_cwd, &self.managed)?
                    .prepare_auto(prompt.as_deref(), suggested_name)?
            }
        };
        Ok(ResolvedWorktree {
            cwd: created.path.clone(),
            pending_hold: created.pending_hold.clone(),
            prepared: Some(created),
        })
    }

    pub fn hold_for_attachment(&self, cwd: &Path) -> Option<PendingSessionHold> {
        ManagedWorktree::at(&self.managed, cwd)?
            .hold_for_attachment()
            .ok()
            .flatten()
    }

    pub fn cleanup(
        &self,
        worktree: Option<&PreparedWorktree>,
        pending_hold: Option<&PendingSessionHold>,
    ) -> Option<String> {
        if let Some(hold) = pending_hold {
            hold.release();
        }
        let worktree = worktree.filter(|worktree| worktree.created)?;
        if let Err(error) = worktree.remove(worktree.branch_created) {
            let note = format!(
                "failed to clean up worktree `{}` after the session failed to start: {error}",
                worktree.name
            );
            observability::log(LogLevel::Warning, &note);
            return Some(note);
        }
        if let Some(managed) = ManagedWorktree::at(&self.managed, &worktree.root) {
            managed.forget();
        }
        None
    }

    pub fn restore(&self, cwd: &Path) -> Result<bool, WorktreeError> {
        match ManagedWorktree::at(&self.managed, cwd) {
            Some(managed) => managed.restore(cwd),
            None => Ok(false),
        }
    }

    #[must_use]
    pub fn retained_repository_mapping(&self, cwd: &Path) -> Option<RetainedRepositoryMapping> {
        ManagedWorktree::at(&self.managed, cwd)?.retained_repository_mapping(cwd)
    }

    #[must_use]
    pub fn is_managed(&self, cwd: &Path) -> bool {
        ManagedWorktree::at(&self.managed, cwd).is_some()
    }

    pub fn hold(
        &self,
        cwd: &Path,
        session_id: &str,
        pending_hold: Option<&PendingSessionHold>,
    ) -> Result<(), WorktreeError> {
        match ManagedWorktree::at(&self.managed, cwd) {
            Some(managed) => managed.hold(session_id, pending_hold),
            None => {
                if let Some(hold) = pending_hold {
                    hold.release();
                }
                Ok(())
            }
        }
    }

    #[must_use]
    pub fn root(&self, cwd: &Path) -> Option<PathBuf> {
        ManagedWorktree::at(&self.managed, cwd).map(|managed| managed.root())
    }

    pub fn release(&self, cwd: &Path, session_id: &str) {
        if let Some(managed) = ManagedWorktree::at(&self.managed, cwd) {
            let _ = managed.release_holder(session_id);
        }
    }
}
