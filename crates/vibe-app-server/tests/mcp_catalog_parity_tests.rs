#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("mcp-catalog/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/mcp-catalog/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/mcp_catalog.py",
    family: &[],
    arguments: &["--fixture", env!("CARGO_BIN_EXE_vibe-oauth-script-fixture")],
};

const SERVER_PROSE: &str = "Server refusals and errors are this port's own prose";
const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &[
        "session/auth-required-then-login",
        "session/sessionless-mutations-conflict",
        "session/toggle",
        "sessionless/add",
        "sessionless/add-refusals",
        "sessionless/login-refusals",
        "sessionless/toggle",
    ],
    pointer: "/*/response/error/message",
    count: 21,
    band: Band::DEFAULT,
    directives: None,
    row: "11",
    accepted: SERVER_PROSE,
    reason: "the refusal of a catalog change: a server to sign in first, a conflicting sessionless mutation, a malformed entry",
}];

#[test]
fn the_port_serves_every_catalog_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "MCP catalog parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("mcp-catalog-port.json"),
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
    CAPTURE.probe("MCP catalog");
}
