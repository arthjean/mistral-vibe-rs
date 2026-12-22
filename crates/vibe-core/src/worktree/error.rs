use std::path::{Path, PathBuf};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum WorktreeError {
    #[error(
        "--worktree NAME must be one portable path segment: no separator, no drive letter, \
             no character a Windows path forbids, and no reserved device name"
    )]
    InvalidName,
    #[error("`{branch}` is not a valid git branch name")]
    InvalidBranch { branch: String },
    #[error("managed worktree root `{target}` resolves outside `{managed_root}`")]
    ManagedRootEscape {
        target: PathBuf,
        managed_root: PathBuf,
    },
    #[error("--worktree requires a git repository")]
    RepositoryRequired,
    #[error("git worktree operations require git on PATH: {0}")]
    GitUnavailable(String),
    #[error("{message}")]
    Git { message: String },
    #[error("worktree `{name}` failed: {message}")]
    Failed { name: String, message: String },
    #[error("failed to list git worktrees: {message}")]
    ListFailed { message: String },
    #[error("{source}; {note}")]
    Noted {
        name: String,
        #[source]
        source: Box<WorktreeError>,
        note: String,
    },
    #[error("{message}")]
    Record { message: String },
    #[error("worktree I/O failed at `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

impl WorktreeError {
    pub(super) fn failed(name: &str, message: impl Into<String>) -> Self {
        Self::Failed {
            name: name.to_owned(),
            message: message.into(),
        }
    }

    pub(super) fn git(message: impl Into<String>) -> Self {
        Self::Git {
            message: message.into(),
        }
    }

    pub(super) fn record(message: impl Into<String>) -> Self {
        Self::Record {
            message: message.into(),
        }
    }

    pub(super) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }

    #[must_use]
    pub fn reference_class(&self) -> &'static str {
        match self {
            Self::InvalidName | Self::ManagedRootEscape { .. } | Self::Failed { .. } => {
                "WorktreeError"
            }
            Self::InvalidBranch { .. } | Self::Git { .. } | Self::ListFailed { .. } => "GitError",
            Self::RepositoryRequired => "GitRepositoryNotFoundError",
            Self::GitUnavailable(_) => "GitUnavailableError",
            Self::Noted { source, .. } => source.reference_class(),
            Self::Record { .. } => "WorktreeRecordError",
            Self::Io { .. } => "OSError",
        }
    }

    #[must_use]
    pub fn is_git_error(&self) -> bool {
        !matches!(self.reference_class(), "WorktreeRecordError" | "OSError")
    }
}
