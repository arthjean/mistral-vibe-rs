#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("project-links-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/project-links-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/project_links.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const OWN_PROSE: &str = "Teleport and Vibe Code refusals are this port's own prose";

const REFUSED: &[&str] = &[
    "picker/plain-directory",
    "picker/no-github-remote",
    "picker/no-commits",
    "picker/missing-root",
    "picker/without-key",
    "picker/without-key-plain",
    "picker/list-401",
    "picker/list-403",
    "picker/list-404",
    "picker/list-500",
    "picker/list-body-names-key",
    "picker/list-invalid-json",
    "picker/list-invalid-schema",
    "picker/list-dropped",
    "picker/load-more-fails-late",
    "create/blank-name",
    "create/blank-branch",
    "create/listing-fails-first",
    "create/refused-401",
    "create/refused-409",
    "create/refused-500",
    "create/invalid-answer",
    "create/plain-directory",
    "link/unknown",
    "link/read-only",
    "link/other-repository",
    "link/listing-fails",
    "link/plain-directory",
    "save/plain-with-expected",
    "save/repo-mismatch",
    "save/repo-without-expected",
    "save/missing-root",
    "save/file-root",
];
const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: REFUSED,
    pointer: "/**/response/error/message",
    count: 41,
    band: Band::DEFAULT,
    directives: None,
    row: "25",
    accepted: OWN_PROSE,
    reason: "the sentence a refusal or a failure carries; the code, and the absence of data, \
             are the reference's",
}];

#[test]
#[cfg_attr(
    windows,
    ignore = "windows by design: the corpus records the store's POSIX mode and a 0o444 store's write error, and the reference resolves a rootless /l onto the current drive"
)]
fn the_port_answers_every_project_links_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "project links parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("project-links-parity-port.json"),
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
    CAPTURE.probe("project links");
}
