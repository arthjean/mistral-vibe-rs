#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("plugins-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/plugins-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/plugins.py",
    family: &["--family", "server"],
    arguments: &[
        "--mcp-fixture",
        env!("CARGO_BIN_EXE_vibe-mcp-stdio-fixture"),
    ],
};

const REFUSALS: &str = "Server refusals and errors are this port's own prose";

const PROSE: &[OwnProse] = &[
    OwnProse {
        scenarios: &["unified/mcp-servers"],
        pointer: "/*/answer/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "35",
        accepted: REFUSALS,
        reason: "`mcp_catalog/remove` refuses a server a plugin owns in this port's own sentence, \
                 under the reference's `invalid_params` code",
    },
    OwnProse {
        scenarios: &["unified/no-session"],
        pointer: "/*/answer/message",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "35",
        accepted: REFUSALS,
        reason: "`plugin/info` and `plugin/reload` ask for a session in this port's own sentence, \
                 under the reference's `conflict` code",
    },
];

#[test]
#[cfg_attr(
    windows,
    ignore = "windows by design: unified/mcp-servers ships a #!/bin/sh script as an MCP server, which CreateProcess cannot launch (os error 193)"
)]
fn the_port_serves_every_plugin_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "plugins parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("plugins-parity-port.json"),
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
    CAPTURE.probe("plugins");
}
