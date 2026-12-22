#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::debt::Debt;
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, differences, entries, scenarios,
};

const CORPUS: &str = include_str!("unified-harness-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/unified-harness-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/unified_harness.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const OWN_PROSE: &str = "The Unified Harness's own prose";

const SELECTIONS: &[&str] = &["selection/default", "selection/experimental-flag"];

const SYSTEM_BAND: Band = Band {
    low: 0.5,
    high: 4.5,
};

const SKILL_PROMPT_BAND: Band = Band {
    low: 0.2,
    high: 2.0,
};

const PROSE: &[OwnProse] = &[
    OwnProse {
        scenarios: SELECTIONS,
        pointer: "/steps/2/response/result/runtime/skills/**",
        count: 7,
        band: SKILL_PROMPT_BAND,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the built-in skills' prompts, as `runtime/read` publishes them",
    },
    OwnProse {
        scenarios: &["mcp/runtime"],
        pointer: "/steps/1/response/result/runtime/skills/**",
        count: 7,
        band: SKILL_PROMPT_BAND,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the built-in skills' prompts, as a session with servers configured publishes them",
    },
    OwnProse {
        scenarios: &["mcp/runtime"],
        pointer: "/steps/1/response/result/runtime/issues/0/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "a plugin server the discovery cannot launch is reported in this port's own words",
    },
    OwnProse {
        scenarios: &["tools/skill"],
        pointer: "/requests/2/conversation/4/content",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the skill tool's answer wraps the skill's content in the harness's own sentence",
    },
    OwnProse {
        scenarios: &["tools/skill"],
        pointer: "/steps/0/turn/9/params/patch/7/value",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the same answer, as the settled effect's output",
    },
    OwnProse {
        scenarios: &["prepare/skills"],
        pointer: "/requests/*/conversation/*/content",
        count: 5,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "a skill a message invokes reaches the model inside the harness's own sentence, \
                 in that turn's request and every later one",
    },
    OwnProse {
        scenarios: &["prepare/skills"],
        pointer: "/steps/*/turn/*/params/entry/state/outputText",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the same sentence, as the invocation effect's output when it settles",
    },
    OwnProse {
        scenarios: &["prepare/skills"],
        pointer: "/steps/*/response/result/state/history/*/state/outputText",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the same sentence, as the session's history reads it back",
    },
    OwnProse {
        scenarios: &["loops/slash-loop"],
        pointer: "/requests/*/conversation/*/content",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "`/loop` hands the model the harness's own instructions",
    },
    OwnProse {
        scenarios: &["session/compact", "titles/after-compaction"],
        pointer: "/requests/*/conversation/*/content",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "a compaction asks for its summary and reopens the conversation in the \
                 harness's own words",
    },
    OwnProse {
        scenarios: &["smart/deny-continue", "smart/repeat"],
        pointer: "/requests/*/conversation/2/content",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "smart approve's refusal and the hint to retry reach the model in the harness's own \
                 sentences",
    },
    OwnProse {
        scenarios: &["smart/deny-continue", "smart/repeat"],
        pointer: "/steps/1/turn/7/params/patch/*/value/message",
        count: 4,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the same refusal, as the denied effect's message",
    },
    OwnProse {
        scenarios: &["smart/deny-continue", "smart/repeat"],
        pointer: "/steps/1/turn/7/params/patch/7/value/error/message",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the same refusal, as the denied effect's error",
    },
    OwnProse {
        scenarios: &["tools/skill"],
        pointer: "/requests/*/conversation/2/content",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the skill tool refuses a name the runtime does not list in the harness's own \
                 sentence",
    },
    OwnProse {
        scenarios: &["errors/unauthorized"],
        pointer: "/steps/0/turn/4/params/patch/2/value",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "a provider that rejects the API key is reported in the harness's own sentence",
    },
    OwnProse {
        scenarios: &["code/inventory"],
        pointer: "/requests/*/conversation/2/content",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the tool search asks for a connector name in the harness's own sentence, in that \
                 turn's request and every later one",
    },
    OwnProse {
        scenarios: &["code/details"],
        pointer: "/requests/*/conversation/6/content",
        count: 6,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the tool search's details mode asks for function names in the harness's own \
                 sentence",
    },
    OwnProse {
        scenarios: &["code/details"],
        pointer: "/requests/*/conversation/10/content",
        count: 4,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the tool search's best_match mode asks for a query in the harness's own sentence",
    },
    OwnProse {
        scenarios: &["code/details"],
        pointer: "/requests/*/conversation/12/content",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the tool search reports a query nothing matched in the harness's own sentence",
    },
    OwnProse {
        scenarios: &["code/details"],
        pointer: "/requests/*/conversation/14/content",
        count: 2,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the tool search reports a query nothing matched in the named connectors in the \
                 harness's own sentence",
    },
    OwnProse {
        scenarios: &["code/basic"],
        pointer: "/requests/4/conversation/8/content",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "a `run_typescript` program without `main` is refused in the sandbox's own sentence",
    },
    OwnProse {
        scenarios: &["tools/failures"],
        pointer: "/requests/4/conversation/8/content",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "arguments that fail a tool's input schema are refused in the harness's own sentence",
    },
    OwnProse {
        scenarios: &["loops/methods"],
        pointer: "/steps/3/response/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "`loops/create` refuses an interval under the minimum in the harness's own sentence",
    },
    OwnProse {
        scenarios: &["loops/cron-tool"],
        pointer: "/requests/*/conversation/5/content",
        count: 3,
        band: Band::DEFAULT,
        directives: None,
        row: "36",
        accepted: OWN_PROSE,
        reason: "the cron tool refuses a short interval and a malformed expression in the harness's \
                 own sentences",
    },
];

const SYSTEM_AUDITED: &str = "c96a6dbb34d3";

const FIELDS: &[OwnProse] = &[OwnProse {
    scenarios: &["*"],
    pointer: "/**/system/0",
    count: 213,
    band: SYSTEM_BAND,
    directives: Some(SYSTEM_AUDITED),
    row: "36",
    accepted: OWN_PROSE,
    reason: "the system prompt is this port's own wording of the same directives",
}];

#[test]
#[cfg_attr(
    windows,
    ignore = "windows by design: the mcp/* fixture servers are #! scripts CreateProcess cannot launch"
)]
fn the_port_runs_every_unified_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "unified harness parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("unified-harness-parity-port.json"),
    }
    .run(entries(PROSE).chain(entries(FIELDS)));
}

#[test]
#[cfg_attr(
    not(windows),
    ignore = "the replay above runs every scenario on this host"
)]
fn windows_runs_every_unified_scenario_but_the_mcp_family() {
    const LEFT_OUT: &str = "mcp/";
    const HOST_BOUND: &[(&str, &str, &str)] = &[(
        "prepare/skills",
        "/steps/5/persisted/unified/0/projection/snapshot/session/preview",
        "the persisted preview is the first 160 raw characters of a message that names the \
         skill's directory (reference `vibe/app_server/_projector.py`), so a longer temporary \
         root moves the cut before the root is replaced",
    )];
    let mut host_bound_seen = vec![0_usize; HOST_BOUND.len()];
    let ledger = entries(PROSE).chain(entries(FIELDS)).collect::<Vec<_>>();
    let mut debt = Debt::load(LISTED, "unified harness parity:");
    let mut unexplained = Vec::new();
    let mut compared = 0_usize;
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    let replayed = CAPTURE.port(
        &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
            "--exclude",
            LEFT_OUT,
        ],
        &Path::new(env!("CARGO_TARGET_TMPDIR")).join("unified-harness-parity-windows.json"),
    );
    let replayed = scenarios(&replayed);
    for (name, reference) in scenarios(&corpus) {
        if name.starts_with(LEFT_OUT) {
            continue;
        }
        let port = replayed
            .get(&name)
            .expect("the port capture holds every scenario the corpus records");
        assert_eq!(
            reference["scenario"], port["scenario"],
            "the capture script changed {name} since the corpus was recorded"
        );
        compared += 1;
        for pointer in differences(&reference["observed"], &port["observed"]) {
            if let Some(index) = HOST_BOUND
                .iter()
                .position(|(scenario, bound, _)| *scenario == name && *bound == pointer)
            {
                host_bound_seen[index] += 1;
                continue;
            }
            let left = reference["observed"].pointer(&pointer);
            let right = port["observed"].pointer(&pointer);
            let verdict = ledger
                .iter()
                .find(|entry| entry.covers(&name, &pointer))
                .map(|entry| entry.admit(left, right));
            match verdict {
                Some(Ok(())) => {}
                _ if debt.absorb(&name, &pointer) => {}
                Some(Err(why)) => unexplained.push(format!("{name} {pointer} ({why})")),
                None => unexplained.push(format!("{name} {pointer}")),
            }
        }
    }
    println!(
        "unified harness parity on windows: {compared} scenarios compared outside {LEFT_OUT}*, \
         {} differences in the measured debt, {} no entry admits",
        debt.covered(),
        unexplained.len()
    );
    assert!(
        unexplained.is_empty(),
        "the port departs from the corpus where neither a ledger entry nor the measured debt \
         admits it:\n{}",
        unexplained.join("\n")
    );
    let stale = HOST_BOUND
        .iter()
        .zip(&host_bound_seen)
        .filter(|(_, seen)| **seen != 1)
        .map(|((scenario, pointer, why), seen)| {
            format!("{scenario} {pointer}: seen {seen} times ({why})")
        })
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these host-bound observations no longer differ exactly once:\n{}",
        stale.join("\n")
    );
    debt.retain_compared(|scenario| !scenario.starts_with(LEFT_OUT));
    debt.assert_settled();
}

#[test]
fn every_ledger_entry_stands_on_the_accepted_divergence_and_a_recorded_scenario() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(
        LISTED,
        &scenarios(&corpus),
        entries(PROSE).chain(entries(FIELDS)),
    );
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    CAPTURE.probe("unified harness");
}
