mod checkpointer;
mod events;
mod files;
mod history;
mod lines;
pub(crate) mod matcher;
mod models;
mod recorder;
mod review;

pub use checkpointer::{Checkpointer, LogView, RETAINED_BYTES_LIMIT};
pub use files::{CheckpointFiles, FileAccessError, FileStore};
pub use lines::FileState;
pub use models::{CheckpointError, Decision, HunkAnchor, HunkSide, Owner, RegionId};
pub use recorder::{CheckpointRecorder, RecorderError};
pub use review::{
    ReviewError, ReviewFileStatus, ReviewState, ReviewTarget, TurnFileDiff, decide_target,
    project_scope_diff, project_state, state_text,
};

#[cfg(test)]
mod checkpoint_parity_tests;
#[cfg(test)]
mod checkpointer_tests;
#[cfg(test)]
mod files_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod lines_tests;
#[cfg(test)]
mod matcher_tests;
#[cfg(test)]
mod models_tests;
#[cfg(test)]
mod recorder_tests;
#[cfg(test)]
mod review_tests;
