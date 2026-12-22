use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::observability::{self, LogLevel};
use crate::platform::{expand_home, resolve_lenient};

use super::git::{self, GitRepo};
use super::record::{PruneLock, WorktreeClaim};
use super::{
    ManagedRoot, PendingSessionHold, PreparedWorktree, WorktreeError, WorktreeRecord,
    WorktreeRecoveryRecord, WorktreeRepository, validate_existing_worktree,
};

pub const SNAPSHOT_REF_PREFIX: &str = "refs/vibe/reaped";

const SNAPSHOT_INDEX: &str = "index.vibe-snapshot";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorktreeReleaseOutcome {
    Removed,
    KeptDirty,
    KeptInUse,
    KeptUnmanaged,
    NotFound,
    KeptCancelled,
}

impl WorktreeReleaseOutcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Removed => "removed",
            Self::KeptDirty => "kept_dirty",
            Self::KeptInUse => "kept_in_use",
            Self::KeptUnmanaged => "kept_unmanaged",
            Self::NotFound => "not_found",
            Self::KeptCancelled => "kept_cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRelease {
    pub outcome: WorktreeReleaseOutcome,
    pub root: Option<PathBuf>,
    pub branch: Option<String>,
    pub branch_deleted: bool,
    pub reasons: Vec<String>,
    pub snapshot_ref: Option<String>,
}

impl WorktreeRelease {
    fn outcome(outcome: WorktreeReleaseOutcome) -> Self {
        Self {
            outcome,
            root: None,
            branch: None,
            branch_deleted: false,
            reasons: Vec::new(),
            snapshot_ref: None,
        }
    }

    #[must_use]
    pub fn kept_unmanaged() -> Self {
        Self::outcome(WorktreeReleaseOutcome::KeptUnmanaged)
    }

    fn with_branch(mut self, branch: &str) -> Self {
        self.branch = Some(branch.to_owned());
        self
    }

    fn with_root(mut self, root: &Path) -> Self {
        self.root = Some(root.to_path_buf());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetainedRepositoryMapping {
    pub root: PathBuf,
    pub cwd: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedWorktree {
    claim: WorktreeClaim,
}

impl PreparedWorktree {
    pub fn snapshot(&self) -> Result<String, WorktreeError> {
        let reference = format!("{SNAPSHOT_REF_PREFIX}/{}", self.name);
        let failed = |error: &dyn std::fmt::Display| {
            WorktreeError::failed(
                &self.name,
                format!("failed to snapshot the worktree: {error}"),
            )
        };
        let repo = GitRepo::at(&self.root)?;
        let git_directory = repo
            .stdout(["rev-parse", "--absolute-git-dir"], &self.name)
            .map_err(|error| failed(&error))?;
        let index = PathBuf::from(git_directory).join(SNAPSHOT_INDEX);
        let staged = |arguments: &[&str]| -> Result<String, WorktreeError> {
            let output = git::command(repo.executable(), &self.root)
                .env("GIT_INDEX_FILE", &index)
                .args(arguments)
                .output()
                .map_err(|error| failed(&error))?;
            if output.status.success() {
                Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
            } else {
                Err(failed(&git::message(&output)))
            }
        };
        staged(&["read-tree", "HEAD"])?;
        staged(&["add", "--all", "."])?;
        let tree = staged(&["write-tree"])?;
        let head = staged(&["rev-parse", "HEAD"])?;
        let message = format!(
            "vibe: snapshot of worktree {} taken before its removal",
            self.name
        );
        let commit = staged(&[
            "commit-tree",
            tree.as_str(),
            "-p",
            head.as_str(),
            "-m",
            message.as_str(),
        ])?;
        repo.checked(
            ["update-ref", reference.as_str(), commit.as_str()],
            &self.name,
        )
        .map_err(|error| failed(&error))?;
        Ok(reference)
    }
}

impl ManagedWorktree {
    #[must_use]
    pub fn new(claim: WorktreeClaim) -> Self {
        Self { claim }
    }

    #[must_use]
    pub fn at(managed: &ManagedRoot, cwd: &Path) -> Option<Self> {
        WorktreeClaim::locate(managed, cwd).map(Self::new)
    }

    #[must_use]
    pub fn claim(&self) -> &WorktreeClaim {
        &self.claim
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.claim.name
    }

    #[must_use]
    pub fn root(&self) -> PathBuf {
        self.claim
            .managed()
            .path()
            .join(&self.claim.bucket)
            .join(&self.claim.name)
    }

    #[must_use]
    pub fn retained_repository_mapping(&self, cwd: &Path) -> Option<RetainedRepositoryMapping> {
        let recovery = self.claim.read_recovery()?;
        let requested = resolve_lenient(&expand_home(cwd));
        let relative = requested
            .strip_prefix(resolve_lenient(&self.root()))
            .ok()?
            .to_path_buf();
        let root = resolve_lenient(&expand_home(&recovery.repo_root));
        Some(RetainedRepositoryMapping {
            cwd: root.join(relative),
            root,
        })
    }

    pub fn hold_for_attachment(&self) -> Result<Option<PendingSessionHold>, WorktreeError> {
        let holder_id = format!("attach-{}", crate::session_id::random_hex::<16>());
        let _lock = PruneLock::acquire(self.claim.managed())?;
        if self.claim.read().is_none() {
            return Ok(None);
        }
        self.claim.add_holder(&holder_id)?;
        Ok(Some(PendingSessionHold {
            claim: self.claim.clone(),
            holder_id,
        }))
    }

    pub fn hold(
        &self,
        session_id: &str,
        pending_hold: Option<&PendingSessionHold>,
    ) -> Result<(), WorktreeError> {
        if let Some(pending) = pending_hold
            && pending.claim != self.claim
        {
            pending.release();
            return Err(WorktreeError::failed(
                &self.claim.name,
                "the session directory differs from the one its pending hold names",
            ));
        }
        if self.claim.read().is_none() {
            if let Some(pending) = pending_hold {
                pending.release();
            }
            return Ok(());
        }
        let added = self.claim.add_holder(session_id);
        if let Some(pending) = pending_hold {
            pending.release();
        }
        added?;
        self.claim.finish_starting();
        Ok(())
    }

    pub fn release_holder(&self, session_id: &str) -> Result<(), WorktreeError> {
        self.claim.remove_holder(session_id)
    }

    #[must_use]
    pub fn holders(&self) -> BTreeSet<String> {
        self.claim.holders()
    }

    pub fn forget(&self) {
        self.claim.delete();
    }

    pub fn prune(managed: &ManagedRoot, limit: usize) -> Result<usize, WorktreeError> {
        let _lock = PruneLock::acquire(managed)?;
        Self::reclaim_abandoned_reservations(managed);
        let mut claimed = WorktreeClaim::all(managed)
            .into_iter()
            .filter_map(|claim| {
                let record = claim.read()?;
                record.base_commit.as_ref()?;
                Some((record.claimed_at, record.reap_requested, claim))
            })
            .collect::<Vec<_>>();
        claimed.sort_by(|(left_at, _, left), (right_at, _, right)| {
            (left_at, &left.bucket, &left.name).cmp(&(right_at, &right.bucket, &right.name))
        });
        let claimed = claimed
            .into_iter()
            .map(|(_, reap_requested, claim)| (reap_requested, claim));
        let mut excess = claimed.len().saturating_sub(limit);
        let mut removed = 0;
        for (reap_requested, claim) in claimed {
            if !reap_requested && excess == 0 {
                continue;
            }
            if claim.is_starting() {
                continue;
            }
            let bucket = claim.bucket.clone();
            let name = claim.name.clone();
            let managed = Self::new(claim);
            let released = if reap_requested {
                managed.reap_if_requested()
            } else {
                managed.prune_with_snapshot().map(Some)
            };
            match released {
                Ok(None) => {}
                Ok(Some(release)) => {
                    if matches!(
                        release.outcome,
                        WorktreeReleaseOutcome::Removed | WorktreeReleaseOutcome::NotFound
                    ) {
                        excess = excess.saturating_sub(1);
                    }
                    if release.outcome == WorktreeReleaseOutcome::Removed {
                        removed += 1;
                    }
                }
                Err(error) => observability::log(
                    LogLevel::Warning,
                    &format!(
                        "Keeping managed worktree {bucket}/{name}: retention cleanup failed: {error}"
                    ),
                ),
            }
        }
        Ok(removed)
    }

    fn reclaim_abandoned_reservations(managed: &ManagedRoot) {
        for claim in WorktreeClaim::all(managed) {
            let Some(record) = claim.read() else {
                continue;
            };
            if record.base_commit.is_some() || claim.is_starting() || !claim.holders().is_empty() {
                continue;
            }
            let target = Self::new(claim.clone()).root();
            if target.is_symlink() || (target.exists() && !target.is_dir()) {
                continue;
            }
            if target.join(".git").is_file() {
                let Ok(base_commit) = GitRepo::at(&target).and_then(|repo| repo.head_commit())
                else {
                    continue;
                };
                let mut completed = record.clone();
                completed.base_commit = Some(base_commit);
                let _ = claim.write(&completed);
                continue;
            }
            let is_empty = match fs::read_dir(&target) {
                Ok(mut entries) => entries.next().is_none(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                Err(_) => continue,
            };
            if !is_empty {
                continue;
            }
            claim.delete();
            let _ = fs::remove_dir(&target);
            if record.branch_created
                && let Ok(repo) = GitRepo::open(&record.repo_root)
            {
                let _ = repo.delete_branch(&record.branch, false);
            }
        }
    }

    pub fn release(&self, session_id: Option<&str>) -> Result<WorktreeRelease, WorktreeError> {
        let Some(record) = self.claim.read() else {
            if session_id.is_none()
                && let Some(recovery) = self.claim.read_recovery()
            {
                self.discard_retained_snapshot(&recovery);
                return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::Removed)
                    .with_branch(&recovery.branch));
            }
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        if self.root().is_dir() && self.claim.is_starting() {
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_branch(&record.branch));
        }
        if let Some(session_id) = session_id {
            self.claim.remove_holder(session_id)?;
        }
        let remaining = self.claim.holders();
        if !remaining.is_empty() {
            observability::log(
                LogLevel::Debug,
                &format!(
                    "Keeping worktree {}: still held by {} session(s)",
                    self.claim.name,
                    remaining.len()
                ),
            );
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_branch(&record.branch));
        }
        self.release_unheld(&record, false)
    }

    #[must_use]
    pub fn holders_excluding(&self, session_id: Option<&str>) -> BTreeSet<String> {
        let mut held_by = self.claim.holders();
        if let Some(session_id) = session_id {
            held_by.remove(session_id);
        }
        held_by
    }

    pub fn probe_release(
        &self,
        session_id: Option<&str>,
    ) -> Result<WorktreeRelease, WorktreeError> {
        let Some(record) = self.claim.read() else {
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        let root = self.root();
        if !root.is_dir() {
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::NotFound));
        }
        let Some(base_commit) = record.base_commit.clone() else {
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        if self.claim.is_starting() || !self.holders_excluding(session_id).is_empty() {
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_branch(&record.branch));
        }
        let state = self
            .prepared_from(&record, &base_commit)
            .inspect_for_cleanup()?;
        if !state.is_clean() {
            return Ok(WorktreeRelease {
                outcome: WorktreeReleaseOutcome::KeptDirty,
                root: Some(root),
                branch: Some(record.branch.clone()),
                branch_deleted: false,
                reasons: state.reasons(),
                snapshot_ref: None,
            });
        }
        Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::Removed)
            .with_root(&root)
            .with_branch(&record.branch))
    }

    pub fn force_release(
        &self,
        session_id: Option<&str>,
        delete_branch: Option<bool>,
    ) -> Result<WorktreeRelease, WorktreeError> {
        let Some(record) = self.claim.read() else {
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        let root = self.root();
        if !root.is_dir() {
            self.claim.delete();
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::NotFound));
        }
        if self.claim.is_starting() || !self.holders_excluding(session_id).is_empty() {
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_branch(&record.branch));
        }
        let Some(base_commit) = record.base_commit.clone() else {
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        let delete_branch = delete_branch.unwrap_or(record.branch_created);
        self.prepared_from(&record, &base_commit)
            .remove(delete_branch)?;
        self.claim.delete();
        Ok(WorktreeRelease {
            outcome: WorktreeReleaseOutcome::Removed,
            root: Some(root),
            branch: Some(record.branch.clone()),
            branch_deleted: delete_branch,
            reasons: Vec::new(),
            snapshot_ref: None,
        })
    }

    pub fn reap(&self, request: Option<(&str, &str)>) -> Result<WorktreeRelease, WorktreeError> {
        let record = {
            let _lock = self.claim.locked()?;
            let Some(mut record) = self.claim.read() else {
                return Ok(WorktreeRelease::outcome(
                    WorktreeReleaseOutcome::KeptUnmanaged,
                ));
            };
            if let Some((requester_id, request_id)) = request {
                if record.reap_cancellations.contains(request_id) {
                    return Ok(
                        WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptCancelled)
                            .with_root(&self.root())
                            .with_branch(&record.branch),
                    );
                }
                let mut requests = record.reap_requests.clone();
                requests.insert(requester_id.to_owned(), request_id.to_owned());
                if !record.reap_requested || requests != record.reap_requests {
                    record.reap_requested = true;
                    record.reap_requests = requests;
                    self.claim.write(&record)?;
                }
            } else if !record.reap_requested {
                record.reap_requested = true;
                self.claim.write(&record)?;
            }
            record
        };
        self.reap_requested(&record)
    }

    pub fn reap_if_requested(&self) -> Result<Option<WorktreeRelease>, WorktreeError> {
        match self.claim.read() {
            Some(record) if record.reap_requested => self.reap_requested(&record).map(Some),
            _ => Ok(None),
        }
    }

    pub fn cancel_reap(
        &self,
        requester_id: Option<&str>,
        request_id: Option<&str>,
    ) -> Result<(), WorktreeError> {
        let _lock = self.claim.locked()?;
        let Some(record) = self.claim.read() else {
            return Ok(());
        };
        let Some(requester_id) = requester_id else {
            if record.reap_requested {
                let mut updated = record;
                updated.reap_requested = false;
                updated.reap_requests.clear();
                self.claim.write(&updated)?;
            }
            return Ok(());
        };
        let mut updated = record.clone();
        let current = updated.reap_requests.get(requester_id).cloned();
        let cancelled = request_id
            .map(ToOwned::to_owned)
            .or_else(|| current.clone());
        if let Some(cancelled) = &cancelled {
            updated.reap_cancellations.insert(cancelled.clone());
        }
        if current.is_some() && current == cancelled {
            updated.reap_requests.remove(requester_id);
        }
        updated.reap_requested = !updated.reap_requests.is_empty();
        if updated != record {
            self.claim.write(&updated)?;
        }
        Ok(())
    }

    fn reap_requested(&self, record: &WorktreeRecord) -> Result<WorktreeRelease, WorktreeError> {
        if self.claim.is_starting() || !self.claim.holders().is_empty() {
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_branch(&record.branch));
        }
        self.release_unheld(record, true)
    }

    fn discard_retained_snapshot(&self, recovery: &WorktreeRecoveryRecord) {
        self.claim.delete_recovery();
        let deleted = GitRepo::at(&recovery.repo_root).and_then(|repo| {
            repo.checked(
                ["update-ref", "-d", recovery.snapshot_ref.as_str()],
                &recovery.name,
            )
        });
        if let Err(error) = deleted {
            observability::log(
                LogLevel::Warning,
                &format!(
                    "Failed to delete retained snapshot {}: {error}",
                    recovery.snapshot_ref
                ),
            );
        }
    }

    fn prepared_from(&self, record: &WorktreeRecord, base_commit: &str) -> PreparedWorktree {
        let root = self.root();
        PreparedWorktree {
            name: self.claim.name.clone(),
            branch: record.branch.clone(),
            root: root.clone(),
            path: root,
            repo_root: record.repo_root.clone(),
            base_commit: base_commit.to_owned(),
            created: true,
            branch_created: record.branch_created,
            pending_hold: None,
        }
    }

    fn prune_with_snapshot(&self) -> Result<WorktreeRelease, WorktreeError> {
        let Some(record) = self.claim.read() else {
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        if self.claim.is_starting() || !self.claim.holders().is_empty() {
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_branch(&record.branch));
        }
        let root = self.root();
        if !root.is_dir() {
            self.claim.delete();
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::NotFound));
        }
        let Some(base_commit) = record.base_commit.clone() else {
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        let prepared = self.prepared_from(&record, &base_commit);
        let snapshot = match prepared.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                observability::log(
                    LogLevel::Warning,
                    &format!(
                        "Keeping worktree {}: retention snapshot failed: {error}",
                        root.display()
                    ),
                );
                return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptDirty)
                    .with_root(&root)
                    .with_branch(&record.branch));
            }
        };
        if self.claim.is_starting() || !self.claim.holders().is_empty() {
            observability::log(
                LogLevel::Info,
                &format!(
                    "Keeping worktree {}: claimed during inspection",
                    root.display()
                ),
            );
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_root(&root)
                .with_branch(&record.branch));
        }
        self.claim
            .write_recovery(&WorktreeRecoveryRecord::new(&record, &snapshot)?)?;
        prepared.remove(record.branch_created)?;
        self.claim.delete();
        observability::log(
            LogLevel::Info,
            &format!("Pruned worktree {} after saving {snapshot}", root.display()),
        );
        Ok(WorktreeRelease {
            outcome: WorktreeReleaseOutcome::Removed,
            root: Some(root),
            branch: Some(record.branch.clone()),
            branch_deleted: record.branch_created,
            reasons: Vec::new(),
            snapshot_ref: Some(snapshot),
        })
    }

    pub fn restore(&self, cwd: &Path) -> Result<bool, WorktreeError> {
        let requested = resolve_lenient(&expand_home(cwd));
        let root = self.root();
        if !requested.starts_with(&root) {
            return Err(WorktreeError::failed(
                &self.claim.name,
                format!(
                    "path `{}` is outside worktree `{}`",
                    requested.display(),
                    root.display()
                ),
            ));
        }
        let _lock = PruneLock::acquire(self.claim.managed())?;
        self.restore_locked(&requested, &root)
    }

    fn restore_locked(&self, requested: &Path, root: &Path) -> Result<bool, WorktreeError> {
        let Some(recovery) = self.claim.read_recovery() else {
            return Ok(false);
        };
        let occupied = || {
            WorktreeError::failed(
                &self.claim.name,
                format!("cannot restore into occupied path `{}`", root.display()),
            )
        };
        if self.claim.is_starting() {
            return Err(WorktreeError::failed(
                &self.claim.name,
                format!("a restore is already in progress for `{}`", root.display()),
            ));
        }
        if !root.is_symlink()
            && root.is_dir()
            && fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_none())
        {
            fs::remove_dir(root).map_err(|_| occupied())?;
        }
        if root.exists() {
            let record = self.claim.read().ok_or_else(occupied)?;
            if record.base_commit.is_none() {
                return Err(occupied());
            }
            let repository = WorktreeRepository::open(&record.repo_root, self.claim.managed())?;
            validate_existing_worktree(root, &record.branch, &repository.paths()?.common_git_dir)?;
            ensure_saved_directory(&self.claim.name, requested)?;
            self.claim.delete_recovery();
            return Ok(false);
        }
        let repository = WorktreeRepository::open(&recovery.repo_root, self.claim.managed())?;
        repository.restore(&self.claim, &recovery)?;
        if let Err(error) = ensure_saved_directory(&self.claim.name, requested) {
            self.claim.finish_starting();
            return Err(error);
        }
        self.claim.delete_recovery();
        observability::log(
            LogLevel::Info,
            &format!(
                "Restored retained worktree {} from {}",
                root.display(),
                recovery.snapshot_ref
            ),
        );
        Ok(true)
    }

    fn release_unheld(
        &self,
        record: &WorktreeRecord,
        snapshot_before_removal: bool,
    ) -> Result<WorktreeRelease, WorktreeError> {
        let root = self.root();
        if !root.is_dir() {
            self.claim.delete();
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::NotFound));
        }
        let Some(base_commit) = record.base_commit.clone() else {
            return Ok(WorktreeRelease::outcome(
                WorktreeReleaseOutcome::KeptUnmanaged,
            ));
        };
        let prepared = self.prepared_from(record, &base_commit);
        let state = prepared.inspect_for_cleanup()?;
        let mut snapshot = None;
        if snapshot_before_removal || !state.is_clean() {
            match prepared.snapshot() {
                Ok(saved) => snapshot = Some(saved),
                Err(error) => {
                    observability::log(
                        LogLevel::Warning,
                        &format!(
                            "Keeping worktree {} on branch {}: {} could not be saved ({error})",
                            root.display(),
                            record.branch,
                            state.reasons().join(", ")
                        ),
                    );
                    return Ok(WorktreeRelease {
                        outcome: WorktreeReleaseOutcome::KeptDirty,
                        root: Some(root),
                        branch: Some(record.branch.clone()),
                        branch_deleted: false,
                        reasons: state.reasons(),
                        snapshot_ref: None,
                    });
                }
            }
        }
        let late = self.claim.holders();
        if !late.is_empty() {
            observability::log(
                LogLevel::Info,
                &format!(
                    "Keeping worktree {}: {} session(s) joined during inspection",
                    root.display(),
                    late.len()
                ),
            );
            return Ok(WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptInUse)
                .with_root(&root)
                .with_branch(&record.branch));
        }
        let mut record = record.clone();
        if snapshot_before_removal {
            match self.claim.read() {
                None => {
                    return Ok(
                        WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptUnmanaged)
                            .with_root(&root),
                    );
                }
                Some(current) if !current.reap_requested => {
                    return Ok(
                        WorktreeRelease::outcome(WorktreeReleaseOutcome::KeptCancelled)
                            .with_root(&root)
                            .with_branch(&current.branch),
                    );
                }
                Some(current) => record = current,
            }
            if let Some(saved) = &snapshot {
                self.claim
                    .write_recovery(&WorktreeRecoveryRecord::new(&record, saved)?)?;
            }
        }
        prepared.remove(record.branch_created)?;
        self.claim.delete();
        if let Some(saved) = &snapshot {
            observability::log(
                LogLevel::Info,
                &format!(
                    "Removed worktree {}, which still had {}. Recover it with: git -C {} switch -c {} {saved}",
                    root.display(),
                    state.reasons().join(", "),
                    record.repo_root.display(),
                    self.claim.name
                ),
            );
        }
        Ok(WorktreeRelease {
            outcome: WorktreeReleaseOutcome::Removed,
            root: Some(root),
            branch: Some(record.branch.clone()),
            branch_deleted: record.branch_created,
            reasons: Vec::new(),
            snapshot_ref: snapshot,
        })
    }
}

fn ensure_saved_directory(name: &str, requested: &Path) -> Result<(), WorktreeError> {
    if requested.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(requested).map_err(|_| {
        WorktreeError::failed(
            name,
            format!(
                "the saved directory `{}` is missing from the restored worktree",
                requested.display()
            ),
        )
    })
}
