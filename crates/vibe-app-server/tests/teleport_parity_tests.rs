#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("teleport-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/teleport-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/teleport.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const OWN_PROSE: &str = "Teleport and Vibe Code refusals are this port's own prose";

const OPEN_REFUSALS: &[&str] = &[
    "gate/account-unavailable",
    "gate/codestral-key",
    "gate/missing-key-configure",
    "gate/no-commits",
    "gate/no-github-remote",
    "gate/no-history-no-prompt",
    "gate/no-remote",
    "gate/non-mistral-model",
    "gate/not-a-repository",
    "gate/not-a-repository-teleport",
    "gate/provider-without-backend",
    "gate/unverified-key",
    "git/remote-spelling-3",
    "git/remote-spelling-4",
    "git/remote-spelling-7",
    "git/remote-spelling-8",
    "picker/list-failures",
    "picker/list-invalid-json",
    "picker/list-invalid-schema",
    "picker/not-ready",
    "telemetry/gate-refusals",
];

const START_FAILURES: &[&str] = &[
    "nuage/forbidden",
    "nuage/gateway-timeout-exhausted",
    "nuage/huge-diff",
    "nuage/invalid-json",
    "nuage/invalid-schema",
    "nuage/not-found",
    "nuage/server-error",
    "telemetry/failed-start",
];

const PROSE: &[OwnProse] = &[
    OwnProse {
        scenarios: &["run/new-branch-without-origin-head"],
        pointer: "/steps/4/sequence/2/event/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the failure a run reports when no base tells how far the branch is ahead",
    },
    OwnProse {
        scenarios: START_FAILURES,
        pointer: "/steps/4/sequence/3/event/error/message",
        count: 8,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the failure a refused, malformed, exhausted or oversized start reports",
    },
    OwnProse {
        scenarios: &["run/push-denied", "telemetry/push-denied"],
        pointer: "/steps/5/sequence/1/event/error/message",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the failure a run reports when the operator declines the push",
    },
    OwnProse {
        scenarios: &["run/push-rejected"],
        pointer: "/steps/5/sequence/2/event/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the failure a run reports when the remote rejects the push",
    },
    OwnProse {
        scenarios: OPEN_REFUSALS,
        pointer: "/steps/1/response/error/message",
        count: 21,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the sentence refusing the picker: a non-Mistral model, an ineligible or \
                 missing key, no history, no GitHub checkout, or a project listing that failed",
    },
    OwnProse {
        scenarios: &[
            "picker/create-blank",
            "picker/create-refused",
            "picker/select-other-repository",
            "picker/select-read-only",
            "picker/select-unknown",
        ],
        pointer: "/steps/2/response/error/message",
        count: 5,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the sentence refusing a project the picker cannot create or select",
    },
    OwnProse {
        scenarios: &["picker/cancel", "picker/create-blank", "picker/stale-id"],
        pointer: "/steps/3/response/error/message",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the sentence refusing a call on a picker that is gone or was never opened",
    },
    OwnProse {
        scenarios: &[
            "run/configure-picker",
            "run/project-id-spaces",
            "run/project-mismatch",
        ],
        pointer: "/steps/4/sequence/0/response/error/message",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the sentence refusing a start the picker did not prepare",
    },
    OwnProse {
        scenarios: &["run/detached-head"],
        pointer: "/steps/4/sequence/1/event/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the failure a run on a detached HEAD reports",
    },
    OwnProse {
        scenarios: &["lifecycle/respond-without-push"],
        pointer: "/steps/5/sequence/0/response/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the sentence refusing a push answer no run is waiting for",
    },
    OwnProse {
        scenarios: &["lifecycle/respond-without-push"],
        pointer: "/steps/6/response/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the same refusal, for an operation that already ended",
    },
    OwnProse {
        scenarios: &["lifecycle/cancel-while-push-pending"],
        pointer: "/steps/6/sequence/0/response/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "22",
        accepted: OWN_PROSE,
        reason: "the sentence refusing a push answer for a run that was canceled",
    },
];

#[test]
fn the_port_runs_every_teleport_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "teleport parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("teleport-parity-port.json"),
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
    CAPTURE.probe("teleport");
}
