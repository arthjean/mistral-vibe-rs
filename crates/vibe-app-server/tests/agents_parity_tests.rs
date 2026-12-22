#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("agents-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/agents-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/agents.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const AGENT_PROSE: &str = "Builtin agent descriptions are this port's own prose";

const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &[
        "selection/install",
        "selection/smart-approve-available",
        "selection/smart-approve-forced",
    ],
    pointer: "/steps/*/response/result/**/description",
    count: 9,
    band: Band::DEFAULT,
    directives: None,
    row: "20",
    accepted: AGENT_PROSE,
    reason: "the description of a builtin agent, in this port's words for the same role and safety",
}];

#[test]
fn the_port_runs_every_agent_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "agents parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("agents-parity-port.json"),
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
    CAPTURE.probe("agents");
}
