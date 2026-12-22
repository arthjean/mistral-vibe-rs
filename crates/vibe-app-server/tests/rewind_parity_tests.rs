#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{Capture, OwnProse, Replay, assert_ledger, entries, scenarios};

const CORPUS: &str = include_str!("rewind-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/rewind-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/rewind.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const PROSE: &[OwnProse] = &[];

#[test]
fn the_port_rewinds_every_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "rewind parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("rewind-parity-port.json"),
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
    CAPTURE.probe("rewind");
}
