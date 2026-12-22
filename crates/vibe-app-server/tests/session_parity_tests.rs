#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("session-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/session-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/sessions.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const SERVER_PROSE: &str = "Server refusals and errors are this port's own prose";

const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &[
        "history/saved",
        "log/read",
        "logging/disabled",
        "relocate/refusals",
        "rename/saved",
    ],
    pointer: "/*/response/error/message",
    count: 6,
    band: Band::DEFAULT,
    directives: None,
    row: "16",
    accepted: SERVER_PROSE,
    reason: "the refusal a method answers with, reworded in this port's words under the same error code and data",
}];

#[test]
#[cfg_attr(
    windows,
    ignore = "windows by design: on win32 the reference records a .last_session pointer (keyed by console window or parent pid) that a Linux capture never holds"
)]
fn the_port_answers_every_session_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "session parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("session-parity-port.json"),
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
    CAPTURE.probe("session");
}
