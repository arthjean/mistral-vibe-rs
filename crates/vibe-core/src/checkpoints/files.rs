use super::lines::FileState;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{operation} {path}: {cause}")]
pub struct FileAccessError {
    pub operation: &'static str,
    pub path: String,
    pub cause: String,
}

impl FileAccessError {
    pub fn new(operation: &'static str, path: impl Into<String>, cause: impl ToString) -> Self {
        Self {
            operation,
            path: path.into(),
            cause: cause.to_string(),
        }
    }
}

pub trait CheckpointFiles {
    fn read_bytes(&self, path: &str) -> Result<Option<Vec<u8>>, FileAccessError>;

    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), FileAccessError>;

    fn remove(&self, path: &str) -> Result<(), FileAccessError>;

    fn exists(&self, path: &str) -> bool;
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    pub errors: Vec<FileAccessError>,
    pub restored: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct FileStore<F: CheckpointFiles> {
    files: F,
}

impl<F: CheckpointFiles> FileStore<F> {
    pub const fn new(files: F) -> Self {
        Self { files }
    }

    pub fn read(&self, path: &str) -> Result<FileState, FileAccessError> {
        Ok(self
            .files
            .read_bytes(path)?
            .map_or_else(FileState::absent, FileState::from_bytes))
    }

    pub fn apply(&self, plan: &[(String, FileState)]) -> RestoreOutcome {
        let mut outcome = RestoreOutcome::default();
        for (path, target) in plan {
            match target.data() {
                None => {
                    if !self.files.exists(path) {
                        continue;
                    }
                    match self.files.remove(path) {
                        Ok(()) => outcome.restored.push(path.clone()),
                        Err(error) => outcome.errors.push(error),
                    }
                }
                Some(bytes) => {
                    if self.read(path).is_ok_and(|current| current == *target) {
                        continue;
                    }
                    match self.files.write_bytes(path, bytes) {
                        Ok(()) => outcome.restored.push(path.clone()),
                        Err(error) => outcome.errors.push(error),
                    }
                }
            }
        }
        outcome
    }

    pub fn diverging_paths(&self, plan: &[(String, FileState)]) -> Vec<String> {
        plan.iter()
            .filter(|(path, target)| !self.read(path).is_ok_and(|current| current == *target))
            .map(|(path, _target)| path.clone())
            .collect()
    }
}
