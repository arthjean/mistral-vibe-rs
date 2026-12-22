#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("agent-loop-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/agent-loop-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/agent_loop.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const OWN_PROSE: &str = "The conversation loop's own sentences";

const PROSE: &[OwnProse] = &[
    OwnProse {
        scenarios: &[
            "persist/tool-failure",
            "persist/reload",
            "persist/invalid-arguments",
            "approval/permanent",
        ],
        pointer: "/requests/1/conversation/2/content",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "3",
        accepted: TOOL_RESULTS,
        reason: "a failed call answers the model under the reference's error tag and tool name, \
                 with the tool's own sentence: `read_file`'s missing file, `web_search`'s HTTP \
                 failure, and an argument rejection rendered by this port's schema validator \
                 where the reference prints pydantic's report",
    },
    OwnProse {
        scenarios: &["interrupt/during-tool", "interrupt/before-run"],
        pointer: "/requests/1/conversation/2/content",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "34",
        accepted: OWN_PROSE,
        reason: "a call the interrupt cut short, and one left without an answer, reads the \
                 reference's cancellation tag around this port's own sentence",
    },
];

const TOOL_RESULTS: &str = "Authored result and error text in six tools";

#[test]
fn the_port_runs_every_loop_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "agent loop parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("agent-loop-parity-port.json"),
    }
    .run(entries(PROSE));
}

#[test]
fn every_ledger_entry_names_a_scorecard_row_that_answers_for_it() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(LISTED, &scenarios(&corpus), entries(PROSE));
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    CAPTURE.probe("agent loop");
}
