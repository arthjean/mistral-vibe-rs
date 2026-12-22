#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, PatternDivergence, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("workspace-trust/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/workspace-trust/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/workspace_trust.py",
    family: &[],
    arguments: &[],
};

const LEDGER: &[PatternDivergence] = &[];

const SERVER_PROSE: &str = "Server refusals and errors are this port's own prose";

const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &[
        "decision/refusals",
        "decision/trust-repository",
        "session/decision",
    ],
    pointer: "/*/response/error/message",
    count: 3,
    band: Band::DEFAULT,
    directives: None,
    row: "12",
    accepted: SERVER_PROSE,
    reason: "the refusal of a trust decision the folder or the session cannot take",
}];

#[test]
#[cfg_attr(
    windows,
    ignore = "windows by design: the corpus records POSIX file modes and a directory name with a double quote, which NTFS forbids"
)]
fn the_port_answers_every_trust_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "workspace trust parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("workspace-trust-port.json"),
    }
    .run(entries(PROSE).chain(entries(LEDGER)));
}

#[test]
fn every_ledger_entry_is_declared_soundly() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(
        LISTED,
        &scenarios(&corpus),
        entries(PROSE).chain(entries(LEDGER)),
    );
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    CAPTURE.probe("workspace trust");
}
