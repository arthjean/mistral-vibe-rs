#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, Class, Divergence, OwnProse, Replay, Tally, assert_ledger, differences, entries,
    scenarios,
};

const CORPUS: &str = include_str!("connectors-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/connectors-parity/corpus.json";
const UNIFIED_LISTED: &str = "crates/vibe-app-server/tests/connectors-parity/unified-corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/connectors.py",
    family: &[],
    arguments: JOBS,
};

const JOBS: &[&str] = &["--jobs", "4"];

const SERVER_PROSE: &str = "Server refusals and errors are this port's own prose";

const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &["lifecycle/toggle-refusals"],
    pointer: "/steps/*/response/error/message",
    count: 4,
    band: Band::DEFAULT,
    directives: None,
    row: "21",
    accepted: SERVER_PROSE,
    reason: "the refusal of a connector toggle the catalog does not allow, reworded in this port's words under the same error code",
}];

#[test]
fn the_port_runs_every_connector_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "connectors parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("connectors-parity-port.json"),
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
    CAPTURE.probe("connectors");
}

const UNIFIED_CORPUS: &str = include_str!("connectors-parity/unified-corpus.json");

const UNIFIED_CAPTURE: Capture = Capture {
    script: "scripts/parity/connectors.py",
    family: &["--family", "programs"],
    arguments: JOBS,
};

const REJECTED_MIDTURN: &str = "A connector the gateway rejects mid-turn keeps its turn";

const UNIFIED_LEDGER: &[Divergence] = &[
    Divergence {
        scenarios: &["unified/gateway-401"],
        pointer: "/requests/1/conversation/2/content",
        within: &[],
        count: 1,
        row: "36",
        class: Class::Accepted(REJECTED_MIDTURN),
        reason: "the reference suspends the rejected connector by reconfiguring its core while \
                 the turn runs, which its core refuses, so the program reads                  `effect_recovery_failed`; this port reads the gateway's own failure",
    },
    Divergence {
        scenarios: &["unified/gateway-401"],
        pointer: "/steps/1/turn/2/patch",
        within: &[],
        count: 1,
        row: "36",
        class: Class::Accepted(REJECTED_MIDTURN),
        reason: "the same failure, as the settled effect and its approval record",
    },
];

#[test]
fn the_port_runs_every_unified_connector_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    let mut tally = Tally::new(UNIFIED_CORPUS, entries(UNIFIED_LEDGER));
    let corpus: Value = serde_json::from_str(UNIFIED_CORPUS).expect("the corpus parses");
    let recorded = scenarios(&corpus);
    let replayed = UNIFIED_CAPTURE.port(
        &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        &Path::new(env!("CARGO_TARGET_TMPDIR")).join("connectors-unified-parity-port.json"),
    );
    tally.compare(
        &UNIFIED_CAPTURE,
        &recorded,
        &scenarios(&replayed),
        differences,
    );
    tally.conclude("unified connectors parity:");
}

#[test]
fn every_unified_ledger_entry_stands_on_an_accepted_divergence() {
    let corpus: Value = serde_json::from_str(UNIFIED_CORPUS).expect("the corpus parses");
    assert_ledger(UNIFIED_LISTED, &scenarios(&corpus), entries(UNIFIED_LEDGER));
}

#[test]
fn the_committed_unified_corpus_still_matches_the_pinned_reference() {
    UNIFIED_CAPTURE.probe("unified connectors");
}
