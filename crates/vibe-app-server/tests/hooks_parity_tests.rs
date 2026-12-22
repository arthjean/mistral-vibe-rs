#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("hooks-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/hooks-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/hooks.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const TOOL_RESULTS: &str = "Authored result and error text in six tools";

const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &["post_tool/tool-failure"],
    pointer: "/conversations/1/2/content",
    count: 1,
    band: Band::DEFAULT,
    directives: None,
    row: "3",
    accepted: TOOL_RESULTS,
    reason: "`read_file` reports a missing file in this port's own sentence (`NOTICE`), which \
                 the model reads under the reference's `<tool_error>read_file failed: ` frame",
}];

#[test]
fn the_port_runs_every_hook_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "hooks parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("hooks-parity-port.json"),
    }
    .run(entries(PROSE));
}

#[test]
fn every_ledger_entry_names_another_scorecard_row() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(LISTED, &scenarios(&corpus), entries(PROSE));
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    CAPTURE.probe("hooks");
}
