#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use vibe_core::parity::debt::{Note, assert_notes};

#[path = "../../vibe-cli/tests/support/telemetry_session.rs"]
mod telemetry_session;
use telemetry_session::{LISTED, Surfaces};

const SURFACES: Surfaces = Surfaces {
    served: &["acp"],
    replayed: &["acp"],
    binary: ["--vibe-acp", env!("CARGO_BIN_EXE_vibe-acp")],
    floor: 10,
};
const DEBT_NOTES: &[Note] = &[Note {
    scenarios: &["acp/*"],
    pointers: &["/**"],
    reason: "v3.1.0 reports an editor session otherwise on the Unified Harness the reference \
             now runs on alone, which this port does not reproduce yet",
}];

#[test]
fn the_port_reports_every_session_as_the_corpus_records_or_as_the_ledger_names() {
    SURFACES.replay(
        &[],
        &Path::new(env!("CARGO_TARGET_TMPDIR")).join("telemetry-session-port.json"),
    );
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(LISTED, DEBT_NOTES);
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    SURFACES.check("editor telemetry sessions");
}
