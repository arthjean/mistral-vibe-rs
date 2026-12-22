use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::path::{Component, Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use serde::{Deserialize, Serialize};

use crate::atomic_file::{FileLock, FileMode, open_private_lock, write_atomically};
use crate::platform::resolve_lenient;
use crate::sync::lock;
use crate::time::UtcTimestamp;

use super::{ManagedRoot, WorktreeError};

pub const CLAIMS_DIR_NAME: &str = ".claims";
const RECORD_FILENAME: &str = "record.json";
const RECOVERY_FILENAME: &str = "recovery.json";
const HOLDERS_DIR_NAME: &str = "holders";
const STARTING_HOLDER: &str = ".starting";
const PRUNE_LOCK_FILENAME: &str = ".prune";
const REGISTRY_LOCK_FILENAME: &str = ".registry";

static HELD_FILES: LazyLock<Mutex<HashMap<PathBuf, (File, usize)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecord {
    #[serde(default = "record_version")]
    pub version: u32,
    pub name: String,
    pub branch: String,
    pub repo_root: PathBuf,
    #[serde(default)]
    pub base_commit: Option<String>,
    pub branch_created: bool,
    #[serde(with = "timestamp")]
    pub claimed_at: UtcTimestamp,
    #[serde(default)]
    pub reap_requested: bool,
    #[serde(default)]
    pub reap_requests: BTreeMap<String, String>,
    #[serde(default)]
    pub reap_cancellations: BTreeSet<String>,
}

const fn record_version() -> u32 {
    1
}

impl WorktreeRecord {
    #[must_use]
    pub fn new(name: &str, branch: &str, repo_root: &Path, branch_created: bool) -> Self {
        Self {
            version: 1,
            name: name.to_owned(),
            branch: branch.to_owned(),
            repo_root: repo_root.to_path_buf(),
            base_commit: None,
            branch_created,
            claimed_at: UtcTimestamp::now(),
            reap_requested: false,
            reap_requests: BTreeMap::new(),
            reap_cancellations: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeRecoveryRecord {
    #[serde(default = "record_version")]
    pub version: u32,
    pub name: String,
    pub branch: String,
    pub repo_root: PathBuf,
    pub base_commit: String,
    pub snapshot_ref: String,
    #[serde(with = "timestamp")]
    pub removed_at: UtcTimestamp,
}

impl WorktreeRecoveryRecord {
    pub fn new(record: &WorktreeRecord, snapshot_ref: &str) -> Result<Self, WorktreeError> {
        let base_commit = record.base_commit.clone().ok_or_else(|| {
            WorktreeError::record("an incomplete worktree claim cannot be recovered")
        })?;
        Ok(Self {
            version: 1,
            name: record.name.clone(),
            branch: record.branch.clone(),
            repo_root: record.repo_root.clone(),
            base_commit,
            snapshot_ref: snapshot_ref.to_owned(),
            removed_at: UtcTimestamp::now(),
        })
    }
}

mod timestamp {
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::time::UtcTimestamp;

    pub(super) fn serialize<S: Serializer>(
        value: &UtcTimestamp,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let rendered = value.to_iso8601();
        let rendered = rendered
            .strip_suffix("+00:00")
            .map_or_else(|| rendered.clone(), |head| format!("{head}Z"));
        serializer.serialize_str(&rendered)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<UtcTimestamp, D::Error> {
        let text = String::deserialize(deserializer)?;
        UtcTimestamp::parse_pydantic(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("not an ISO 8601 instant: {text}")))
    }
}

#[must_use]
pub fn managed_bucket_name(repo_root: &Path, common_git_dir: &Path) -> String {
    let digest = crate::text::sha256_hex(
        crate::platform::strip_verbatim_prefix(&common_git_dir.to_string_lossy()).as_bytes(),
    );
    let repository_name = repo_root
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    format!(
        "{repository_name}-{}",
        &digest[..super::REPOSITORY_DIGEST_LENGTH]
    )
}

fn directory_lock(managed: &ManagedRoot, name: &str) -> Result<FileLock, WorktreeError> {
    let root = managed.claims();
    fs::create_dir_all(&root).map_err(|source| WorktreeError::io(&root, source))?;
    let path = root.join(name);
    FileLock::acquire(&path).map_err(|source| WorktreeError::io(&path, source))
}

pub struct PruneLock {
    _lock: FileLock,
}

impl PruneLock {
    pub fn acquire(managed: &ManagedRoot) -> Result<Self, WorktreeError> {
        Ok(Self {
            _lock: directory_lock(managed, PRUNE_LOCK_FILENAME)?,
        })
    }
}

pub struct ClaimLock {
    _lock: FileLock,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WorktreeClaim {
    managed: ManagedRoot,
    pub bucket: String,
    pub name: String,
}

impl WorktreeClaim {
    #[must_use]
    pub fn new(managed: &ManagedRoot, bucket: &str, name: &str) -> Self {
        Self {
            managed: managed.clone(),
            bucket: bucket.to_owned(),
            name: name.to_owned(),
        }
    }

    #[must_use]
    pub fn locate(managed: &ManagedRoot, path: &Path) -> Option<Self> {
        let resolved = resolve_lenient(path);
        let relative = resolved.strip_prefix(managed.path()).ok()?;
        let mut parts = relative
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
                _ => None,
            });
        let bucket = parts.next()?;
        let name = parts.next()?;
        (bucket != CLAIMS_DIR_NAME).then(|| Self::new(managed, &bucket, &name))
    }

    #[must_use]
    pub fn in_bucket(managed: &ManagedRoot, bucket: &str) -> Vec<Self> {
        let Ok(entries) = fs::read_dir(managed.claims().join(bucket)) else {
            return Vec::new();
        };
        let mut claims = entries
            .filter_map(Result::ok)
            .map(|entry| Self::new(managed, bucket, &entry.file_name().to_string_lossy()))
            .collect::<Vec<_>>();
        claims.sort_by(|left, right| left.name.cmp(&right.name));
        claims
    }

    #[must_use]
    pub fn all(managed: &ManagedRoot) -> Vec<Self> {
        let Ok(entries) = fs::read_dir(managed.claims()) else {
            return Vec::new();
        };
        let mut buckets = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        buckets.sort();
        buckets
            .iter()
            .flat_map(|bucket| Self::in_bucket(managed, bucket))
            .collect()
    }

    #[must_use]
    pub fn managed(&self) -> &ManagedRoot {
        &self.managed
    }

    #[must_use]
    pub fn directory(&self) -> PathBuf {
        self.managed.claims().join(&self.bucket).join(&self.name)
    }

    pub fn locked(&self) -> Result<ClaimLock, WorktreeError> {
        Ok(ClaimLock {
            _lock: directory_lock(&self.managed, REGISTRY_LOCK_FILENAME)?,
        })
    }

    pub fn write(&self, record: &WorktreeRecord) -> Result<(), WorktreeError> {
        self.write_json(RECORD_FILENAME, record)
    }

    #[must_use]
    pub fn read(&self) -> Option<WorktreeRecord> {
        read_json(&self.directory().join(RECORD_FILENAME))
    }

    #[must_use]
    pub fn has_recovery(&self) -> bool {
        self.directory().join(RECOVERY_FILENAME).exists()
    }

    pub fn write_recovery(&self, recovery: &WorktreeRecoveryRecord) -> Result<(), WorktreeError> {
        self.write_json(RECOVERY_FILENAME, recovery)
    }

    #[must_use]
    pub fn read_recovery(&self) -> Option<WorktreeRecoveryRecord> {
        read_json(&self.directory().join(RECOVERY_FILENAME))
    }

    pub fn delete_recovery(&self) {
        let _ = fs::remove_file(self.directory().join(RECOVERY_FILENAME));
        self.discard_empty_directories();
    }

    pub fn delete(&self) {
        self.finish_starting();
        let _ = fs::remove_file(self.directory().join(RECORD_FILENAME));
        self.discard_empty_directories();
    }

    fn discard_empty_directories(&self) {
        let directory = self.directory();
        let bucket = directory.parent().map(Path::to_path_buf);
        let candidates = [
            Some(directory.join(HOLDERS_DIR_NAME)),
            Some(directory),
            bucket,
        ];
        for candidate in candidates.into_iter().flatten() {
            match fs::remove_dir(&candidate) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return,
            }
        }
    }

    fn holder_path(&self, session_id: &str) -> Result<PathBuf, WorktreeError> {
        let holders = self.directory().join(HOLDERS_DIR_NAME);
        let mut components = Path::new(session_id).components();
        let single = matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(_)), None)
        );
        if session_id.is_empty() || !single || session_id.contains(['/', '\\']) {
            return Err(WorktreeError::record(format!(
                "unusable worktree holder id {session_id:?}"
            )));
        }
        Ok(holders.join(session_id))
    }

    pub fn add_holder(&self, session_id: &str) -> Result<(), WorktreeError> {
        self.acquire_holder(&self.holder_path(session_id)?, true)
    }

    pub fn remove_holder(&self, session_id: &str) -> Result<(), WorktreeError> {
        self.release_holder(&self.holder_path(session_id)?);
        if !self.directory().join(RECORD_FILENAME).exists() {
            self.discard_empty_directories();
        }
        Ok(())
    }

    #[must_use]
    pub fn holders(&self) -> BTreeSet<String> {
        self.live_holders(|name| name != STARTING_HOLDER)
    }

    pub fn mark_starting(&self) -> Result<(), WorktreeError> {
        self.acquire_holder(&self.holder_path(STARTING_HOLDER)?, false)
    }

    pub fn finish_starting(&self) {
        if let Ok(path) = self.holder_path(STARTING_HOLDER) {
            self.release_holder(&path);
        }
        self.discard_empty_directories();
    }

    #[must_use]
    pub fn is_starting(&self) -> bool {
        !self.live_holders(|name| name == STARTING_HOLDER).is_empty()
    }

    fn acquire_holder(&self, holder: &Path, reference_counted: bool) -> Result<(), WorktreeError> {
        if let Some(parent) = holder.parent() {
            fs::create_dir_all(parent).map_err(|source| WorktreeError::io(parent, source))?;
        }
        let _registry = directory_lock(&self.managed, REGISTRY_LOCK_FILENAME)?;
        let mut held = lock(&HELD_FILES);
        if let Some(entry) = held.get_mut(holder) {
            if !reference_counted {
                return Err(WorktreeError::record(format!(
                    "worktree holder {:?} is already active",
                    file_name(holder)
                )));
            }
            entry.1 += 1;
            return Ok(());
        }
        let file = open_private_lock(holder).map_err(|source| WorktreeError::io(holder, source))?;
        if fs2::FileExt::try_lock_exclusive(&file).is_err() {
            return Err(WorktreeError::record(format!(
                "worktree holder {:?} is already active",
                file_name(holder)
            )));
        }
        held.insert(holder.to_path_buf(), (file, 1));
        Ok(())
    }

    fn release_holder(&self, holder: &Path) {
        if !holder.exists() && !holder_is_owned(holder) {
            return;
        }
        let Ok(_registry) = directory_lock(&self.managed, REGISTRY_LOCK_FILENAME) else {
            return;
        };
        let mut held = lock(&HELD_FILES);
        if let Some(entry) = held.get_mut(holder) {
            if entry.1 > 1 {
                entry.1 -= 1;
                return;
            }
            if let Some((file, _)) = held.remove(holder) {
                let _ = fs2::FileExt::unlock(&file);
                drop(file);
                let _ = fs::remove_file(holder);
            }
            return;
        }
        drop(held);
        discard_stale_holder(holder);
    }

    fn live_holders(&self, keep: impl Fn(&str) -> bool) -> BTreeSet<String> {
        let directory = self.directory().join(HOLDERS_DIR_NAME);
        let mut live = BTreeSet::new();
        let Ok(_registry) = directory_lock(&self.managed, REGISTRY_LOCK_FILENAME) else {
            return live;
        };
        let Ok(entries) = fs::read_dir(&directory) else {
            return live;
        };
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if keep(&name) && holder_is_live(&entry.path()) {
                live.insert(name);
            }
        }
        live
    }

    fn write_json(&self, file: &str, value: &impl Serialize) -> Result<(), WorktreeError> {
        let directory = self.directory();
        fs::create_dir_all(&directory).map_err(|source| WorktreeError::io(&directory, source))?;
        let target = directory.join(file);
        let rendered = serde_json::to_string_pretty(value)
            .map_err(|error| WorktreeError::record(error.to_string()))?;
        write_atomically(&target, file, rendered.as_bytes(), FileMode::Private)
            .map_err(|error| WorktreeError::io(&target, error.source))
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn holder_is_owned(holder: &Path) -> bool {
    lock(&HELD_FILES).contains_key(holder)
}

fn holder_is_live(holder: &Path) -> bool {
    holder_is_owned(holder) || !discard_stale_holder(holder)
}

fn discard_stale_holder(holder: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).append(true).open(holder) else {
        return false;
    };
    if fs2::FileExt::try_lock_exclusive(&file).is_err() {
        return false;
    }
    let _ = fs2::FileExt::unlock(&file);
    drop(file);
    fs::remove_file(holder).is_ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSessionHold {
    pub claim: WorktreeClaim,
    pub holder_id: String,
}

impl PendingSessionHold {
    pub fn release(&self) {
        let _ = self.claim.remove_holder(&self.holder_id);
    }
}
