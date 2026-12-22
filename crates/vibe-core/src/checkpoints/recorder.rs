use super::checkpointer::Checkpointer;
use super::files::{CheckpointFiles, FileAccessError, FileStore};
use super::lines::FileState;
use super::models::CheckpointError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RecorderError {
    #[error(transparent)]
    Log(#[from] CheckpointError),
    #[error(transparent)]
    File(#[from] FileAccessError),
}

#[derive(Debug, Clone)]
pub struct CheckpointRecorder<F: CheckpointFiles> {
    files: FileStore<F>,
}

impl<F: CheckpointFiles> CheckpointRecorder<F> {
    pub const fn new(files: FileStore<F>) -> Self {
        Self { files }
    }

    pub const fn files(&self) -> &FileStore<F> {
        &self.files
    }

    pub fn create_checkpoint(
        &self,
        log: &mut Checkpointer,
        turn_id: u64,
    ) -> Result<(), RecorderError> {
        let carried = log.history().last_turn_paths();
        log.begin_turn(turn_id)?;
        for path in carried {
            let state = self.files.read(&path)?;
            log.record_pre_edit(&path, state)?;
        }
        Ok(())
    }

    pub fn add_snapshot(
        &self,
        log: &mut Checkpointer,
        path: &str,
        state: FileState,
    ) -> Result<(), RecorderError> {
        log.record_pre_edit(path, state)?;
        Ok(())
    }

    pub fn seal_turn(&self, log: &mut Checkpointer) -> Vec<FileAccessError> {
        let mut failures = Vec::new();
        for path in log.history().last_turn_paths() {
            match self.files.read(&path) {
                Ok(state) => {
                    let _ = log.record_post_edit(&path, state);
                }
                Err(error) => failures.push(error),
            }
        }
        log.seal_turn();
        failures
    }
}
