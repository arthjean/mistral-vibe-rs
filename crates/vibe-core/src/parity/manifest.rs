#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the manifest is test machinery: a check that fails is the calling test failing"
)]

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde::Deserialize;
use serde_json::Value;

use super::replay::repository;
use super::{PREVIOUS_COMMIT, REFERENCE_COMMIT};

pub const MANIFEST: &str = "scripts/parity/manifest.json";

pub const MANIFEST_SCHEMA: u32 = 1;

pub const REPIN: &str = "python3 scripts/parity/repin.py";

pub const METADATA_KEYS: [&str; 8] = [
    "commit",
    "note",
    "platform",
    "reference",
    "referenceCommit",
    "schemaVersion",
    "unavailable",
    "version",
];

pub const FLOOR_PERCENT: usize = 95;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub schema_version: u32,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub transition: Vec<String>,
    pub entries: Vec<ManifestEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Corpus,
    Assembled,
    Fixture,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ManifestEntry {
    pub corpus: String,
    pub kind: Kind,
    #[serde(default)]
    pub driver: Option<Vec<String>>,
    #[serde(default)]
    pub output: Option<String>,
    #[serde(default)]
    pub output_root: Option<String>,
    pub test: String,
    pub row: String,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub off_target: bool,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub count: Option<usize>,
    #[serde(default)]
    pub floors: BTreeMap<String, usize>,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub debt: Option<DebtRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DebtRecord {
    pub sha256: String,
    pub measured_against: String,
}

impl Manifest {
    #[must_use]
    pub fn accepted_for(&self, corpus: &str) -> Vec<&'static str> {
        accepted_commits(&self.transition, PREVIOUS_COMMIT, corpus)
    }

    #[must_use]
    pub fn commit_of(&self, corpus: &str) -> Option<&str> {
        self.entry(corpus).and_then(|entry| entry.commit.as_deref())
    }

    #[must_use]
    pub fn entry(&self, corpus: &str) -> Option<&ManifestEntry> {
        self.entries.iter().find(|entry| entry.corpus == corpus)
    }
}

#[must_use]
pub fn accepted_commits<'p>(
    transition: &[String],
    previous: &'p str,
    corpus: &str,
) -> Vec<&'p str> {
    let listed = !previous.is_empty() && transition.iter().any(|named| named == corpus);
    std::iter::once(REFERENCE_COMMIT)
        .chain(listed.then_some(previous))
        .collect()
}

#[must_use]
pub fn transition_problems(manifest: &Manifest, previous: &str) -> Vec<String> {
    let mut problems = Vec::new();
    if !previous.is_empty() && manifest.transition.is_empty() {
        problems.push(format!(
            "the transition list is empty but the pin still names the previous commit \
             {previous}; clear `PREVIOUS_COMMIT` in crates/vibe-core/src/parity.rs and \
             scripts/parity/pin.py to close the transition"
        ));
    }
    if previous.is_empty() && !manifest.transition.is_empty() {
        problems.push(format!(
            "the transition list names {} corpora but `PREVIOUS_COMMIT` is empty; declare the \
             commit the re-pin left in both pin sources, or empty the list",
            manifest.transition.len()
        ));
    }
    if !previous.is_empty() && previous == REFERENCE_COMMIT {
        problems.push(format!(
            "`PREVIOUS_COMMIT` is the target {REFERENCE_COMMIT}; a transition leaves another \
             commit"
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for corpus in &manifest.transition {
        if !seen.insert(corpus.as_str()) {
            problems.push(format!("the transition list names {corpus} twice"));
        }
        match manifest.entry(corpus) {
            None => problems.push(format!(
                "the transition list names {corpus}, which is not a manifest entry"
            )),
            Some(entry) if entry.commit.as_deref() == Some(REFERENCE_COMMIT) => {
                problems.push(format!(
                    "the transition list names {corpus}, which is already at the target \
                     {REFERENCE_COMMIT}; drop it from the list"
                ));
            }
            Some(_) => {}
        }
    }
    problems
}

#[must_use]
pub fn load() -> Manifest {
    let path = repository().join(MANIFEST);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "the parity manifest {} is unreadable: {error}",
            path.display()
        )
    });
    let manifest: Manifest = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("the parity manifest {MANIFEST} does not parse: {error}"));
    assert_eq!(
        manifest.schema_version, MANIFEST_SCHEMA,
        "{MANIFEST} is at schema {}, not {MANIFEST_SCHEMA}",
        manifest.schema_version
    );
    manifest
}

#[must_use]
pub fn recorded_commit(corpus: &Value) -> Option<&str> {
    corpus
        .pointer("/reference/commit")
        .and_then(Value::as_str)
        .or_else(|| corpus.get("referenceCommit").and_then(Value::as_str))
        .or_else(|| corpus.get("commit").and_then(Value::as_str))
}

#[must_use]
pub fn names_reference(corpus: &Value) -> bool {
    corpus.get("reference").is_some() || recorded_commit(corpus).is_some()
}

#[must_use]
pub fn families(corpus: &Value) -> BTreeMap<String, usize> {
    corpus
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| !METADATA_KEYS.contains(&key.as_str()))
        .filter_map(|(key, value)| {
            let count = match value {
                Value::Array(items) => items.len(),
                Value::Object(items) => items.len(),
                _ => return None,
            };
            Some((key.clone(), count))
        })
        .collect()
}

#[must_use]
pub fn minimum_floor(count: usize) -> usize {
    (count * FLOOR_PERCENT).div_ceil(100)
}

#[must_use]
pub fn content_problems(entry: &ManifestEntry, text: &str, accepted: &[&str]) -> Vec<String> {
    let corpus = &entry.corpus;
    let capture = format!("`{REPIN} capture {corpus}`");
    let mut problems = Vec::new();
    let Ok(document) = serde_json::from_str::<Value>(text) else {
        return vec![format!("{corpus} does not parse as JSON")];
    };
    let recorded = recorded_commit(&document);
    if entry.kind == Kind::Fixture {
        if let Some(recorded) = recorded.filter(|commit| !accepted.contains(commit)) {
            problems.push(off_commit(corpus, recorded, accepted));
        }
        return problems;
    }
    match recorded {
        None => problems.push(format!("{corpus} records no reference commit")),
        Some(recorded) if !accepted.contains(&recorded) => {
            problems.push(off_commit(corpus, recorded, accepted));
        }
        Some(recorded) if entry.commit.as_deref() != Some(recorded) => problems.push(format!(
            "{corpus} records commit {recorded} and the manifest records {}; recapture it with \
             {capture}",
            entry.commit.as_deref().unwrap_or("none")
        )),
        Some(_) => {}
    }
    let digest = crate::text::sha256_hex(text.as_bytes());
    if entry.sha256.as_deref() != Some(digest.as_str()) {
        problems.push(format!(
            "{corpus} changed outside the capture tool: its SHA-256 is {digest} and the manifest \
             records {}; {capture} is the only sanctioned way to change it",
            entry.sha256.as_deref().unwrap_or("none")
        ));
    }
    let counts = families(&document);
    if counts.values().sum::<usize>() == 0 {
        problems.push(format!(
            "{corpus} holds no observations; its case lists are empty"
        ));
    }
    for (family, floor) in &entry.floors {
        let count = counts.get(family).copied().unwrap_or(0);
        if count < *floor {
            problems.push(format!(
                "{corpus} holds {count} {family}, below the floor of {floor}; recapture what was \
                 lost, or lower the floor on purpose with `{REPIN} capture {corpus} \
                 --accept-shrink`"
            ));
        }
    }
    for (family, count) in &counts {
        if entry.floors.get(family).copied().unwrap_or(0) < minimum_floor(*count) {
            problems.push(format!(
                "{corpus}: the floor of {family} is below {FLOOR_PERCENT}% of its {count} \
                 observations; {capture} raises it"
            ));
        }
    }
    if entry.count != Some(counts.values().sum()) {
        problems.push(format!(
            "{corpus}: the manifest count disagrees with the corpus; {capture}"
        ));
    }
    problems
}

fn off_commit(corpus: &str, recorded: &str, accepted: &[&str]) -> String {
    format!(
        "{corpus} was captured from {recorded}; accepted: {}",
        accepted.join(", ")
    )
}

fn report(problems: &[String]) -> String {
    let mut message = String::from("the corpus breaks its provenance:");
    for problem in problems {
        let _ = write!(message, "\n  {problem}");
    }
    message
}

pub fn assert_corpus(corpus: &str) {
    let manifest = load();
    let entry = manifest.entry(corpus).unwrap_or_else(|| {
        panic!(
            "{corpus} is not in {MANIFEST}; add it with `{REPIN} add {corpus} --driver \"<script> \
             <args>\" --test <file>::<function> --row <n>`"
        )
    });
    let text = std::fs::read_to_string(repository().join(corpus))
        .unwrap_or_else(|error| panic!("{corpus} is unreadable: {error}"));
    let problems = content_problems(entry, &text, &manifest.accepted_for(corpus));
    assert!(problems.is_empty(), "{}", report(&problems));
    record_replay(corpus);
}

fn record_replay(corpus: &str) {
    super::live::record(
        "replays.jsonl",
        &serde_json::json!({"corpus": corpus, "test": super::live::test_name()}),
    );
}

pub fn assert_replayed(text: &str) -> String {
    let manifest = load();
    let digest = crate::text::sha256_hex(text.as_bytes());
    let entry = manifest
        .entries
        .iter()
        .find(|entry| entry.sha256.as_deref() == Some(digest.as_str()))
        .or_else(|| {
            manifest.entries.iter().find(|entry| {
                std::fs::read(repository().join(&entry.corpus))
                    .is_ok_and(|bytes| bytes == text.as_bytes())
            })
        });
    let Some(entry) = entry else {
        let commit = serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|corpus| recorded_commit(&corpus).map(str::to_owned))
            .unwrap_or_else(|| "no commit".to_owned());
        panic!(
            "the replayed corpus (captured from {commit}; accepted: {}) matches no entry of \
             {MANIFEST}; list it with `{REPIN} add`",
            super::pin_commits().join(", ")
        );
    };
    let problems = content_problems(entry, text, &manifest.accepted_for(&entry.corpus));
    assert!(problems.is_empty(), "{}", report(&problems));
    record_replay(&entry.corpus);
    entry.corpus.clone()
}

pub const LICENSING_DATA: &str = "crates/vibe-core/tests/licensing/";

#[must_use]
pub fn is_corpus_location(corpus: &str) -> bool {
    let parts: Vec<&str> = corpus.split('/').collect();
    parts.len() >= 4
        && parts[0] == "crates"
        && parts[2] == "tests"
        && !corpus.starts_with(LICENSING_DATA)
        && Path::new(corpus)
            .extension()
            .is_some_and(|extension| extension == "json")
}
