#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("review-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/review-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/review.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const SERVER_PROSE: &str = "Server refusals and errors are this port's own prose";

const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &["read/before-any-session"],
    pointer: "/*/response/error/message",
    count: 2,
    band: Band::DEFAULT,
    directives: None,
    row: "15",
    accepted: SERVER_PROSE,
    reason: "the refusal a method answers with, reworded in this port's words under the same error code and data",
}];

#[test]
fn the_port_reviews_every_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "review parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("review-parity-port.json"),
    }
    .run(entries(PROSE));
}

#[test]
fn every_ledger_entry_is_declared_soundly() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(LISTED, &scenarios(&corpus), entries(PROSE));
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    CAPTURE.probe("review");
}
