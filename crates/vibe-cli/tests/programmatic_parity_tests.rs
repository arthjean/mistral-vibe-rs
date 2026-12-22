use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, pinned_reference, scenarios,
};

const CORPUS: &str = include_str!("programmatic-parity/corpus.json");

const LISTED: &str = "crates/vibe-cli/tests/programmatic-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/programmatic.py",
    family: &[],
    arguments: &[],
};

const OWN_SENTENCES: &str = "Programmatic mode's own sentences";

const PROSE: &[OwnProse] = &[
    OwnProse {
        scenarios: &["trust/untrusted-project-config"],
        pointer: "/*/stderr/*/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "13",
        accepted: OWN_SENTENCES,
        reason: "the warning `vibe -p` reports when it ignores an untrusted folder's configuration",
    },
    OwnProse {
        scenarios: &["failure/unauthorized", "session/resume-without-id"],
        pointer: "/*/stderr/*/message",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "13",
        accepted: OWN_SENTENCES,
        reason: "the refusal `vibe -p` reports, reworded in this port's words under the same exit status",
    },
];
#[test]
fn the_port_answers_every_programmatic_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "programmatic parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &["--binary", env!("CARGO_BIN_EXE_vibe")],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("programmatic-port.json"),
    }
    .run(entries(PROSE));
}

#[test]
fn every_ledger_entry_states_a_pointer_and_a_reason() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(LISTED, &scenarios(&corpus), entries(PROSE));
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    if let Some(root) = pinned_reference("programmatic mode") {
        CAPTURE.check(&root, &[]);
    }
}
