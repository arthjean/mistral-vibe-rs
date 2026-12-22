use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;
use vibe_core::parity::replay::{
    Capture, Entry, PatternDivergence, Tally, assert_ledger, differences, pinned_reference,
    scenario_matches, scenarios,
};

const CORPUS: &str = include_str!("../telemetry-session/corpus.json");

pub const LISTED: &str = "crates/vibe-cli/tests/telemetry-session/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/telemetry_session.py",
    family: &[],
    arguments: &[],
};

pub struct Surfaces {
    pub served: &'static [&'static str],
    pub replayed: &'static [&'static str],
    pub binary: [&'static str; 2],
    pub floor: usize,
}

impl Surfaces {
    pub fn replay(&self, ledger: &[PatternDivergence], output: &Path) {
        let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
        let served = on_surfaces(&corpus, self.served);
        assert!(
            served.len() >= self.floor,
            "the corpus holds {} scenarios on {:?}, below the floor of {}",
            served.len(),
            self.served,
            self.floor
        );
        let recorded = on_surfaces(&corpus, self.replayed);
        let mut arguments = self.binary.to_vec();
        arguments.extend(self.surface_arguments());
        let replayed = CAPTURE.port(&arguments, output);
        let mut tally = Tally::new(
            CORPUS,
            ledger
                .iter()
                .filter(|entry| {
                    recorded
                        .keys()
                        .any(|name| scenario_matches(entry.scenario, name))
                })
                .map(|entry| entry as &dyn Entry),
        );
        tally.compare(
            &CAPTURE,
            &recorded,
            &on_surfaces(&replayed, self.served),
            differences,
        );
        tally.conclude(&format!(
            "telemetry session parity ({}):",
            self.served.join(", ")
        ));
    }

    #[allow(
        dead_code,
        reason = "the editor surface keeps no ledger entry, so only `vibe`'s replay calls this"
    )]
    pub fn assert_ledger(&self, ledger: &[PatternDivergence]) {
        let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
        let served = on_surfaces(&corpus, self.served);
        assert_ledger(
            LISTED,
            &served,
            ledger.iter().map(|entry| entry as &dyn Entry),
        );
        for entry in ledger {
            assert!(
                served
                    .keys()
                    .any(|name| scenario_matches(entry.scenario, name)),
                "the ledger entry for {} names {}, which the corpus does not record on {:?}",
                entry.pointer,
                entry.scenario,
                self.served
            );
        }
    }

    #[track_caller]
    pub fn check(&self, probe: &str) {
        if let Some(root) = pinned_reference(probe) {
            CAPTURE.check(&root, &self.surface_arguments());
        }
    }

    fn surface_arguments(&self) -> Vec<&'static str> {
        self.replayed
            .iter()
            .flat_map(|surface| ["--surface", surface])
            .collect()
    }
}

fn on_surfaces<'c>(corpus: &'c Value, surfaces: &[&str]) -> BTreeMap<String, &'c Value> {
    scenarios(corpus)
        .into_iter()
        .filter(|(_, scenario)| {
            surfaces.contains(&scenario["surface"].as_str().unwrap_or_default())
        })
        .collect()
}
