#![allow(
    clippy::panic,
    reason = "the gate is test machinery: a skip under the require-live mode is the calling test \
              failing"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use super::manifest::{Kind, Manifest, ManifestEntry};
use super::replay::repository;
use super::{PREVIOUS_COMMIT, REFERENCE_COMMIT};

pub const REQUIRE_LIVE: &str = "VIBE_PARITY_REQUIRE_LIVE";

pub const ATTESTATION: &str = "attestation.json";

pub const ATTESTATION_SCHEMA: u32 = 1;

pub const MATERIALIZE: &str = "python3 scripts/parity/repin.py materialize";

pub const TREES: [&str; 2] = [SOURCE, ".venv"];

pub const SOURCE: &str = "source";

#[must_use]
pub fn source_tree(root: &Path) -> PathBuf {
    root.join(SOURCE)
}

const UNATTESTED_DIRECTORIES: [&str; 1] = ["__pycache__"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Missing,
    Drift,
    Platform,
    Transition,
}

impl Class {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Missing => "missing",
            Self::Drift => "environment-drift",
            Self::Platform => "platform",
            Self::Transition => "transition",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub class: Class,
    pub detail: String,
}

impl Refusal {
    fn missing(detail: String) -> Self {
        Self {
            class: Class::Missing,
            detail,
        }
    }

    fn drift(commit: &str, detail: impl std::fmt::Display) -> Self {
        Self {
            class: Class::Drift,
            detail: format!(
                "environment for {} no longer matches its attestation ({detail}); rerun \
                 `{MATERIALIZE} {commit}`",
                short(commit)
            ),
        }
    }

    #[must_use]
    pub fn message(&self, probe: &str) -> String {
        match self.class {
            Class::Missing | Class::Platform | Class::Transition => {
                format!("skipping the live {probe} probe: {}", self.detail)
            }
            Class::Drift => format!("refusing the live {probe} probe: {}", self.detail),
        }
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

#[must_use]
pub fn cache() -> PathBuf {
    repository().join(".parity")
}

#[must_use]
pub fn environment_root(cache: &Path, commit: &str) -> PathBuf {
    cache.join(format!("reference-{}", short(commit)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attestation {
    schema_version: u32,
    commit: String,
    #[serde(default)]
    files: BTreeMap<String, (u64, u64, String)>,
}

pub fn verify(root: &Path, commit: &str) -> Result<(), Refusal> {
    if !root.is_dir() {
        return Err(Refusal::missing(format!(
            "no attested environment for {}; run `{MATERIALIZE} {commit}`",
            short(commit)
        )));
    }
    let bytes = match fs::read(root.join(ATTESTATION)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(Refusal::missing(format!(
                "{} holds no attestation, so it is a partial environment; run `{MATERIALIZE} \
                 {commit}`",
                root.display()
            )));
        }
        Err(error) => {
            return Err(Refusal::drift(
                commit,
                format!("its attestation is unreadable: {error}"),
            ));
        }
    };
    let text = String::from_utf8(bytes)
        .map_err(|_| Refusal::drift(commit, "its attestation is not UTF-8"))?;
    let attestation: Attestation = serde_json::from_str(&text).map_err(|error| {
        Refusal::drift(commit, format!("its attestation does not parse: {error}"))
    })?;
    if attestation.schema_version != ATTESTATION_SCHEMA {
        return Err(Refusal::drift(
            commit,
            format!("its attestation is not at schema {ATTESTATION_SCHEMA}"),
        ));
    }
    if attestation.commit != commit {
        return Err(Refusal::drift(
            commit,
            format!("its attestation names {}", attestation.commit),
        ));
    }
    if attestation.files.is_empty() {
        return Err(Refusal::drift(commit, "its attestation lists no files"));
    }
    let mut present = BTreeSet::new();
    for tree in TREES {
        walk(root, Path::new(tree), &mut present)
            .map_err(|error| Refusal::drift(commit, format!("{tree} is unreadable: {error}")))?;
    }
    for (relative, (size, modified, digest)) in &attestation.files {
        if !present.contains(relative) {
            return Err(Refusal::drift(commit, format!("{relative} is missing")));
        }
        let path = root.join(relative);
        let metadata = fs::metadata(&path)
            .map_err(|error| Refusal::drift(commit, format!("{relative}: {error}")))?;
        if metadata.len() != *size {
            return Err(Refusal::drift(commit, format!("{relative} changed size")));
        }
        if modified_ns(&metadata) != Some(*modified)
            && sha256_file(&path).ok().as_deref() != Some(digest.as_str())
        {
            return Err(Refusal::drift(commit, format!("{relative} changed")));
        }
    }
    if let Some(added) = present
        .iter()
        .find(|relative| !attestation.files.contains_key(*relative))
    {
        return Err(Refusal::drift(
            commit,
            format!("{added} is not in the attestation"),
        ));
    }
    Ok(())
}

fn walk(root: &Path, relative: &Path, found: &mut BTreeSet<String>) -> io::Result<()> {
    let directory = root.join(relative);
    if !directory.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(&directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let child = relative.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            if !UNATTESTED_DIRECTORIES.iter().any(|skip| name == *skip) {
                walk(root, &child, found)?;
            }
        } else if kind.is_file() || (kind.is_symlink() && entry.path().is_file()) {
            let components: Vec<String> = child
                .components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned())
                .collect();
            found.insert(components.join("/"));
        }
    }
    Ok(())
}

fn modified_ns(metadata: &fs::Metadata) -> Option<u64> {
    let since = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    u64::try_from(since.as_nanos()).ok()
}

fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn verified(commit: &str) -> Result<PathBuf, Refusal> {
    static VERIFIED: OnceLock<Mutex<BTreeMap<String, Result<PathBuf, Refusal>>>> = OnceLock::new();
    let mut verified = VERIFIED
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    verified
        .entry(commit.to_owned())
        .or_insert_with(|| {
            let root = environment_root(&cache(), commit);
            verify(&root, commit).map(|()| root)
        })
        .clone()
}

#[must_use]
pub fn live_required() -> bool {
    std::env::var(REQUIRE_LIVE).is_ok_and(|value| value.trim() == "1")
}

pub fn pinned_environment() -> Result<PathBuf, Refusal> {
    verified(REFERENCE_COMMIT)
}

pub fn environment_at(commit: &str) -> Result<PathBuf, Refusal> {
    verified(commit)
}

pub fn probe_commit(manifest: &Manifest, file: &str, previous: &str) -> Result<String, Refusal> {
    let file = file.replace('\\', "/");
    let owner = |entry: &ManifestEntry| -> Option<String> {
        (entry.kind != Kind::Fixture)
            .then(|| entry.test.split_once("::"))
            .flatten()
            .map(|(owner, _)| owner.to_owned())
    };
    let directory = format!("{}/", file.trim_end_matches(".rs"));
    let mut owned: Vec<&ManifestEntry> = manifest
        .entries
        .iter()
        .filter(|entry| owner(entry).is_some_and(|owner| owner == file))
        .collect();
    if owned.is_empty() {
        owned = manifest
            .entries
            .iter()
            .filter(|entry| owner(entry).is_some_and(|owner| owner.starts_with(&directory)))
            .collect();
    }
    let commits: BTreeSet<&str> = owned
        .into_iter()
        .map(|entry| {
            let left = !previous.is_empty()
                && entry.commit.as_deref() == Some(previous)
                && manifest.transition.contains(&entry.corpus);
            if left { previous } else { REFERENCE_COMMIT }
        })
        .collect();
    match commits.len() {
        0 => Ok(REFERENCE_COMMIT.to_owned()),
        1 => Ok(commits
            .into_iter()
            .next()
            .unwrap_or(REFERENCE_COMMIT)
            .to_owned()),
        _ => Err(Refusal {
            class: Class::Transition,
            detail: format!(
                "{file} replays corpora at both {} and {} while the re-pin is rolling; \
                 recapture the rest of them at the target with `python3 \
                 scripts/parity/repin.py capture <corpus>`",
                short(REFERENCE_COMMIT),
                short(previous)
            ),
        }),
    }
}

fn probe_environment(file: &str) -> Result<PathBuf, Refusal> {
    if PREVIOUS_COMMIT.is_empty() {
        return pinned_environment();
    }
    probe_commit(&super::manifest::load(), file, PREVIOUS_COMMIT)
        .and_then(|commit| environment_at(&commit))
}

pub const CORPUS_PLATFORM: &str = "linux";

#[must_use]
pub fn platform_refusal(os: &str) -> Option<Refusal> {
    (os != CORPUS_PLATFORM).then(|| Refusal {
        class: Class::Platform,
        detail: format!(
            "the committed corpora were captured on {CORPUS_PLATFORM} and the reference \
             answers differently on {os} (`docs/parity.md`, \"Live probes on Windows\"); live \
             measurement runs on {CORPUS_PLATFORM}"
        ),
    })
}

#[must_use]
#[track_caller]
pub fn gate(probe: &str) -> Option<PathBuf> {
    let file = std::panic::Location::caller().file();
    let verdict =
        platform_refusal(std::env::consts::OS).map_or_else(|| probe_environment(file), Err);
    decide(probe, verdict, live_required(), &records())
}

#[must_use]
#[track_caller]
pub fn gate_native(probe: &str) -> Option<PathBuf> {
    let file = std::panic::Location::caller().file();
    decide(probe, probe_environment(file), live_required(), &records())
}

pub(super) fn decide(
    probe: &str,
    verdict: Result<PathBuf, Refusal>,
    required: bool,
    records: &Path,
) -> Option<PathBuf> {
    match verdict {
        Ok(root) => {
            let commit = attested_commit(&root).unwrap_or_else(|| REFERENCE_COMMIT.to_owned());
            append(
                &records.join("probes.jsonl"),
                &json!({"probe": probe, "commit": commit, "test": test_name()}),
            );
            Some(root)
        }
        Err(refusal) => {
            let message = refusal.message(probe);
            append(
                &records.join("skips.jsonl"),
                &json!({
                    "probe": probe,
                    "class": refusal.class.as_str(),
                    "commit": REFERENCE_COMMIT,
                    "test": test_name(),
                    "reason": message,
                }),
            );
            assert!(
                !required,
                "{REQUIRE_LIVE}=1 and {message}; the committed corpus replayed regardless"
            );
            eprintln!("{message}");
            eprintln!("the committed corpus replayed regardless");
            None
        }
    }
}

fn attested_commit(root: &Path) -> Option<String> {
    let text = fs::read_to_string(root.join(ATTESTATION)).ok()?;
    serde_json::from_str::<Value>(&text)
        .ok()?
        .get("commit")?
        .as_str()
        .map(str::to_owned)
}

pub(super) fn test_name() -> Value {
    std::thread::current()
        .name()
        .filter(|name| *name != "main")
        .map_or(Value::Null, |name| Value::String(name.to_owned()))
}

#[must_use]
pub fn records() -> PathBuf {
    let target = std::env::var_os("CARGO_TARGET_DIR").map_or_else(
        || repository().join("target"),
        |target| {
            let target = PathBuf::from(target);
            if target.is_absolute() {
                target
            } else {
                repository().join(target)
            }
        },
    );
    target.join("parity")
}

pub fn record(name: &str, line: &Value) {
    append(&records().join(name), line);
}

fn append(path: &Path, line: &Value) {
    let mut text = line.to_string();
    text.push('\n');
    let written = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| {
            fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?
                .write_all(text.as_bytes())
        });
    if let Err(error) = written {
        eprintln!("could not record to {}: {error}", path.display());
    }
}
