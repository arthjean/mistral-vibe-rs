#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use vibe_core::parity::replay::{Class, PatternDivergence};

#[path = "support/telemetry_session.rs"]
mod telemetry_session;
use telemetry_session::Surfaces;

const SURFACES: Surfaces = Surfaces {
    served: &["programmatic", "tui"],
    replayed: if cfg!(windows) {
        &["programmatic"]
    } else {
        &["programmatic", "tui"]
    },
    binary: ["--vibe", env!("CARGO_BIN_EXE_vibe")],
    floor: 30,
};
const LEDGER: &[PatternDivergence] = &[PatternDivergence {
    scenario: "tui/*",
    pointer: "/*/events/*/properties/is_cold_start",
    count: 5,
    row: "27",
    class: Class::Accepted("`is_cold_start` is null"),
    reason: "the reference reports whether Python rebuilt its bytecode cache, false from a \
                     source checkout and null for its own frozen binaries; this port is a compiled \
                     binary and reports null",
}];

#[test]
fn the_port_reports_every_session_as_the_corpus_records_or_as_the_ledger_names() {
    SURFACES.replay(
        LEDGER,
        &Path::new(env!("CARGO_TARGET_TMPDIR")).join("telemetry-session-port.json"),
    );
}

#[test]
fn every_ledger_entry_states_a_pointer_and_a_reason() {
    SURFACES.assert_ledger(LEDGER);
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    SURFACES.check("telemetry sessions");
}
