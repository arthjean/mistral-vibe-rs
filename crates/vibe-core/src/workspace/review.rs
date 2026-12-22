use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::edit::{EditOperation, apply_edit_operations};
use super::{MutationResult, Workspace, WorkspaceError, path_display, text_file, unified_diff};
use crate::checkpoints::{
    CheckpointError, CheckpointFiles, CheckpointRecorder, Checkpointer, Decision, FileAccessError,
    FileState, FileStore, HunkAnchor, Owner, RecorderError, ReviewError, ReviewState, ReviewTarget,
    TurnFileDiff, decide_target, project_scope_diff, project_state, state_text,
};
use crate::sync::lock;

const MAX_REWIND_SNAPSHOT_BYTES: usize = 64 * 1_048_576;

#[derive(Default)]
struct CapturedBytes {
    paths: BTreeSet<PathBuf>,
    total: usize,
}

impl CapturedBytes {
    fn contains(&self, path: &Path) -> bool {
        self.paths.contains(path)
    }

    fn remaining(&self) -> usize {
        MAX_REWIND_SNAPSHOT_BYTES.saturating_sub(self.total)
    }

    fn record(&mut self, path: &Path, bytes: usize) {
        if self.paths.insert(path.to_path_buf()) {
            self.total = self.total.saturating_add(bytes);
        }
    }
}

#[derive(Default)]
struct SnapshotState {
    active_turn: Option<CapturedBytes>,
    session: CapturedBytes,
    retention_notice: Option<String>,
}

#[derive(Debug, Clone, Copy, Default)]
struct DiskFiles;

impl CheckpointFiles for DiskFiles {
    fn read_bytes(&self, path: &str) -> Result<Option<Vec<u8>>, FileAccessError> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(FileAccessError::new("reading", path, error)),
        }
    }

    fn write_bytes(&self, path: &str, data: &[u8]) -> Result<(), FileAccessError> {
        let target = Path::new(path);
        if let Some(parent) = target
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| FileAccessError::new("writing", path, error))?;
        }
        std::fs::write(target, data).map_err(|error| FileAccessError::new("writing", path, error))
    }

    fn remove(&self, path: &str) -> Result<(), FileAccessError> {
        std::fs::remove_file(path).map_err(|error| FileAccessError::new("deleting", path, error))
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }
}

pub struct ReviewManager {
    workspace: Arc<Workspace>,
    state: Mutex<SnapshotState>,
    log: Mutex<Checkpointer>,
    recorder: CheckpointRecorder<DiskFiles>,
}

impl ReviewManager {
    #[must_use]
    pub fn new(workspace: Arc<Workspace>) -> Self {
        Self {
            recorder: CheckpointRecorder::new(FileStore::new(DiskFiles)),
            workspace,
            state: Mutex::new(SnapshotState::default()),
            log: Mutex::new(Checkpointer::new()),
        }
    }

    pub(crate) fn with_log<T>(&self, body: impl FnOnce(&mut Checkpointer) -> T) -> T {
        body(&mut lock(&self.log))
    }

    pub fn review_state(&self) -> Result<ReviewState, ReviewError> {
        let tracked = self.with_log(|log| log.history().tracked_paths());
        let current = self.read_states(&tracked)?;
        let (state, refused) = self.with_log(|log| {
            let mut refused = None;
            for (path, state) in &current {
                reconcile_tracked(log, path, state.clone(), &mut refused);
            }
            let view = log.view(&current);
            (
                project_state(&view.history(), &log.history(), &current),
                refused,
            )
        });
        self.note_retention(refused);
        Ok(state)
    }

    pub fn approve_review(&self, target: &ReviewTarget) -> Result<Vec<String>, ReviewError> {
        self.decide_review(target, Decision::Keep)
    }

    pub fn revert_review(&self, target: &ReviewTarget) -> Result<Vec<String>, ReviewError> {
        self.decide_review(target, Decision::Revert)
    }

    pub fn baseline_text(&self, path: &str) -> Result<String, ReviewError> {
        let current = [(path.to_owned(), self.recorder.files().read(path)?)];
        Ok(self.with_log(|log| state_text(&log.view(&current).history().accepted_baseline(path))))
    }

    pub fn scope_file_diff(&self, path: &str, owner: Owner) -> Result<TurnFileDiff, ReviewError> {
        let current = [(path.to_owned(), self.recorder.files().read(path)?)];
        Ok(self.with_log(|log| project_scope_diff(&log.view(&current).history(), path, owner)))
    }

    pub fn file_hunks(
        &self,
        path: &str,
        owner: Option<Owner>,
    ) -> Result<Vec<HunkAnchor>, ReviewError> {
        let current = [(path.to_owned(), self.recorder.files().read(path)?)];
        let (hunks, refused) = self.with_log(|log| {
            let mut refused = None;
            reconcile_tracked(log, path, current[0].1.clone(), &mut refused);
            let hunks = log.view(&current).history().pending_hunks(path, owner);
            (hunks, refused)
        });
        self.note_retention(refused);
        Ok(hunks)
    }

    fn decide_review(
        &self,
        target: &ReviewTarget,
        decision: Decision,
    ) -> Result<Vec<String>, ReviewError> {
        let tracked = self.with_log(|log| log.history().tracked_paths());
        let current = self.read_states(&tracked)?;
        let mut refused = None;
        let decided = self.with_log(|log| {
            for (path, state) in &current {
                reconcile_tracked(log, path, state.clone(), &mut refused);
            }
            log.atomic(|log| {
                let mut affected: Vec<String> = Vec::new();
                for path in decide_target(log, target, decision)? {
                    if !affected.contains(&path) {
                        affected.push(path);
                    }
                }
                for path in &affected {
                    self.persist(log, path)?;
                }
                Ok(affected)
            })
        });
        self.note_retention(refused);
        decided
    }

    fn note_retention(&self, refused: Option<String>) {
        if let Some(refused) = refused {
            lock(&self.state).retention_notice.get_or_insert(refused);
        }
    }

    fn persist(&self, log: &Checkpointer, path: &str) -> Result<(), ReviewError> {
        let files = self.recorder.files();
        let current = files.read(path)?;
        let content = log.history().content(path);
        if content == current {
            return Ok(());
        }
        match files
            .apply(&[(path.to_owned(), content)])
            .errors
            .into_iter()
            .next()
        {
            Some(error) => Err(ReviewError::Persist(error)),
            None => Ok(()),
        }
    }

    fn read_states(&self, paths: &[String]) -> Result<Vec<(String, FileState)>, ReviewError> {
        let files = self.recorder.files();
        paths
            .iter()
            .map(|path| Ok((path.clone(), files.read(path)?)))
            .collect()
    }

    fn log_key(&self, located: &Path) -> String {
        let absolute = if located.is_absolute() {
            located.to_path_buf()
        } else {
            self.workspace.canonical_root.join(located)
        };
        let absolute = if absolute.ends_with(".") {
            absolute
                .parent()
                .map_or_else(|| absolute.clone(), Path::to_path_buf)
        } else {
            absolute
        };
        absolute.to_string_lossy().into_owned()
    }

    pub fn begin_turn_at(&self, message_index: usize) -> Result<(), WorkspaceError> {
        let mut state = lock(&self.state);
        if state.active_turn.is_some() {
            return Err(WorkspaceError::ReviewBusy);
        }
        let engine_turn =
            u64::try_from(message_index).map_err(|_| WorkspaceError::LimitOverflow)?;
        self.with_log(|log| self.recorder.create_checkpoint(log, engine_turn))
            .map_err(|error| WorkspaceError::Checkpoint(error.to_string()))?;
        state.active_turn = Some(CapturedBytes::default());
        Ok(())
    }

    pub fn write(
        &self,
        path: impl AsRef<Path>,
        content: impl AsRef<[u8]>,
    ) -> Result<MutationResult, WorkspaceError> {
        let relative = self.workspace.located(path.as_ref(), false)?;
        self.capture_baseline(&relative)?;
        self.workspace.write_new(&relative, content.as_ref())
    }

    pub fn edit(
        &self,
        path: impl AsRef<Path>,
        operations: &[EditOperation],
    ) -> Result<MutationResult, WorkspaceError> {
        let relative = self.workspace.located(path.as_ref(), true)?;
        let path_lock = self.workspace.write_lock(&relative);
        let _guard = lock(&path_lock);
        self.capture_baseline(&relative)?;
        let original = self.workspace.read_raw(&relative)?;
        if original.contains(&0) {
            return Err(WorkspaceError::Binary(relative.clone()));
        }
        let decoded = text_file::decode(&original);
        let edited = apply_edit_operations(&relative, &decoded.text, operations)?;
        let updated = edited.text;
        let bytes = text_file::encode(&updated, decoded.encoding, decoded.newline);
        if bytes != original {
            self.workspace.atomic_replace(&relative, &bytes)?;
        }
        Ok(MutationResult {
            path: path_display(&relative),
            bytes_written: bytes.len(),
            files_changed: 1,
            diff: unified_diff(&decoded.text, &updated),
            occurrences: edited.occurrences,
        })
    }

    pub fn seal_turn(&self) -> Result<(), WorkspaceError> {
        let mut state = lock(&self.state);
        if state.active_turn.is_none() {
            return Err(WorkspaceError::NoActiveTurn);
        }
        let _unreadable = self.with_log(|log| self.recorder.seal_turn(log));
        state.active_turn = None;
        Ok(())
    }

    pub fn restorable_paths_at(&self, message_index: usize) -> Result<Vec<String>, WorkspaceError> {
        let plan = self.restoration_plan(message_index);
        let files = self.recorder.files();
        let mut paths = Vec::new();
        for (path, target) in plan {
            let current = files
                .read(&path)
                .map_err(|error| WorkspaceError::Checkpoint(error.to_string()))?;
            if current != target {
                paths.push(path);
            }
        }
        Ok(paths)
    }

    pub fn stage_restore_to_message(
        &self,
        message_index: usize,
    ) -> Result<StagedRestore, WorkspaceError> {
        let plan = self.restoration_plan(message_index);
        let files = self.recorder.files();
        let mut previous = Vec::new();
        for (path, _target) in &plan {
            let state = files
                .read(path)
                .map_err(|error| WorkspaceError::Checkpoint(error.to_string()))?;
            previous.push((path.clone(), state));
        }
        let outcome = files.apply(&plan);
        Ok(StagedRestore {
            errors: outcome
                .errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            transaction: RestoreTransaction {
                files: self.recorder.files().clone(),
                previous: Some(previous),
                changed_paths: outcome.restored,
            },
        })
    }

    pub fn drop_turns_from(&self, message_index: usize) {
        lock(&self.state).active_turn = None;
        self.with_log(|log| {
            if let Ok(turn) = u64::try_from(message_index) {
                log.drop_turns_from(turn);
            }
        });
    }

    pub fn reset_messages(&self, message_index: usize) -> Result<(), WorkspaceError> {
        let turn_id = u64::try_from(message_index).map_err(|_| WorkspaceError::LimitOverflow)?;
        let mut state = lock(&self.state);
        let was_open = state.active_turn.take().is_some();
        state.session = CapturedBytes::default();
        drop(state);
        self.with_log(|log| {
            let reopen = log.has_open_turn();
            log.clear();
            if reopen {
                log.begin_turn(turn_id)
            } else {
                Ok(())
            }
        })
        .map_err(|error| WorkspaceError::Checkpoint(error.to_string()))?;
        if was_open {
            lock(&self.state).active_turn = Some(CapturedBytes::default());
        }
        Ok(())
    }

    pub fn take_retention_notice(&self) -> Option<String> {
        lock(&self.state).retention_notice.take()
    }

    fn restoration_plan(&self, message_index: usize) -> Vec<(String, FileState)> {
        let Ok(turn_id) = u64::try_from(message_index) else {
            return Vec::new();
        };
        self.with_log(|log| log.history().restore_plan_to_turn(turn_id))
    }

    pub fn capture_before_mutation(&self, path: impl AsRef<Path>) -> Result<(), WorkspaceError> {
        let Ok(relative) = self.workspace.located(path.as_ref(), false) else {
            return Ok(());
        };
        match self.capture_baseline(&relative) {
            Err(WorkspaceError::NoActiveTurn) => Ok(()),
            other => other,
        }
    }

    fn capture_baseline(&self, relative: &Path) -> Result<(), WorkspaceError> {
        let mut state = lock(&self.state);
        let Some(turn) = state.active_turn.as_ref() else {
            return Err(WorkspaceError::NoActiveTurn);
        };
        if turn.contains(relative) {
            return Ok(());
        }
        let session_remaining = if state.session.contains(relative) {
            MAX_REWIND_SNAPSHOT_BYTES
        } else {
            state.session.remaining()
        };
        let snapshot_limit = session_remaining.min(turn.remaining());
        let baseline = self
            .workspace
            .exists(relative)
            .then(|| self.workspace.read_raw_bounded(relative, snapshot_limit))
            .transpose()?;
        let captured = baseline.as_ref().map_or(0, Vec::len);
        let snapshot = baseline.map_or_else(FileState::absent, FileState::from_bytes);
        if let Err(refusal) = self.with_log(|log| {
            self.recorder
                .add_snapshot(log, &self.log_key(relative), snapshot)
        }) {
            if !matches!(
                refusal,
                RecorderError::Log(CheckpointError::RetentionExhausted { .. })
            ) {
                return Err(WorkspaceError::Checkpoint(refusal.to_string()));
            }
            state
                .retention_notice
                .get_or_insert_with(|| refusal.to_string());
        }
        state.session.record(relative, captured);
        if let Some(turn) = state.active_turn.as_mut() {
            turn.record(relative, captured);
        }
        Ok(())
    }
}

pub struct StagedRestore {
    pub transaction: RestoreTransaction,
    pub errors: Vec<String>,
}

pub struct RestoreTransaction {
    files: FileStore<DiskFiles>,
    previous: Option<Vec<(String, FileState)>>,
    changed_paths: Vec<String>,
}

impl RestoreTransaction {
    #[must_use]
    pub fn commit(mut self) -> Vec<String> {
        self.previous = None;
        std::mem::take(&mut self.changed_paths)
    }

    pub fn rollback(mut self) -> Result<(), WorkspaceError> {
        let Some(previous) = self.previous.take() else {
            return Ok(());
        };
        match self.files.apply(&previous).errors.first() {
            Some(error) => Err(WorkspaceError::Checkpoint(error.to_string())),
            None => Ok(()),
        }
    }
}

impl Drop for RestoreTransaction {
    fn drop(&mut self) {
        if let Some(previous) = self.previous.take() {
            let _ = self.files.apply(&previous);
        }
    }
}

fn reconcile_tracked(
    log: &mut Checkpointer,
    path: &str,
    state: FileState,
    refused: &mut Option<String>,
) {
    if let Err(error) = log.reconcile(path, state) {
        refused.get_or_insert_with(|| error.to_string());
    }
}

#[cfg(test)]
mod review_tests;
