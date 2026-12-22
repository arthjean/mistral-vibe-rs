use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::parity::debt::{Note, assert_notes};
use crate::parity::is_pin_commit;
use crate::parity::replay::{Tally, differences};

use super::context::extract_summary;

const CORPUS_RELATIVE: &str = "crates/vibe-core/tests/compaction/corpus.json";
const CAPTURE_SCRIPT: &str = "scripts/parity/compaction.py";
const CORPUS_SCHEMA_VERSION: u32 = 4;
const MINIMUM_SCENARIOS: usize = 16;

const DEBT_NOTES: &[Note] = &[Note {
    scenarios: &["summaryExtractions/separators-*"],
    pointers: &["/summary"],
    reason: "the reference trims the summary with Python's `str.strip`, which counts \
             U+001C..U+001F as whitespace; this port trims with `str::trim`, which keeps them",
}];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Corpus {
    schema_version: u32,
    reference: Reference,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    summary_extractions: Vec<SummaryExtraction>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reference {
    commit: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SummaryExtraction {
    case: String,
    text: String,
    summary: Option<String>,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .to_path_buf()
}

fn corpus_text() -> String {
    let path = repo_root().join(CORPUS_RELATIVE);
    fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()))
}

fn corpus(raw: &str) -> Corpus {
    let corpus: Corpus = serde_json::from_str(raw).expect("the compaction corpus parses");
    assert_eq!(
        corpus.schema_version, CORPUS_SCHEMA_VERSION,
        "the corpus layout moved; regenerate it with {CAPTURE_SCRIPT}"
    );
    assert!(
        is_pin_commit(&corpus.reference.commit),
        "the corpus was captured from an unpinned reference"
    );
    corpus
}

#[test]
fn the_committed_corpus_replays_every_family_the_reference_answered() {
    let raw = corpus_text();
    let mut tally = Tally::new(&raw, []);
    let corpus = corpus(&raw);

    let total = corpus.summary_extractions.len();
    assert!(
        total >= MINIMUM_SCENARIOS,
        "the corpus replays {total} scenarios, below the {MINIMUM_SCENARIOS} its table scripts; \
         regenerate it with {CAPTURE_SCRIPT}"
    );
    for case in &corpus.summary_extractions {
        let reference = json!({ "summary": case.summary });
        let port = json!({ "summary": extract_summary(&case.text) });
        let found = differences(&reference, &port);
        tally.record(
            &format!("summaryExtractions/{}", case.case),
            &reference,
            &port,
            found,
        );
    }
    tally.conclude("compaction parity:");
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    let Some(root) = crate::parity::replay::pinned_reference("compaction") else {
        return;
    };
    let run = crate::parity::replay::RunDirectory::new("compaction");
    let repository = repo_root();
    let script = repository.join(CAPTURE_SCRIPT);
    let recaptured = run.join("compaction-recapture.json");
    let output = Command::new("python3")
        .arg(&script)
        .args(["--reference".as_ref(), root.as_os_str()])
        .arg("--output")
        .arg(&recaptured)
        .arg("--corpus")
        .arg(run.join("compaction-corpus.json"))
        .current_dir(&repository)
        .output()
        .expect("the compaction capture script runs");
    assert!(
        output.status.success(),
        "the compaction capture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fresh = fs::read_to_string(run.join("compaction-corpus.json"))
        .expect("the recaptured corpus is readable");
    let committed =
        fs::read_to_string(repository.join(CORPUS_RELATIVE)).expect("the corpus is readable");
    let fresh: Value = serde_json::from_str(&fresh).expect("the recaptured corpus parses");
    let committed: Value = serde_json::from_str(&committed).expect("the corpus parses");
    assert_eq!(
        fresh, committed,
        "the pinned reference no longer answers what the committed corpus records; regenerate it \
         with `{CAPTURE_SCRIPT} --corpus`"
    );
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(CORPUS_RELATIVE, DEBT_NOTES);
}
