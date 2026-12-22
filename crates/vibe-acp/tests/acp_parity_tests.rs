#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::debt::{Note, assert_notes};
use vibe_core::parity::replay::{
    Band, Capture, Class, Divergence, OwnProse, Tally, assert_ledger, differences, entries,
    pinned_reference, scenarios,
};

const CORPUS: &str = include_str!("acp-parity/corpus.json");

const LISTED: &str = "crates/vibe-acp/tests/acp-parity/corpus.json";

const AUTH_LABELS: &str = "The ACP authentication method labels";
const SERVER_PROSE: &str = "Server refusals and errors are this port's own prose";
const HELP_LINES: &str = "The help document's authored lines";
const OPTION_NAMES: &str = "A path scope's refusal and option names are this port's own";
const EDITOR_PROSE: &str = "The editor adapter's own prose";

const VALIDATION_BAND: Band = Band {
    low: 0.05,
    high: 2.0,
};

const fn own(
    scenarios: &'static [&'static str],
    pointer: &'static str,
    count: usize,
    band: Band,
    accepted: &'static str,
    reason: &'static str,
) -> OwnProse {
    OwnProse {
        scenarios,
        pointer,
        count,
        band,
        directives: None,
        row: "8",
        accepted,
        reason,
    }
}

const fn refusal(scenario: &'static [&'static str], pointer: &'static str) -> OwnProse {
    own(
        scenario,
        pointer,
        1,
        VALIDATION_BAND,
        SERVER_PROSE,
        "a request that fails validation is refused naming the field and the cause, without \
         the validator's whole report",
    )
}

const COMMON_PROSE: &[OwnProse] = &[
    refusal(&["ext/connectors"], "/6/response/error/message"),
    refusal(&["ext/log-level"], "/6/response/error/message"),
    refusal(&["ext/loops"], "/9/response/error/message"),
    refusal(&["ext/project-links"], "/8/response/error/message"),
    refusal(&["ext/review"], "/6/response/error/message"),
    refusal(&["ext/review"], "/7/response/error/message"),
    refusal(&["ext/review"], "/10/response/error/message"),
    refusal(&["ext/session-delete"], "/6/response/error/message"),
    refusal(&["ext/session-title"], "/4/response/error/message"),
    refusal(&["ext/session-title"], "/6/response/error/message"),
    refusal(&["ext/trust"], "/6/response/error/message"),
    refusal(&["ext/trust"], "/7/response/error/message"),
    refusal(&["ext/whoami"], "/4/response/error/message"),
    own(
        &["ext/log-level"],
        "/*/response/error/data/details",
        1,
        Band::DEFAULT,
        SERVER_PROSE,
        "the detail a refused log level carries",
    ),
    own(
        &["command/help"],
        "/*/stream/*/message/params/update/content/text",
        1,
        Band::DEFAULT,
        HELP_LINES,
        "`/help` answers with this port's own headings and shortcut lines",
    ),
    own(
        &["*"],
        "/*/stream/*/message/params/update/content/text",
        17,
        Band::DEFAULT,
        EDITOR_PROSE,
        "what a slash command answers with: a compaction, the data retention notice, the \
         lean mode, the log location and the like",
    ),
    own(
        &["*"],
        "/*/response/result/authMethods/*/description",
        84,
        Band::DEFAULT,
        AUTH_LABELS,
        "the description of each authentication method `initialize` advertises",
    ),
    own(
        &["*"],
        "/*/response/result/authMethods/*/name",
        84,
        Band::DEFAULT,
        AUTH_LABELS,
        "the name of each authentication method `initialize` advertises",
    ),
    own(
        &["*"],
        "/*/response/result/configOptions/*/name",
        73,
        Band::DEFAULT,
        EDITOR_PROSE,
        "the name of each configuration option a session publishes",
    ),
    own(
        &["command/lean"],
        "/*/stream/*/message/params/update/configOptions/*/name",
        2,
        Band::DEFAULT,
        EDITOR_PROSE,
        "the same names, as the update a mode change sends",
    ),
    own(
        &["command/lean"],
        "/*/stream/*/message/params/update/configOptions/*/options/*/description",
        1,
        Band::DEFAULT,
        EDITOR_PROSE,
        "the description of the Lean agent the mode option offers after a mode change",
    ),
    own(
        &["command/compact"],
        "/*/stream/*/message/params/update/title",
        2,
        Band::DEFAULT,
        EDITOR_PROSE,
        "the title of the tool call a compaction is shown as",
    ),
    own(
        &[
            "prompt/bash-approved",
            "prompt/bash-approved-for-session",
            "prompt/bash-dismissed",
            "prompt/bash-rejected",
        ],
        "/*/stream/*/message/params/options/*/_meta/required_permissions/*/label",
        8,
        Band::DEFAULT,
        OPTION_NAMES,
        "the label of the permission a command approval would grant",
    ),
];

const PROSE: &[OwnProse] = &[
    own(
        &["*"],
        "/*/response/error/message",
        38,
        Band::DEFAULT,
        SERVER_PROSE,
        "the message of every other refusal the agent answers with",
    ),
    own(
        &["*"],
        "/*/detached/*/params/update/availableCommands/*/description",
        1022,
        Band::DEFAULT,
        EDITOR_PROSE,
        "the description of each slash command the session advertises",
    ),
    own(
        &["*"],
        "/*/detached/*/params/update/availableCommands/*/input/hint",
        440,
        Band::DEFAULT,
        EDITOR_PROSE,
        "the hint of each slash command that takes an argument",
    ),
    own(
        &["*"],
        "/*/stream/*/message/params/update/content/*/content/text",
        4,
        Band::DEFAULT,
        EDITOR_PROSE,
        "the text of a tool call the adapter writes itself: a compaction, a review or a \
         rewind, a dismissed or rejected command",
    ),
    own(
        &["*"],
        "/*/stream/*/message/params/options/*/name",
        4,
        Band::DEFAULT,
        OPTION_NAMES,
        "the name of each option a permission request offers",
    ),
];

const ARGV_PROSE: &[OwnProse] = &[];

const ARGV_NOTES: &[Note] = &[Note {
    scenarios: &["argv/*"],
    pointers: &["/stdout", "/stderr"],
    reason: "v3.0.0 dropped the backend flags from `vibe-acp`, which refuses \
             `--legacy-harness` and `--experimental-harness` as unknown arguments \
             (vibe/acp/entrypoint.py); this port still declares both, so a bare flag starts \
             a session here, and the vectors that pair or misuse them are refused with this \
             port's own error rather than the unknown-argument one",
}];

const CAPTURE: Capture = Capture {
    script: "scripts/parity/acp.py",
    family: &[],
    arguments: JOBS,
};

const JOBS: &[&str] = &["--jobs", "6"];
const LEDGER: &[Divergence] = &[
    Divergence {
        scenarios: &["initialize/terminal-auth"],
        pointer: "/0/response/result/authMethods/1",
        within: &[],
        count: 6,
        row: "8",
        class: Class::Accepted("The ACP terminal sign-in relaunches this executable"),
        reason: "the reference runs under a Python interpreter, so its terminal sign-in \
                 relaunches `python3` with the script as the first argument; a native \
                 executable announces itself with `--setup`, which is the reference's own \
                 branch for one",
    },
    Divergence {
        scenarios: &["ext/config-schema"],
        pointer: "/1/response/result",
        within: &[],
        count: 301,
        row: "30",
        class: Class::Gap,
        reason: "`_config/schema` relays the app server's `config/schema`, whose content is \
                 the configuration model",
    },
];

#[test]
fn the_port_answers_every_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    replay(CORPUS, &CAPTURE);
}

fn replay(corpus: &str, capture: &Capture) {
    let corpus_text = corpus;
    let mut tally = Tally::new(
        corpus,
        entries(COMMON_PROSE)
            .chain(entries(PROSE))
            .chain(entries(LEDGER)),
    );
    let corpus: Value = serde_json::from_str(corpus).expect("the corpus parses");
    let recorded = scenarios(&corpus);

    let replayed = capture.port(
        &["--agent", env!("CARGO_BIN_EXE_vibe-acp")],
        &Path::new(env!("CARGO_TARGET_TMPDIR")).join("acp-parity-port.json"),
    );
    let argv = corpus["argv"]
        .as_array()
        .expect("the corpus records the command line");
    let replayed_argv = replayed["argv"]
        .as_array()
        .expect("the port capture records the command line");
    assert_eq!(
        argv.len(),
        replayed_argv.len(),
        "the capture script declares other argument vectors than the corpus records"
    );
    let mut vectors = Tally::new(corpus_text, entries(ARGV_PROSE));
    for (index, (reference, port)) in argv.iter().zip(replayed_argv).enumerate() {
        let found = differences(reference, port);
        vectors.record(&format!("argv/{index}"), reference, port, found);
    }
    vectors.conclude("acp argv parity:");

    tally.compare(capture, &recorded, &scenarios(&replayed), differences);
    tally.conclude("acp parity:");
}

#[test]
fn every_ledger_entry_names_a_scorecard_row_and_a_recorded_scenario() {
    let corpus: Value = serde_json::from_str(CORPUS).expect("the corpus parses");
    assert_ledger(
        LISTED,
        &scenarios(&corpus),
        entries(COMMON_PROSE)
            .chain(entries(PROSE))
            .chain(entries(LEDGER))
            .chain(entries(ARGV_PROSE)),
    );
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    if let Some(root) = pinned_reference("ACP") {
        CAPTURE.check(&root, &[]);
    }
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(LISTED, ARGV_NOTES);
}
