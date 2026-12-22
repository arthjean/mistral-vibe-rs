#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Tally, assert_ledger, differences, entries, scenarios,
};

const CORPUS: &str = include_str!("system-prompt-parity/corpus.json");

const CAPTURE: Capture = Capture {
    script: "scripts/parity/system_prompt.py",
    family: &[],
    arguments: &[],
};

const PROMPT_TEXT: &str = "System prompt text";

const AUDITED: &str = "c96a6dbb34d3";

const PROSE: &[OwnProse] = &[OwnProse {
    scenarios: &["*"],
    pointer: "/requests/*/prompt",
    count: 45,
    band: Band::DEFAULT,
    directives: Some(AUDITED),
    row: "19",
    accepted: PROMPT_TEXT,
    reason: "the prompt a session sends, which this port writes in its own words over the same directives",
}];

const LISTED: &str = "crates/vibe-cli/tests/system-prompt-parity/corpus.json";
fn replay_live() -> BTreeMap<String, Value> {
    let captured = CAPTURE.port(
        &["--live-binary", env!("CARGO_BIN_EXE_vibe")],
        &Path::new(env!("CARGO_TARGET_TMPDIR")).join("system-prompt-live-port.json"),
    );
    scenarios(&captured)
        .into_iter()
        .map(|(name, entry)| (name, entry["observed"].clone()))
        .collect()
}

#[test]
#[cfg_attr(
    windows,
    ignore = "windows by design: the corpus was captured on Linux, and the reference prompt names the Windows platform and spells paths with backslashes"
)]
fn the_port_composes_every_system_prompt_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    let mut tally = Tally::new(CORPUS, entries(PROSE));
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    let recorded = scenarios(&corpus);
    let live = replay_live();
    for (name, reference) in &recorded {
        let port = live
            .get(name)
            .cloned()
            .expect("the live capture holds every scenario");
        let found = differences(&reference["observed"], &port);
        tally.record(name, &reference["observed"], &port, found);
    }
    tally.conclude("system prompt parity:");
}

#[test]
fn every_ledger_entry_states_a_pointer_and_a_reason() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(LISTED, &scenarios(&corpus), entries(PROSE));
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    CAPTURE.probe("system prompt");
}
