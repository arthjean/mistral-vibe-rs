#![cfg(feature = "test-fixtures")]

use std::path::Path;

use serde_json::Value;
use vibe_core::parity::debt::{Note, assert_notes};
use vibe_core::parity::replay::{
    Band, Capture, OwnProse, Replay, assert_ledger, entries, scenarios,
};

const CORPUS: &str = include_str!("protocol-parity/corpus.json");

const LISTED: &str = "crates/vibe-app-server/tests/protocol-parity/corpus.json";

const CAPTURE: Capture = Capture {
    script: "scripts/parity/app_server_protocol.py",
    family: &[],
    arguments: &["--jobs", "4"],
};

const DEBT_NOTES: &[Note] = &[
    Note {
        scenarios: &["*"],
        pointers: &[
            "/**/activeModel/autoCompactThreshold",
            "/**/activeModel/source",
            "/**/activeModel/maxContextLength",
            "/**/models/<list>/autoCompactThreshold",
            "/**/models/<list>/source",
            "/**/models/<list>/maxContextLength",
            "/**/config/cursorBlink",
            "/**/config/enableFileAutocomplete",
            "/**/config/enableMouseCapture",
            "/**/config/experimentalEnableLocalProjects",
            "/**/stats/modelCalls",
            "/**/mcp/privateConnectorsHidden",
            "/**/result/privateConnectorsHidden",
            "/**/result/activeCredentialSource",
            "/**/result/mistralActiveCredentialSource",
            "/**/result/mistralProvider",
            "/**/result/pinnedConsoleUrl",
            "/**/auth/apiKeyEnvVar",
            "/**/account/apiKey",
            "/**/result/reason",
            "/**/result/waits",
            "/**/<list>/outcome",
            "/**/entry/outcome",
            "/**/result/processId",
            "/**/params/warning",
            "/**/session/loops",
            "/**/catalog/catalogRevision",
            "/**/session/bumpedAt",
            "/**/session/agent",
            "/**/result/lastEventId",
            "/**/discoveryErrors/*",
        ],
        reason: "v3.0.0 added this field to the configuration and runtime views the app server \
                 publishes (`vibe/app_server/config.py`), which this port does not publish yet",
    },
    Note {
        scenarios: &["*"],
        pointers: &[
            "/**/runtime/experimentalHarness",
            "/**/tools/<list>/isCustom",
            "/**/result/harnessSelectionSource",
            "/**/result/startupIssue",
            "/**/result/continueSessionId",
        ],
        reason: "v3.0.0 removed this field with the legacy backend's harness selection or the \
                 tool rows' custom flag; this port still publishes it because it keeps \
                 `--legacy-harness` (an open divergence of row 8)",
    },
    Note {
        scenarios: &["probe/artifacts/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/projects/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/setup/oidc-*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/imports/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/skills/local/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/session/subagents/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/session/turn/queue/edit/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/session/context/read/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/session/lease/subscribe/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/config/effective/read/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/connector_catalog/connect/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["probe/platformCredentials/headers/*"],
        pointers: &["/*/response/**"],
        reason: "a method v3.0.0 added (UNDECLARED_METHODS of the app-server surface replay), \
                 which this port answers as an unknown method",
    },
    Note {
        scenarios: &["*"],
        pointers: &["/**/mcp/connectorError"],
        reason: "v3.0.0 reports no connector error for a provider that cannot list connectors, \
                 where this port publishes the transport failure it met",
    },
    Note {
        scenarios: &["flows/callback-approval"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/callback-refused-delivery"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/callback-reject"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/context-inject"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/session-mutations"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/session-start"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/session-start-refusals"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/shell-command"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/skills-registry"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/turn-lifecycle"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/turn-queue-idle"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/turn-queue-interrupt"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/turn-queue-refusals"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["flows/turn-tools"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 reshaped the notifications that open, carry and close a turn: \
                 `runtime/updated` and a session patch on `/agent` lead it, \
                 `session/statsUpdated` precedes the end and the history entries land in another \
                 order; this port publishes the v2.26.0 Unified sequence",
    },
    Note {
        scenarios: &["probe/connector_catalog/refresh/rooted"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 answers this method with another set of notifications (a `warning` at \
                 session start, no session patch after a compaction)",
    },
    Note {
        scenarios: &["probe/plugin/reload/rooted"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 answers this method with another set of notifications (a `warning` at \
                 session start, no session patch after a compaction)",
    },
    Note {
        scenarios: &["probe/session/compact/rooted"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 answers this method with another set of notifications (a `warning` at \
                 session start, no session patch after a compaction)",
    },
    Note {
        scenarios: &["probe/session/history/clear/rooted"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 answers this method with another set of notifications (a `warning` at \
                 session start, no session patch after a compaction)",
    },
    Note {
        scenarios: &["probe/session/resume/rooted"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 answers this method with another set of notifications (a `warning` at \
                 session start, no session patch after a compaction)",
    },
    Note {
        scenarios: &["probe/session/start/bare"],
        pointers: &["/*/notifications/**"],
        reason: "v3.0.0 answers this method with another set of notifications (a `warning` at \
                 session start, no session patch after a compaction)",
    },
    Note {
        scenarios: &["flows/worktree-reap"],
        pointers: &["/*/response/**"],
        reason: "the reap methods were removed at v3.0.0 and this port still serves them \
                 (PORT_ONLY_METHODS of the app-server surface replay)",
    },
    Note {
        scenarios: &["flows/worktree-reap-dirty"],
        pointers: &["/*/response/**"],
        reason: "the reap methods were removed at v3.0.0 and this port still serves them \
                 (PORT_ONLY_METHODS of the app-server surface replay)",
    },
    Note {
        scenarios: &["flows/worktree-reap-idle"],
        pointers: &["/*/response/**"],
        reason: "the reap methods were removed at v3.0.0 and this port still serves them \
                 (PORT_ONLY_METHODS of the app-server surface replay)",
    },
    Note {
        scenarios: &["flows/config-writes"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["flows/connector-catalog"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["flows/session-mutations"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["flows/session-start"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["flows/skills-registry"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["flows/turn-lifecycle"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["flows/turn-queue-busy"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["flows/workspace-prompt"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/account/read/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/agents/list/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/connector_catalog/refresh/bare"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/connector_catalog/refresh/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/mcp/add/bare"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/mcp/add/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/mcp_catalog/add/bare"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/mcp_catalog/add/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/providerAuth/read/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/review/state/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/runtime/read/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/compact/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/continue/bare"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/continue/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/history/clear/bare"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/ready/read/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/ready/wait/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/resume/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/start/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/turn/queue/read/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/session/turn/queue/resume/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/skills/installed/rooted"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
    Note {
        scenarios: &["probe/skills/list/bare"],
        pointers: &["/*/response/**"],
        reason: "v3.0.0 changed how this method answers or refuses (error code, refusal data, \
                 result shape) and this port answers as v2.26.0 did",
    },
];

const SERVER_PROSE: &str = "Server refusals and errors are this port's own prose";
const CORE_PROSE: &str = "Worktree, plugin and tool refusals are this port's own prose";

const PROSE: &[OwnProse] = &[
    OwnProse {
        scenarios: &["probe/vibeCode/projects/open/rooted"],
        pointer: "/*/response/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "17",
        accepted: SERVER_PROSE,
        reason: "the refusal of a project open the session's state does not allow",
    },
    OwnProse {
        scenarios: &["flows/skills-registry"],
        pointer: "/6/response/error/message",
        count: 1,
        band: Band::DEFAULT,
        directives: None,
        row: "28",
        accepted: CORE_PROSE,
        reason: "the refusal of a project-scoped pin when no project skills manifest is available",
    },
    OwnProse {
        scenarios: &[
            "flows/shell-command",
            "flows/turn-queue-refusals",
            "probe/session/settings/update/rooted",
            "probe/session/shellCommand/rooted",
        ],
        pointer: "/*/response/error/data/issues/*/message",
        count: 9,
        band: Band::DEFAULT,
        directives: None,
        row: "17",
        accepted: SERVER_PROSE,
        reason: "the message of a validation issue, under the reference's issue path and kind",
    },
    OwnProse {
        scenarios: &[
            "flows/connector-catalog",
            "flows/session-stop-unattached",
            "flows/shell-command",
            "flows/turn-queue-interrupt",
            "flows/turn-queue-refusals",
            "probe/account/read/bare",
            "probe/agents/install/bare",
            "probe/agents/uninstall/bare",
            "probe/callback/result/bare",
            "probe/config/fields/read/bare",
            "probe/config/model/write/bare",
            "probe/config/proxy/read/bare",
            "probe/config/proxy/write/bare",
            "probe/config/reload/bare",
            "probe/config/write/bare",
            "probe/diagnostics/logs/read/bare",
            "probe/feedback/record/bare",
            "probe/feedback/shouldShow/bare",
            "probe/identity/read/bare",
            "probe/loops/clear/bare",
            "probe/loops/create/bare",
            "probe/loops/delete/bare",
            "probe/loops/list/bare",
            "probe/narration/summarize/bare",
            "probe/plugin/info/bare",
            "probe/plugin/reload/bare",
            "probe/providerAuth/read/bare",
            "probe/review/approve/bare",
            "probe/review/baseline/bare",
            "probe/review/hunks/bare",
            "probe/review/revert/bare",
            "probe/review/state/bare",
            "probe/review/turnDiff/bare",
            "probe/runtime/read/bare",
            "probe/session/agent/update/bare",
            "probe/session/backgroundProcess/output/bare",
            "probe/session/backgroundProcess/stop/bare",
            "probe/session/compact/bare",
            "probe/session/context/inject/bare",
            "probe/session/log/read/bare",
            "probe/session/ready/read/bare",
            "probe/session/ready/wait/bare",
            "probe/session/rewind/bare",
            "probe/session/rewind/read/bare",
            "probe/session/settings/update/bare",
            "probe/session/shellCommand/bare",
            "probe/session/stop/bare",
            "probe/session/title/update/bare",
            "probe/session/turn/enqueue/bare",
            "probe/session/turn/queue/read/bare",
            "probe/session/turn/queue/remove/bare",
            "probe/session/turn/queue/replace/bare",
            "probe/session/turn/queue/resume/bare",
            "probe/session/turn/queue/steer/bare",
            "probe/session/turns/list/bare",
            "probe/shell/interrupt/bare",
            "probe/shell/run/bare",
            "probe/skills/catalog/bare",
            "probe/skills/convertLocal/bare",
            "probe/skills/detail/bare",
            "probe/skills/import/bare",
            "probe/skills/installed/bare",
            "probe/skills/remove/bare",
            "probe/skills/setAlias/bare",
            "probe/skills/setEnabled/bare",
            "probe/skills/setLatest/bare",
            "probe/skills/setVersion/bare",
            "probe/skills/updates/bare",
            "probe/skills/versions/bare",
            "probe/telemetry/record/bare",
            "probe/turn/interrupt/bare",
            "probe/turn/start/bare",
            "probe/turn/steer/bare",
            "probe/vibeCode/projects/cancel/bare",
            "probe/vibeCode/projects/create/bare",
            "probe/vibeCode/projects/loadMore/bare",
            "probe/vibeCode/projects/open/bare",
            "probe/vibeCode/projects/recover/bare",
            "probe/vibeCode/projects/select/bare",
            "probe/vibeCode/projects/unlink/bare",
            "probe/vibeCode/teleport/cancel/bare",
            "probe/vibeCode/teleport/push/respond/bare",
            "probe/vibeCode/teleport/start/bare",
            "probe/workspace/prompt/prepare/bare",
        ],
        pointer: "/*/response/error/message",
        count: 165,
        band: Band::DEFAULT,
        directives: None,
        row: "17",
        accepted: SERVER_PROSE,
        reason: "the refusal a method answers with, reworded in this port's words under the same error code and data",
    },
];

#[test]
fn the_port_answers_every_protocol_scenario_as_the_corpus_records_or_as_the_ledger_names() {
    Replay {
        heading: "protocol parity:",
        corpus: CORPUS,
        capture: &CAPTURE,
        port: &[
            "--server",
            env!("CARGO_BIN_EXE_vibe-app-server-stdio-fixture"),
        ],
        output: &Path::new(env!("CARGO_TARGET_TMPDIR")).join("protocol-parity-port.json"),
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
    CAPTURE.probe("protocol");
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(LISTED, DEBT_NOTES);
}
