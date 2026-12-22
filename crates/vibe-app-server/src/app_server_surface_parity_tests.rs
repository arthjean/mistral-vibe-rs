use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

use serde::Deserialize;
use serde_json::{Value, json};

use vibe_core::llm::retry::RetryCategory;
use vibe_core::process::ClientToolRequest;
use vibe_protocol::{Envelope, SERVER_METHODS, TransportKind, decode_frame};

use crate::server::{
    AppServer, DeferredWork, DispatchBatch, EMITTED_NOTIFICATIONS, ServerConnection,
    stdio_routed_methods,
};

use vibe_core::parity::{is_pin_commit, pinned_interpreter};

const CAPTURE_SCRIPT: &str = "scripts/parity/app_server_surface.py";
const CORPUS_RELATIVE: &str = "tests/app-server-surface/corpus.json";
const CORPUS_SCHEMA_VERSION: u32 = 2;
const PROBE_SESSION: &str = "session-parity-probe";

const UNROUTED_METHODS: &[(&str, &str)] = &[];

const UNDECLARED_METHODS: &[(&str, &str)] = &[
    (
        "artifacts/list",
        "added at v3.0.0 by the session artifacts (`vibe/app_server/_session_artifacts.py`)",
    ),
    (
        "artifacts/markViewed",
        "added at v3.0.0 by the session artifacts (`vibe/app_server/_session_artifacts.py`)",
    ),
    (
        "artifacts/subscribe",
        "added at v3.0.0 by the session artifacts (`vibe/app_server/_session_artifacts.py`)",
    ),
    (
        "artifacts/sync",
        "added at v3.0.0 by the session artifacts (`vibe/app_server/_session_artifacts.py`)",
    ),
    (
        "config/effective/read",
        "added at v3.0.0 by the effective configuration read (`vibe/app_server/_unified_harness_backend_adapter.py`)",
    ),
    (
        "connector_catalog/connect",
        "added at v3.0.0 by the connector catalog (`vibe/app_server/connector_catalog.py`)",
    ),
    (
        "imports/discover",
        "added at v3.0.0 by the harness imports (`vibe/app_server/_imports.py`)",
    ),
    (
        "imports/read",
        "added at v3.0.0 by the harness imports (`vibe/app_server/_imports.py`)",
    ),
    (
        "imports/start",
        "added at v3.0.0 by the harness imports (`vibe/app_server/_imports.py`)",
    ),
    (
        "platformCredentials/headers",
        "added at v3.0.0 by the platform credential headers (`vibe/app_server/_platform_credential_headers.py`)",
    ),
    (
        "projects/create",
        "added at v3.0.0 by the local projects (`vibe/app_server/_local_projects_controller.py`)",
    ),
    (
        "projects/list",
        "added at v3.0.0 by the local projects (`vibe/app_server/_local_projects_controller.py`)",
    ),
    (
        "projects/remove",
        "added at v3.0.0 by the local projects (`vibe/app_server/_local_projects_controller.py`)",
    ),
    (
        "projects/rename",
        "added at v3.0.0 by the local projects (`vibe/app_server/_local_projects_controller.py`)",
    ),
    (
        "session/context/read",
        "added at v3.0.0 by the context breakdown (`vibe/app_server/_unified_harness_backend_adapter.py`)",
    ),
    (
        "session/lease/subscribe",
        "added at v3.0.0 by the session leases (`vibe/app_server/_session_lease_subscription.py`)",
    ),
    (
        "session/subagents/interrupt",
        "added at v3.0.0 by the subagent controls (`vibe/app_server/_unified_harness_backend_adapter.py`)",
    ),
    (
        "session/subagents/read",
        "added at v3.0.0 by the subagent controls (`vibe/app_server/_unified_harness_backend_adapter.py`)",
    ),
    (
        "session/subagents/wait",
        "added at v3.0.0 by the subagent controls (`vibe/app_server/_unified_harness_backend_adapter.py`)",
    ),
    (
        "session/turn/queue/edit/abandon",
        "added at v3.0.0 by the queued-turn editor (`vibe/app_server/server.py`)",
    ),
    (
        "session/turn/queue/edit/cancel",
        "added at v3.0.0 by the queued-turn editor (`vibe/app_server/server.py`)",
    ),
    (
        "session/turn/queue/edit/save",
        "added at v3.0.0 by the queued-turn editor (`vibe/app_server/server.py`)",
    ),
    (
        "session/turn/queue/edit/start",
        "added at v3.0.0 by the queued-turn editor (`vibe/app_server/server.py`)",
    ),
    (
        "setup/oidc-cancel",
        "added at v3.0.0 by the OIDC setup (`vibe/app_server/_setup_oidc.py`)",
    ),
    (
        "setup/oidc-clear",
        "added at v3.0.0 by the OIDC setup (`vibe/app_server/_setup_oidc.py`)",
    ),
    (
        "setup/oidc-poll",
        "added at v3.0.0 by the OIDC setup (`vibe/app_server/_setup_oidc.py`)",
    ),
    (
        "setup/oidc-probe",
        "added at v3.0.0 by the OIDC setup (`vibe/app_server/_setup_oidc.py`)",
    ),
    (
        "setup/oidc-start",
        "added at v3.0.0 by the OIDC setup (`vibe/app_server/_setup_oidc.py`)",
    ),
    (
        "skills/local/delete",
        "added at v3.0.0 by the local skills (`vibe/app_server/_local_skills_controller.py`)",
    ),
    (
        "skills/local/list",
        "added at v3.0.0 by the local skills (`vibe/app_server/_local_skills_controller.py`)",
    ),
    (
        "skills/local/read",
        "added at v3.0.0 by the local skills (`vibe/app_server/_local_skills_controller.py`)",
    ),
    (
        "skills/local/setEnabled",
        "added at v3.0.0 by the local skills (`vibe/app_server/_local_skills_controller.py`)",
    ),
    (
        "skills/local/write",
        "added at v3.0.0 by the local skills (`vibe/app_server/_local_skills_controller.py`)",
    ),
];

const PORT_ONLY_METHODS: &[(&str, &str)] = &[
    (
        "diagnostics/list",
        "removed at v3.0.0 with the legacy backend's diagnostics",
    ),
    (
        "stats/read",
        "removed at v3.0.0; the session stats travel on `session/statsUpdated`",
    ),
    (
        "tools/list",
        "removed at v3.0.0; the tool rows travel on `runtime/updated`",
    ),
    (
        "workspace/git/worktrees/reap",
        "removed at v3.0.0 with the managed worktree reaper",
    ),
    (
        "workspace/git/worktrees/reap/cancel",
        "removed at v3.0.0 with the managed worktree reaper",
    ),
];

const UNEMITTED_NOTIFICATIONS: &[(&str, &str)] = &[
    (
        "agentSocket/aborted",
        "added at v3.0.0 for `vibe -p --agent-socket` connections \
         (`vibe/app_server/_agent_socket.py`)",
    ),
    (
        "artifacts/created",
        "added at v3.0.0 with the session artifacts",
    ),
    (
        "artifacts/updated",
        "added at v3.0.0 with the session artifacts",
    ),
    (
        "imports/updated",
        "added at v3.0.0 with the harness imports",
    ),
    (
        "session/lease/ended",
        "added at v3.0.0 with the session leases",
    ),
];

const LOCAL_NOTIFICATIONS: &[(&str, &str)] = &[];

const UNMODELED_ENUMS: &[(&str, &str)] = &[
    (
        "ContextCategoryId",
        "added at v3.0.0 by `session/context/read`",
    ),
    ("ImportHarness", "added at v3.0.0 by the harness imports"),
    ("ImportJobStatus", "added at v3.0.0 by the harness imports"),
    (
        "ProviderAuthKind",
        "added at v3.0.0 to the provider credentials",
    ),
    (
        "ProviderCredentialSourceKind",
        "added at v3.0.0 to the provider credentials",
    ),
    (
        "ProviderCredentialSourceState",
        "added at v3.0.0 to the provider credentials",
    ),
    (
        "SubagentInterruptOutcome",
        "added at v3.0.0 by `session/subagents/interrupt`",
    ),
    (
        "SubagentRunStatus",
        "added at v3.0.0 by the subagent controls",
    ),
];

const DIVERGENT_ENUM_VALUES: &[(&str, &str, &str)] = &[
    (
        "MCPSourceStatus",
        "needs_connect",
        "added at v3.0.0 for a connector the catalog lists but the user has not connected, \
         which `connector_catalog/connect` (undeclared here) resolves",
    ),
    (
        "PublicTurnStopReason",
        "length",
        "added at v3.0.0 for a turn whose last answer the output-token cap cut off",
    ),
];

const REMOVED_NOTICE_KINDS: &[(&str, &str)] = &[
    ("context_cleared", "removed from `NoticeDetail` at v3.0.0"),
    (
        "plan_review_started",
        "removed from `NoticeDetail` at v3.0.0",
    ),
    ("plan_review_ended", "removed from `NoticeDetail` at v3.0.0"),
];

const UNSPOKEN_ERROR_CODES: &[(&str, &str)] = &[];

const DIVERGENT_HANDSHAKE: &[(&str, &str)] = &[];

const DIVERGENT_RESPONSES: &[(&str, &str)] = &[
    (
        "config/read",
        "`harnessSelectionSource` and `startupIssue` left `ConfigReadResponse` at v3.0.0 with \
         the harness selection",
    ),
    (
        "runtime/read",
        "`RuntimeSnapshot.experimentalHarness` left with the harness selection and \
         `ToolSummary.isCustom` left the tool rows at v3.0.0",
    ),
    (
        "session/list",
        "`SessionListResponse.continueSessionId` left the session list at v3.0.0",
    ),
];

fn probe_requests() -> Vec<(&'static str, Value)> {
    let session = json!({"sessionId": PROBE_SESSION});
    vec![
        ("account/read", session.clone()),
        ("agents/list", session.clone()),
        ("config/read", session.clone()),
        ("config/schema", session.clone()),
        ("connectors/auth/read", session.clone()),
        ("connectors/read", session.clone()),
        ("diagnostics/list", session.clone()),
        ("mcp/read", session.clone()),
        ("projectLinks/list", json!({})),
        (
            "projectLinks/resolveRoot",
            json!({"rootPath": "/workspace"}),
        ),
        (
            "projectLinks/inspectRoot",
            json!({"rootPath": "/workspace"}),
        ),
        ("review/state", session.clone()),
        (
            "review/baseline",
            json!({"sessionId": PROBE_SESSION, "path": "probe-untracked.txt"}),
        ),
        (
            "review/hunks",
            json!({"sessionId": PROBE_SESSION, "path": "probe-untracked.txt"}),
        ),
        (
            "review/turnDiff",
            json!({
                "sessionId": PROBE_SESSION,
                "path": "probe-untracked.txt",
                "owner": {"kind": "agent", "turnId": 0}
            }),
        ),
        ("runtime/read", session.clone()),
        ("session/list", json!({"cwd": "/probe-empty-workspace"})),
        ("session/read", session.clone()),
        ("session/ready/read", session.clone()),
        ("skills/list", session.clone()),
        ("stats/read", session.clone()),
        (
            "telemetry/record",
            json!({"sessionId": PROBE_SESSION, "name": "probe", "properties": {}}),
        ),
        ("tools/list", session.clone()),
        ("workspace/trust/status", json!({"cwd": "/workspace"})),
        (
            "workspace/trust/untrustedConfig",
            json!({"cwd": "/workspace"}),
        ),
        ("workspace/git/worktrees/list", json!({"cwd": "/workspace"})),
        (
            "workspace/git/worktrees/remove",
            json!({"cwd": "/workspace"}),
        ),
    ]
}

const UNREACHABLE_PROBES: &[(&str, &str)] = &[(
    "connectors/auth/read",
    "no connector is configured in a bare probe session, so there is no name to authorize",
)];

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Corpus {
    schema_version: u32,
    reference: Reference,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    methods: Vec<MethodEntry>,
    client_tool_methods: Vec<MethodEntry>,
    server_requests: Vec<MethodEntry>,
    notifications: Vec<NotificationEntry>,
    error_codes: Vec<String>,
    enums: Vec<EnumEntry>,
    absent_enums: Vec<String>,
    unions: Vec<UnionEntry>,
    models: Vec<ModelEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reference {
    commit: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MethodEntry {
    name: String,
    params: Option<String>,
    response: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationEntry {
    name: String,
    params: String,
    sequenced: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnumEntry {
    name: String,
    values: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnionEntry {
    name: String,
    discriminator: Option<String>,
    variants: Vec<UnionVariant>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct UnionVariant {
    model: String,
    value: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelEntry {
    name: String,
    fields: Vec<FieldEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct FieldEntry {
    #[expect(
        dead_code,
        reason = "the wire compares aliases; the snake name documents them"
    )]
    name: String,
    alias: String,
    required: bool,
    kind: String,
    optional: bool,
    models: Vec<String>,
    #[expect(dead_code, reason = "the enum family compares vocabularies by name")]
    enums: Vec<String>,
    literals: Vec<Value>,
}

fn corpus_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(CORPUS_RELATIVE)
}

fn corpus() -> Corpus {
    let path = corpus_path();
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|error| unreachable!("{CORPUS_RELATIVE} reads: {error}"));
    let corpus: Corpus = serde_json::from_str(&raw)
        .unwrap_or_else(|error| unreachable!("{CORPUS_RELATIVE} parses: {error}"));
    assert_eq!(
        corpus.schema_version, CORPUS_SCHEMA_VERSION,
        "the corpus was captured by another version of {CAPTURE_SCRIPT}"
    );
    assert!(
        is_pin_commit(&corpus.reference.commit),
        "the corpus was captured from an unpinned reference"
    );
    corpus
}

fn ledger(entries: &[(&str, &str)]) -> BTreeMap<String, String> {
    entries
        .iter()
        .map(|(name, story)| ((*name).to_owned(), (*story).to_owned()))
        .collect()
}

#[test]
fn the_inventory_is_exactly_the_reference_inventory() {
    vibe_core::parity::manifest::assert_corpus(
        "crates/vibe-app-server/tests/app-server-surface/corpus.json",
    );
    let corpus = corpus();
    let declared = SERVER_METHODS.iter().copied().collect::<BTreeSet<_>>();
    let reference = corpus
        .methods
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<BTreeSet<_>>();
    let backlog = ledger(UNDECLARED_METHODS);
    let undeclared = reference.difference(&declared).copied().collect::<Vec<_>>();
    assert_eq!(
        undeclared
            .iter()
            .filter(|method| !backlog.contains_key(**method))
            .collect::<Vec<_>>(),
        Vec::<&&str>::new(),
        "the reference declares these methods and SERVER_METHODS does not"
    );
    let port_only = ledger(PORT_ONLY_METHODS);
    assert_eq!(
        declared
            .difference(&reference)
            .filter(|method| !port_only.contains_key(**method))
            .collect::<Vec<_>>(),
        Vec::<&&str>::new(),
        "SERVER_METHODS invents these methods"
    );
    let revived = port_only
        .keys()
        .filter(|method| reference.contains(method.as_str()) || !declared.contains(method.as_str()))
        .collect::<Vec<_>>();
    assert!(
        revived.is_empty(),
        "these port-only entries are stale: the reference declares them again, or this build \
         dropped them: {revived:?}"
    );
    let stale = backlog
        .keys()
        .filter(|method| !undeclared.contains(&method.as_str()))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these methods are declared now and their inventory entry is stale: {stale:?}"
    );
    eprintln!(
        "app-server surface: methods {}/{} declared, {} undeclared awaiting a story",
        reference.len() - undeclared.len(),
        reference.len(),
        undeclared.len()
    );
    vibe_core::parity::figures::assert_figures(
        "app-server method inventory parity:",
        "crates/vibe-app-server/tests/app-server-surface/corpus.json",
        vibe_core::parity::figures::Figures {
            conformant: reference.len() - undeclared.len(),
            accepted: 0,
            total: reference.len(),
            accepted_differences: 0,
            gap_differences: undeclared.len(),
            prose_differences: 0,
        },
        serde_json::json!({}),
    );
}

#[test]
fn every_stdio_routed_method_is_in_the_reference_inventory() {
    let corpus = corpus();
    let reference = corpus
        .methods
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<BTreeSet<_>>();
    let port_only = ledger(PORT_ONLY_METHODS);
    let invented = stdio_routed_methods()
        .into_iter()
        .filter(|method| !reference.contains(method) && !port_only.contains_key(*method))
        .collect::<Vec<_>>();
    assert_eq!(
        invented,
        Vec::<&str>::new(),
        "a stdio client reaches these methods, which the corpus does not declare"
    );
}

#[test]
fn the_unrouted_reference_methods_are_exactly_the_recorded_backlog() {
    let corpus = corpus();
    let routed = stdio_routed_methods();
    let backlog = ledger(UNROUTED_METHODS);
    let undeclared = ledger(UNDECLARED_METHODS);
    let unrouted = corpus
        .methods
        .iter()
        .map(|entry| entry.name.clone())
        .filter(|method| !routed.contains(method.as_str()))
        .collect::<BTreeSet<_>>();
    let missing = unrouted
        .iter()
        .filter(|method| !backlog.contains_key(*method) && !undeclared.contains_key(*method))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "these reference methods are unrouted and unrecorded: {missing:?}"
    );
    let stale = backlog
        .keys()
        .filter(|method| !unrouted.contains(*method))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these methods are routed now and their backlog entry is stale: {stale:?}"
    );
    eprintln!(
        "app-server surface: methods {}/{} routed, {} awaiting a story",
        corpus.methods.len() - unrouted.len(),
        corpus.methods.len(),
        unrouted.len()
    );
}

#[test]
fn the_handshake_answer_validates_against_the_census() {
    let corpus = corpus();
    let census = Census::new(&corpus);
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    let response = handshake_response(&mut connection);

    let mut issues = Vec::new();
    census.validate("", "InitializeResponse", &response, &mut issues);
    let backlog = ledger(DIVERGENT_HANDSHAKE);
    let pointer_of = |issue: &String| issue.split(':').next().unwrap_or_default().to_owned();
    let unrecorded = issues
        .iter()
        .filter(|issue| !backlog.contains_key(&pointer_of(issue)))
        .collect::<Vec<_>>();
    assert!(
        unrecorded.is_empty(),
        "the handshake answer diverges from the census: {unrecorded:?}"
    );
    let stale = backlog
        .keys()
        .filter(|pointer| !issues.iter().any(|issue| pointer_of(issue) == **pointer))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these handshake entries no longer name a divergence and are stale: {stale:?}"
    );

    for (model, sent) in [
        (
            "ClientInfo",
            json!({"name": "editor", "version": "1", "title": "Editor", "entrypoint": "ide", "terminalEmulator": "unknown"}),
        ),
        (
            "ClientCapabilities",
            json!({"callbackKinds": ["approval"], "clientTools": ["filesystem/read"], "disabledNotifications": ["warning"]}),
        ),
    ] {
        let mut issues = Vec::new();
        census.validate("", model, &sent, &mut issues);
        assert!(
            issues.is_empty(),
            "a conforming client's {model} diverges from the census: {issues:?}"
        );
    }
}

#[test]
fn the_emitted_notifications_are_reference_names_or_recorded_extensions() {
    let corpus = corpus();
    let reference = corpus
        .notifications
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<BTreeSet<_>>();
    let local = ledger(LOCAL_NOTIFICATIONS);
    let unrecorded = EMITTED_NOTIFICATIONS
        .iter()
        .filter(|name| !reference.contains(*name) && !local.contains_key(**name))
        .collect::<Vec<_>>();
    assert!(
        unrecorded.is_empty(),
        "these notification names are neither reference names nor recorded extensions: {unrecorded:?}"
    );
    let stale = local
        .keys()
        .filter(|name| !EMITTED_NOTIFICATIONS.contains(&name.as_str()))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these local notification entries are stale: {stale:?}"
    );
}

#[test]
fn the_unemitted_reference_notifications_are_exactly_the_recorded_backlog() {
    let corpus = corpus();
    let backlog = ledger(UNEMITTED_NOTIFICATIONS);
    let unemitted = corpus
        .notifications
        .iter()
        .map(|entry| entry.name.clone())
        .filter(|name| !EMITTED_NOTIFICATIONS.contains(&name.as_str()))
        .collect::<BTreeSet<_>>();
    let missing = unemitted
        .iter()
        .filter(|name| !backlog.contains_key(*name))
        .collect::<Vec<_>>();
    assert!(
        missing.is_empty(),
        "these reference notifications are not emitted and not recorded: {missing:?}"
    );
    let stale = backlog
        .keys()
        .filter(|name| !unemitted.contains(*name))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these notifications are emitted now and their backlog entry is stale: {stale:?}"
    );
    eprintln!(
        "app-server surface: notifications {}/{} emitted, {} awaiting a story",
        corpus.notifications.len() - unemitted.len(),
        corpus.notifications.len(),
        unemitted.len()
    );

    let sequenced = corpus
        .notifications
        .iter()
        .filter(|entry| entry.sequenced)
        .count();
    assert_eq!(
        sequenced, 13,
        "the reference sequences thirteen notifications"
    );
}

#[test]
fn every_error_code_the_reference_declares_is_spoken_here() {
    let corpus = corpus();
    let declared = corpus.error_codes.iter().cloned().collect::<BTreeSet<_>>();
    let spoken = [
        vibe_protocol::ProtocolErrorCode::InvalidRequest,
        vibe_protocol::ProtocolErrorCode::InvalidParams,
        vibe_protocol::ProtocolErrorCode::NotInitialized,
        vibe_protocol::ProtocolErrorCode::NotFound,
        vibe_protocol::ProtocolErrorCode::Conflict,
        vibe_protocol::ProtocolErrorCode::StaleTurn,
        vibe_protocol::ProtocolErrorCode::NotSteerable,
        vibe_protocol::ProtocolErrorCode::CompactionFailed,
        vibe_protocol::ProtocolErrorCode::Unauthorized,
        vibe_protocol::ProtocolErrorCode::Forbidden,
        vibe_protocol::ProtocolErrorCode::MethodNotFound,
        vibe_protocol::ProtocolErrorCode::NotImplemented,
        vibe_protocol::ProtocolErrorCode::InternalError,
        vibe_protocol::ProtocolErrorCode::CallbackClosed,
        vibe_protocol::ProtocolErrorCode::StaleCursor,
    ]
    .into_iter()
    .map(|code| {
        serde_json::to_value(code)
            .ok()
            .and_then(|value| value.as_str().map(ToOwned::to_owned))
            .unwrap_or_default()
    })
    .collect::<BTreeSet<_>>();
    let backlog = ledger(UNSPOKEN_ERROR_CODES);
    let expected = declared
        .iter()
        .filter(|code| !backlog.contains_key(*code))
        .cloned()
        .collect::<BTreeSet<_>>();
    assert_eq!(expected, spoken, "the error vocabulary diverged");
    let stale = backlog
        .keys()
        .filter(|code| !declared.contains(*code) || spoken.contains(*code))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these error codes are spoken now or no longer declared, and their entry is stale: {stale:?}"
    );
    eprintln!(
        "app-server surface: error codes {}/{}, {} awaiting a story",
        spoken.len(),
        declared.len(),
        backlog.len()
    );
}

#[test]
fn the_enum_vocabularies_this_port_declares_match_the_reference() {
    let corpus = corpus();
    let reference = corpus
        .enums
        .iter()
        .map(|entry| (entry.name.as_str(), &entry.values))
        .collect::<BTreeMap<_, _>>();
    let backlog = ledger(UNMODELED_ENUMS);

    let declared: [(&str, Vec<String>); 24] = [
        (
            "RuntimeMutationStatus",
            wire_values(&crate::vocabulary::RuntimeMutationStatus::ALL),
        ),
        (
            "SessionKind",
            wire_values(&crate::vocabulary::SessionKind::ALL),
        ),
        (
            "TerminalEmulator",
            wire_values(&vibe_protocol::TerminalEmulator::ALL),
        ),
        (
            "AccountActionKind",
            wire_values(&crate::vocabulary::AccountActionKind::ALL),
        ),
        (
            "AccountPlanKind",
            wire_values(&crate::vocabulary::AccountPlanKind::ALL),
        ),
        (
            "AccountStatus",
            wire_values(&crate::vocabulary::AccountStatus::ALL),
        ),
        (
            "AgentSafety",
            wire_values(&crate::vocabulary::AgentSafety::ALL),
        ),
        (
            "AgentType",
            wire_values(&[
                vibe_core::extensions::AgentKind::Agent,
                vibe_core::extensions::AgentKind::Subagent,
            ]),
        ),
        (
            "ApprovalDecisionType",
            wire_values(&vibe_core::events::ApprovalDecisionType::ALL),
        ),
        (
            "ConfigFieldKind",
            vibe_core::config::registry::FieldKind::ALL
                .into_iter()
                .map(|kind| kind.as_str().to_owned())
                .collect(),
        ),
        (
            "MCPSourceKind",
            wire_values(&crate::vocabulary::McpSourceKind::ALL),
        ),
        (
            "MCPSourceStatus",
            wire_values(&crate::vocabulary::McpSourceStatus::ALL),
        ),
        (
            "HookScope",
            wire_values(&[
                vibe_core::events::HookScope::PostAgent,
                vibe_core::events::HookScope::PreTool,
                vibe_core::events::HookScope::PostTool,
            ]),
        ),
        (
            "HookSeverity",
            wire_values(&[
                vibe_core::events::HookSeverity::Ok,
                vibe_core::events::HookSeverity::Warning,
                vibe_core::events::HookSeverity::Error,
            ]),
        ),
        (
            "TodoEffectPriority",
            wire_values(&[
                vibe_core::events::TodoEffectPriority::Low,
                vibe_core::events::TodoEffectPriority::Medium,
                vibe_core::events::TodoEffectPriority::High,
            ]),
        ),
        (
            "TodoEffectStatus",
            wire_values(&[
                vibe_core::events::TodoEffectStatus::Pending,
                vibe_core::events::TodoEffectStatus::InProgress,
                vibe_core::events::TodoEffectStatus::Completed,
                vibe_core::events::TodoEffectStatus::Cancelled,
            ]),
        ),
        (
            "ToolEffectKind",
            wire_values(&vibe_core::events::ToolEffectKind::ALL),
        ),
        (
            "PermissionScope",
            wire_values(&vibe_core::policy::PermissionScope::ALL),
        ),
        (
            "PathGrantScope",
            wire_values(&vibe_core::policy::PathGrantScope::ALL),
        ),
        (
            "PublicEntryGenerationStatus",
            wire_values(&[
                vibe_core::events::PublicEntryGenerationStatus::InProgress,
                vibe_core::events::PublicEntryGenerationStatus::Completed,
            ]),
        ),
        (
            "PublicTurnStatus",
            wire_values(&[
                vibe_core::events::PublicTurnStatus::InProgress,
                vibe_core::events::PublicTurnStatus::Completed,
                vibe_core::events::PublicTurnStatus::Failed,
                vibe_core::events::PublicTurnStatus::Interrupted,
            ]),
        ),
        (
            "PublicTurnStopReason",
            wire_values(&[vibe_core::events::PublicTurnStopReason::Limit]),
        ),
        (
            "TurnErrorCode",
            wire_values(&[
                vibe_core::events::TurnErrorCode::RateLimit,
                vibe_core::events::TurnErrorCode::ContextTooLong,
                vibe_core::events::TurnErrorCode::ResponseTooLong,
                vibe_core::events::TurnErrorCode::Refusal,
                vibe_core::events::TurnErrorCode::InvalidImageAttachment,
                vibe_core::events::TurnErrorCode::ImagesNotSupported,
                vibe_core::events::TurnErrorCode::CompactionFailed,
                vibe_core::events::TurnErrorCode::IncompleteStream,
                vibe_core::events::TurnErrorCode::BackendError,
                vibe_core::events::TurnErrorCode::InvalidModel,
                vibe_core::events::TurnErrorCode::InvalidApiKey,
                vibe_core::events::TurnErrorCode::InternalError,
            ]),
        ),
        (
            "PublicRetryCategory",
            [
                RetryCategory::RateLimited,
                RetryCategory::ServerError,
                RetryCategory::TimedOut,
                RetryCategory::Connection,
                RetryCategory::Unknown,
            ]
            .into_iter()
            .map(|category| category.as_str().to_owned())
            .collect(),
        ),
    ];
    for (name, values) in &declared {
        let reference_values = reference
            .get(name)
            .unwrap_or_else(|| unreachable!("{name} is not in the corpus"));
        let missing = DIVERGENT_ENUM_VALUES
            .iter()
            .filter(|(vocabulary, _, _)| vocabulary == name)
            .map(|(_, value, _)| *value)
            .collect::<Vec<_>>();
        for value in &missing {
            assert!(
                reference_values.iter().any(|known| known == value)
                    && !values.iter().any(|known| known == value),
                "{name}/{value} no longer names a divergence and its entry is stale"
            );
        }
        let expected = reference_values
            .iter()
            .filter(|value| !missing.contains(&value.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(values, &expected, "the {name} vocabulary diverged");
        assert!(
            !backlog.contains_key(*name),
            "{name} is modeled now and its backlog entry is stale"
        );
    }

    let unmeasured = reference
        .keys()
        .filter(|name| {
            **name != "ProtocolErrorCode"
                && !backlog.contains_key(**name)
                && !declared.iter().any(|(known, _)| known == *name)
        })
        .collect::<Vec<_>>();
    assert!(
        unmeasured.is_empty(),
        "these reference vocabularies are neither compared nor recorded: {unmeasured:?}"
    );
    assert_eq!(
        corpus.absent_enums,
        [] as [String; 0],
        "the pinned reference declares a vocabulary this corpus recorded as absent"
    );
    for (vocabulary, value, _) in DIVERGENT_ENUM_VALUES {
        assert!(
            declared.iter().any(|(known, _)| known == vocabulary),
            "{vocabulary}/{value} names a vocabulary this replay does not compare"
        );
    }
    eprintln!(
        "app-server surface: enums {}/{} compared, {} awaiting a story, {} values missing",
        declared.len(),
        reference.len(),
        backlog.len(),
        DIVERGENT_ENUM_VALUES.len()
    );
}

struct Census<'a> {
    models: BTreeMap<&'a str, &'a ModelEntry>,
    unions: &'a [UnionEntry],
}

impl<'a> Census<'a> {
    fn new(corpus: &'a Corpus) -> Self {
        Self {
            models: corpus
                .models
                .iter()
                .map(|model| (model.name.as_str(), model))
                .collect(),
            unions: &corpus.unions,
        }
    }

    fn validate(&self, pointer: &str, model: &str, value: &Value, issues: &mut Vec<String>) {
        let Some(entry) = self.models.get(model) else {
            issues.push(format!("{pointer}: no corpus entry for model {model}"));
            return;
        };
        let Some(object) = value.as_object() else {
            issues.push(format!("{pointer}: expected an object for {model}"));
            return;
        };
        let fields = entry
            .fields
            .iter()
            .map(|field| (field.alias.as_str(), field))
            .collect::<BTreeMap<_, _>>();
        for field in &entry.fields {
            if field.required && !object.contains_key(&field.alias) {
                issues.push(format!(
                    "{pointer}/{}: {model} requires this field and it is absent",
                    field.alias
                ));
            }
        }
        for (key, child) in object {
            let child_pointer = format!("{pointer}/{key}");
            let Some(field) = fields.get(key.as_str()) else {
                issues.push(format!(
                    "{child_pointer}: {model} does not declare this field"
                ));
                continue;
            };
            self.validate_field(&child_pointer, field, child, issues);
        }
    }

    fn validate_field(
        &self,
        pointer: &str,
        field: &FieldEntry,
        value: &Value,
        issues: &mut Vec<String>,
    ) {
        if value.is_null() {
            if !field.optional {
                issues.push(format!("{pointer}: this field is not nullable"));
            }
            return;
        }
        match field.kind.as_str() {
            "model" => self.validate_value(pointer, &field.models, value, issues),
            "list" => {
                let Some(items) = value.as_array() else {
                    issues.push(format!("{pointer}: expected an array"));
                    return;
                };
                if field.models.is_empty() {
                    return;
                }
                for (index, item) in items.iter().enumerate() {
                    self.validate_value(&format!("{pointer}/{index}"), &field.models, item, issues);
                }
            }
            _ => {}
        }
    }

    fn validate_value(
        &self,
        pointer: &str,
        models: &[String],
        value: &Value,
        issues: &mut Vec<String>,
    ) {
        match models {
            [] => {}
            [single] => self.validate(pointer, single, value, issues),
            _ => {
                let members = models.iter().cloned().collect::<BTreeSet<_>>();
                let Some(union) = self.unions.iter().find(|union| {
                    union
                        .variants
                        .iter()
                        .map(|variant| variant.model.clone())
                        .collect::<BTreeSet<_>>()
                        == members
                }) else {
                    return;
                };
                let Some(discriminator) = &union.discriminator else {
                    return;
                };
                let Some(tag) = value.get(discriminator) else {
                    issues.push(format!(
                        "{pointer}/{discriminator}: {} requires its discriminator",
                        union.name
                    ));
                    return;
                };
                let Some(variant) = union
                    .variants
                    .iter()
                    .find(|variant| variant.value.as_ref() == Some(tag))
                    .or_else(|| {
                        union.variants.iter().find(|variant| {
                            self.models
                                .get(variant.model.as_str())
                                .is_some_and(|model| {
                                    model.fields.iter().any(|field| {
                                        field.alias == *discriminator
                                            && field.literals.contains(tag)
                                    })
                                })
                        })
                    })
                else {
                    issues.push(format!(
                        "{pointer}/{discriminator}: {tag} is not a {} variant",
                        union.name
                    ));
                    return;
                };
                self.validate(pointer, &variant.model, value, issues);
            }
        }
    }
}

pub(crate) fn census_issues(method: &str, response: &Value) -> Vec<String> {
    let corpus = corpus();
    let model = corpus
        .methods
        .iter()
        .find(|entry| entry.name == method)
        .unwrap_or_else(|| unreachable!("{method} is not a corpus method"))
        .response
        .clone()
        .unwrap_or_else(|| unreachable!("the reference declares no response model for {method}"));
    let mut issues = Vec::new();
    Census::new(&corpus).validate("", &model, response, &mut issues);
    issues
}

#[test]
fn every_model_the_census_references_has_an_entry() {
    let corpus = corpus();
    let census = Census::new(&corpus);
    let mut missing = BTreeSet::new();
    for model in &corpus.models {
        for field in &model.fields {
            for referenced in &field.models {
                if !census.models.contains_key(referenced.as_str()) {
                    missing.insert(format!("{}/{}: {referenced}", model.name, field.alias));
                }
            }
        }
    }
    let unions = corpus
        .unions
        .iter()
        .map(|union| union.name.as_str())
        .collect::<BTreeSet<_>>();
    for entry in corpus
        .methods
        .iter()
        .chain(&corpus.client_tool_methods)
        .chain(&corpus.server_requests)
    {
        for referenced in [&entry.params, &entry.response].into_iter().flatten() {
            if !census.models.contains_key(referenced.as_str())
                && !unions.contains(referenced.as_str())
            {
                missing.insert(format!("{}: {referenced}", entry.name));
            }
        }
    }
    for entry in &corpus.notifications {
        if !census.models.contains_key(entry.params.as_str()) {
            missing.insert(format!("{}: {}", entry.name, entry.params));
        }
    }
    for union in &corpus.unions {
        for variant in &union.variants {
            if !census.models.contains_key(variant.model.as_str()) {
                missing.insert(format!("{}: {}", union.name, variant.model));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "the census references models it does not carry: {missing:?}"
    );
    eprintln!(
        "app-server surface: models {} in the census, {} client-tool methods, {} server requests",
        corpus.models.len(),
        corpus.client_tool_methods.len(),
        corpus.server_requests.len()
    );
}

#[test]
fn every_probed_response_validates_against_the_census() {
    let corpus = corpus();
    let census = Census::new(&corpus);
    let responses = corpus
        .methods
        .iter()
        .filter_map(|entry| Some((entry.name.as_str(), entry.response.as_deref()?)))
        .collect::<BTreeMap<_, _>>();
    let backlog = ledger(DIVERGENT_RESPONSES);

    let (server, mut connection) = probe_connection();
    let mut probed = Vec::new();
    let mut unreachable = Vec::new();
    let mut conforming = Vec::new();
    let mut divergent = BTreeMap::new();
    let port_only = ledger(PORT_ONLY_METHODS);
    for (method, params) in probe_requests() {
        if port_only.contains_key(method) {
            continue;
        }
        let Some(result) = probe(&server, &mut connection, method, &params) else {
            unreachable.push(method);
            continue;
        };
        probed.push(method);
        let model = responses
            .get(method)
            .unwrap_or_else(|| unreachable!("{method} is not a corpus method"));
        let mut issues = Vec::new();
        census.validate("", model, &result, &mut issues);
        if issues.is_empty() {
            conforming.push(method);
        } else {
            divergent.insert(method, issues);
        }
    }

    assert!(
        probed.len() >= 12,
        "the probe reached only {} methods, which is too few to measure anything: {probed:?}",
        probed.len()
    );
    let unreachable_backlog = ledger(UNREACHABLE_PROBES);
    let unrecorded_unreachable = unreachable
        .iter()
        .filter(|method| !unreachable_backlog.contains_key(**method))
        .collect::<Vec<_>>();
    assert!(
        unrecorded_unreachable.is_empty(),
        "these probed methods answered with no result and are unrecorded: {unrecorded_unreachable:?}"
    );
    let stale_unreachable = unreachable_backlog
        .keys()
        .filter(|method| !unreachable.contains(&method.as_str()))
        .collect::<Vec<_>>();
    assert!(
        stale_unreachable.is_empty(),
        "these methods answer now and their unreachable entry is stale: {stale_unreachable:?}"
    );
    let unrecorded = divergent
        .iter()
        .filter(|(method, _)| !backlog.contains_key(**method))
        .map(|(method, issues)| format!("{method}: {}", issues.join("; ")))
        .collect::<Vec<_>>();
    assert!(
        unrecorded.is_empty(),
        "these responses diverge from the census and are unrecorded:\n{}",
        unrecorded.join("\n")
    );
    let stale = backlog
        .keys()
        .filter(|method| !divergent.contains_key(method.as_str()))
        .collect::<Vec<_>>();
    assert!(
        stale.is_empty(),
        "these entries no longer name a probed divergence and are stale: {stale:?}"
    );
    eprintln!(
        "app-server surface: responses {}/{} probed methods validate, {} awaiting a story {:?}, \
         {} unreachable {unreachable:?}",
        conforming.len(),
        probed.len(),
        divergent.len(),
        divergent.keys().collect::<Vec<_>>(),
        unreachable.len(),
    );
}

#[test]
fn a_surplus_or_missing_alias_is_reported_with_its_pointer() {
    let corpus = corpus();
    let census = Census::new(&corpus);

    let mut issues = Vec::new();
    census.validate(
        "",
        "ConnectorsReadResponse",
        &json!({"counts": {"total": 0, "connected": 0}, "connectors": []}),
        &mut issues,
    );
    assert_eq!(
        issues,
        ["/connectors: ConnectorsReadResponse does not declare this field"]
    );

    let mut issues = Vec::new();
    census.validate(
        "",
        "AgentsListResponse",
        &json!({"agents": []}),
        &mut issues,
    );
    assert_eq!(
        issues,
        ["/active: AgentsListResponse requires this field and it is absent"]
    );

    let mut issues = Vec::new();
    census.validate(
        "",
        "ConfigProxyReadResponse",
        &json!({"settings": {"values": {}, "descriptions": {}, "invented": true}}),
        &mut issues,
    );
    assert_eq!(
        issues,
        ["/settings/invented: ProxySettingsView does not declare this field"]
    );
}

const EFFECT_PROBES: &[(&str, &str, &str, &str)] = &[
    (
        "mcp_fixture_echo",
        r#"{"text":"hello"}"#,
        r#"{"echo":"hello"}"#,
        "null",
    ),
    (
        "bash",
        r#"{"command":"cargo test"}"#,
        r#"{"stdout":"ok","stderr":""}"#,
        "null",
    ),
    (
        "read_file",
        r#"{"file_path":"/w/a.rs","offset":1,"limit":10}"#,
        r#"{"file_path":"/w/a.rs","content":"x","num_lines":1,"start_line":1}"#,
        "null",
    ),
    (
        "todo",
        r#"{"action":"write","todos":[{"id":"a","content":"ship","status":"in_progress","priority":"high","surplus":true}]}"#,
        r#"{"todos":[]}"#,
        "null",
    ),
    (
        "write_file",
        r#"{"file_path":"/w/a.rs","content":"x"}"#,
        r#"{"file_path":"/w/a.rs","content":"x"}"#,
        "null",
    ),
    (
        "ask_user_question",
        r#"{"questions":[{"question":"Ship?","header":"Release","options":[{"label":"Yes"}],"multiSelect":false,"hideOther":false}]}"#,
        r#"{"answers":[{"question":"Ship?","answer":"Yes"}],"cancelled":false}"#,
        "null",
    ),
    (
        "web_search",
        r#"{"query":"rust"}"#,
        r#"{"query":"rust","answer":"a","sources":[]}"#,
        "null",
    ),
    (
        "web_fetch",
        r#"{"url":"https://example.com/a"}"#,
        r#"{"url":"https://example.com/a","content":"x","content_type":"text/html"}"#,
        "null",
    ),
    (
        "skill",
        r#"{"name":"probe"}"#,
        r#"{"name":"probe","content":"x"}"#,
        "null",
    ),
    (
        "task",
        r#"{"task":"audit","agent":"explore"}"#,
        r#"{"response":"done","turns_used":1,"completed":true}"#,
        r#"{"kind":"subagent","effect":{"parentSessionId":"session-1","childSessionId":"session-child","publicSessionId":"session-child","status":"completed","result":"done","turnsUsed":1,"completed":true}}"#,
    ),
];

struct EffectProbe {
    tool: String,
    arguments: String,
    typed_result: Value,
    projected_result: Value,
    display: Value,
}

struct GrantApproval;

impl vibe_core::policy::ApprovalAgent for GrantApproval {
    fn request<'a>(
        &'a self,
        _request: vibe_core::policy::ApprovalRequest,
    ) -> vibe_core::policy::ApprovalFuture<'a> {
        Box::pin(async { Ok(vibe_core::policy::ApprovalDecision::ApproveOnce) })
    }
}

async fn effect_probes() -> Vec<EffectProbe> {
    let mut probes: Vec<EffectProbe> = EFFECT_PROBES
        .iter()
        .map(|(tool, arguments, typed_result, display)| EffectProbe {
            tool: (*tool).to_owned(),
            arguments: (*arguments).to_owned(),
            typed_result: serde_json::from_str(typed_result).unwrap_or(Value::Null),
            projected_result: Value::Null,
            display: serde_json::from_str(display).unwrap_or(Value::Null),
        })
        .collect();
    probes.extend(workspace_effect_probes().await);
    probes
}

async fn workspace_effect_probes() -> Vec<EffectProbe> {
    use std::sync::Arc;

    use vibe_core::policy::{PermissionStore, ToolGuard, TrustDecision, TrustRootKind};
    use vibe_core::tools::{ToolInvocation, ToolRegistry};
    use vibe_core::workspace::{ReviewManager, Workspace, WorkspaceTools};

    let root = tempfile::tempdir().expect("a probe workspace");
    let file = root.path().join("probe.rs");
    fs::write(&file, "fn probe() {}\nfn other() {}\n").expect("the probe file is written");

    let workspace = Arc::new(Workspace::open(root.path()).expect("the probe workspace opens"));
    let review = Arc::new(ReviewManager::new(workspace.clone()));
    review.begin_turn_at(0).expect("a turn opens");
    let policy = PermissionStore::default();
    policy
        .set_trust(
            root.path(),
            TrustDecision::Trusted,
            TrustRootKind::Workspace,
        )
        .await
        .expect("the probe workspace is trusted");
    let registry = ToolRegistry::default();
    WorkspaceTools::new(workspace, review)
        .register(&registry, &ToolGuard::new(policy, Arc::new(GrantApproval)))
        .expect("the workspace tools register");

    let calls = [
        (
            "edit",
            json!({
                "file_path": file.display().to_string(),
                "old_string": "probe",
                "new_string": "probed",
            }),
        ),
        ("grep", json!({ "pattern": "fn", "path": "." })),
    ];
    let mut probes = Vec::new();
    for (tool, arguments) in calls {
        let output = registry
            .invoke(
                tool,
                ToolInvocation {
                    call_id: "call-1".to_owned(),
                    arguments: arguments.clone(),
                },
            )
            .await
            .unwrap_or_else(|error| unreachable!("{tool} answers the probe: {error}"));
        probes.push(EffectProbe {
            tool: tool.to_owned(),
            arguments: arguments.to_string(),
            typed_result: output.typed_result,
            projected_result: output.projected_result,
            display: output.display,
        });
    }
    probes
}

fn projected_history(events: &[vibe_core::events::EngineEvent]) -> Vec<Value> {
    use vibe_core::events::{EventEnvelope, ProjectionReducer};

    let mut reducer = ProjectionReducer::for_turn(PROBE_SESSION, "turn-1");
    for (index, event) in events.iter().enumerate() {
        let envelope = EventEnvelope {
            session_id: PROBE_SESSION.to_owned(),
            turn_id: Some("turn-1".to_owned()),
            emitted_at: 1_000 + index as u64,
            working_directory: None,
            event_id: index as u64 + 1,
            event: event.clone(),
        };
        reducer
            .apply(&envelope)
            .unwrap_or_else(|error| unreachable!("the projection accepts {event:?}: {error}"));
    }
    reducer
        .into_state()
        .history
        .iter()
        .map(|entry| serde_json::to_value(entry).unwrap_or(Value::Null))
        .collect()
}

#[test]
fn a_compaction_publishes_one_entry_whose_details_validate_against_the_census() {
    use vibe_core::events::EngineEvent;

    let corpus = corpus();
    let census = Census::new(&corpus);
    let mut issues = Vec::new();

    let started = projected_history(&[
        EngineEvent::UserMessage {
            attachments: Vec::new(),
            message_id: None,
            content: "go".to_owned(),
            user_display_content: None,
        },
        EngineEvent::CompactionStarted {
            compaction_id: "compaction-1".to_owned(),
            current_context_tokens: 180_000,
            threshold: 150_000,
        },
    ]);
    let entry = started
        .iter()
        .find(|entry| entry["kind"] == "compaction")
        .unwrap_or_else(|| unreachable!("a started compaction projects a checkpoint entry"));
    assert_eq!(entry["generationStatus"], "in_progress");
    assert_eq!(entry["message"], "Compacting context");
    census.validate("", "PublicCheckpointEntry", entry, &mut issues);
    assert_eq!(entry["details"]["currentContextTokens"], 180_000);
    assert_eq!(entry["details"]["threshold"], 150_000);

    let completed = projected_history(&[
        EngineEvent::UserMessage {
            attachments: Vec::new(),
            message_id: None,
            content: "go".to_owned(),
            user_display_content: None,
        },
        EngineEvent::CompactionStarted {
            compaction_id: "compaction-1".to_owned(),
            current_context_tokens: 180_000,
            threshold: 150_000,
        },
        EngineEvent::CompactionCompleted {
            compaction_id: "compaction-1".to_owned(),
            summary_length: 412,
            old_session_id: "session-old".to_owned(),
            new_session_id: "session-new".to_owned(),
        },
    ]);
    let entries: Vec<&Value> = completed
        .iter()
        .filter(|entry| entry["kind"] == "compaction")
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "the end patches the entry the start created rather than adding a second"
    );
    let entry = entries[0];
    assert_eq!(entry["generationStatus"], "completed");
    assert_eq!(entry["message"], "Context compacted");
    census.validate("", "PublicCheckpointEntry", entry, &mut issues);
    assert_eq!(entry["details"]["summaryLength"], 412);
    assert_eq!(entry["details"]["oldSessionId"], "session-old");
    assert_eq!(entry["details"]["newSessionId"], "session-new");

    let orphaned = projected_history(&[
        EngineEvent::UserMessage {
            attachments: Vec::new(),
            message_id: None,
            content: "go".to_owned(),
            user_display_content: None,
        },
        EngineEvent::CompactionCompleted {
            compaction_id: "compaction-1".to_owned(),
            summary_length: 7,
            old_session_id: "session-old".to_owned(),
            new_session_id: "session-new".to_owned(),
        },
    ]);
    let entry = orphaned
        .iter()
        .find(|entry| entry["kind"] == "compaction")
        .unwrap_or_else(|| unreachable!("an unmatched end still projects an entry"));
    census.validate("", "PublicCheckpointEntry", entry, &mut issues);

    assert!(
        issues.is_empty(),
        "the compaction details diverge from the census: {issues:?}"
    );
    eprintln!("app-server surface: compaction checkpoints 3/3 projections validate");
}

#[tokio::test]
async fn every_effect_kind_publishes_an_entry_that_validates_against_the_census() {
    use vibe_core::events::{EngineEvent, ToolEffectKind};

    let corpus = corpus();
    let census = Census::new(&corpus);
    let mut published = BTreeSet::new();
    let mut issues = Vec::new();
    for probe in effect_probes().await {
        let EffectProbe {
            tool,
            arguments,
            typed_result,
            projected_result,
            display,
        } = probe;
        let history = projected_history(&[
            EngineEvent::UserMessage {
                attachments: Vec::new(),
                message_id: None,
                content: "go".to_owned(),
                user_display_content: None,
            },
            EngineEvent::ToolCall {
                call_id: "call-1".to_owned(),
                name: tool.clone(),
                arguments,
                remote: None,
            },
            EngineEvent::ToolResult {
                call_id: "call-1".to_owned(),
                content: "done".to_owned(),
                typed_result,
                projected_result,
                display,
                duration_ms: 1,
                is_error: false,
                cancelled: false,
                skipped: false,
                approval: vibe_core::events::EffectApproval::default(),
            },
        ]);
        let entry = history
            .iter()
            .find(|entry| entry["type"] == "effect")
            .unwrap_or_else(|| unreachable!("{tool} projects an effect entry"));
        census.validate("", "PublicEffectEntry", entry, &mut issues);
        let kind = entry["detail"]["kind"]
            .as_str()
            .unwrap_or_else(|| unreachable!("{tool} publishes a detail kind"));
        published.insert(kind.to_owned());
        assert!(
            entry["detail"].get("toolCallId").is_none()
                && entry["detail"].get("arguments").is_none(),
            "{tool} still publishes the port's own detail keys: {}",
            entry["detail"]
        );
        if kind == ToolEffectKind::Subagent.label() {
            assert_eq!(
                entry["detail"]["childSessionId"], "session-child",
                "{tool} published no child session: {}",
                entry["detail"]
            );
        }
    }
    assert!(
        issues.is_empty(),
        "published effect entries diverge from the census: {issues:?}"
    );
    let toolless = [
        ToolEffectKind::Worktree,
        ToolEffectKind::Process,
        ToolEffectKind::Scratchpad,
    ];
    for kind in toolless {
        assert!(
            !published.contains(kind.label()),
            "a tool now publishes {}; probe it here instead of exempting it",
            kind.label()
        );
    }
    let expected = ToolEffectKind::ALL
        .into_iter()
        .filter(|kind| !toolless.contains(kind))
        .map(|kind| kind.label().to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(published, expected, "not every effect kind was published");
    eprintln!(
        "app-server surface: effect details {}/{} tool kinds validate, {} kinds no tool publishes",
        published.len(),
        expected.len(),
        toolless.len()
    );
}

#[test]
fn every_settled_effect_state_carries_the_display_its_variant_declares() {
    use vibe_core::events::{EngineEvent, ToolEffectKind};

    let corpus = corpus();
    let census = Census::new(&corpus);
    let call = EngineEvent::ToolCall {
        call_id: "call-1".to_owned(),
        name: "bash".to_owned(),
        arguments: r#"{"command":"cargo test"}"#.to_owned(),
        remote: None,
    };
    let result = |typed_result: Value, is_error: bool, cancelled: bool| EngineEvent::ToolResult {
        call_id: "call-1".to_owned(),
        content: "done".to_owned(),
        typed_result,
        projected_result: Value::Null,
        display: Value::Null,
        duration_ms: 1,
        is_error,
        cancelled,
        skipped: false,
        approval: vibe_core::events::EffectApproval::default(),
    };
    let start = EngineEvent::UserMessage {
        attachments: Vec::new(),
        message_id: None,
        content: "go".to_owned(),
        user_display_content: None,
    };
    let mut issues = Vec::new();
    for (label, event, expects_display) in [
        (
            "completed",
            result(json!({"stdout": "ok"}), false, false),
            true,
        ),
        ("failed", result(Value::Null, true, false), true),
        (
            "cancelled with a result",
            result(json!({"stdout": ""}), false, true),
            true,
        ),
        (
            "cancelled with none",
            result(Value::Null, false, true),
            false,
        ),
    ] {
        let history = projected_history(&[start.clone(), call.clone(), event]);
        let entry = history
            .iter()
            .find(|entry| entry["type"] == "effect")
            .unwrap_or_else(|| unreachable!("{label} projects an effect entry"));
        census.validate("", "PublicEffectEntry", entry, &mut issues);
        let display = &entry["state"]["display"];
        assert_eq!(
            !display.is_null(),
            expects_display,
            "{label} published the wrong display: {display}"
        );
        if expects_display {
            let mut display_issues = Vec::new();
            census.validate("", "EffectResultDisplay", display, &mut display_issues);
            assert!(
                display_issues.is_empty(),
                "{label} published a divergent result display: {display_issues:?}"
            );
        }
    }
    assert!(
        issues.is_empty(),
        "settled effect entries diverge from the census: {issues:?}"
    );
    assert_eq!(
        ToolEffectKind::from_tool_name("bash"),
        ToolEffectKind::Shell
    );
}

fn notice_probes() -> Vec<(&'static str, vibe_core::events::NoticeDetail)> {
    use vibe_core::events::{HookNotice, HookScope, HookSeverity, NoticeDetail};

    let hook = || HookNotice {
        scope: HookScope::PreTool,
        tool_name: Some("bash".to_owned()),
        tool_call_id: Some("call-1".to_owned()),
        hook_name: Some("guard".to_owned()),
        status: Some(HookSeverity::Ok),
        content: Some("checked".to_owned()),
    };
    vec![
        ("hook_run_started", NoticeDetail::HookRunStarted(hook())),
        ("hook_run_completed", NoticeDetail::HookRunCompleted(hook())),
        ("hook_started", NoticeDetail::HookStarted(hook())),
        ("hook_completed", NoticeDetail::HookCompleted(hook())),
        (
            "agent_changed",
            NoticeDetail::AgentChanged {
                agent_name: "explore".to_owned(),
            },
        ),
        (
            "context_cleared",
            NoticeDetail::ContextCleared {
                plan_file_path: Some("/w/plan.md".to_owned()),
            },
        ),
        (
            "session_title_updated",
            NoticeDetail::SessionTitleUpdated {
                title: "Audit".to_owned(),
            },
        ),
        (
            "plan_review_started",
            NoticeDetail::PlanReviewStarted {
                file_path: "/w/plan.md".to_owned(),
            },
        ),
        ("plan_review_ended", NoticeDetail::PlanReviewEnded),
        (
            "waiting_for_input",
            NoticeDetail::WaitingForInput {
                task_id: "task-1".to_owned(),
                label: Some("Waiting".to_owned()),
                predefined_answers: Some(vec!["Yes".to_owned()]),
            },
        ),
        (
            "scheduled_loop_fired",
            NoticeDetail::ScheduledLoopFired {
                loop_id: "loop-1".to_owned(),
            },
        ),
    ]
}

#[test]
fn every_notice_variant_validates_against_the_census() {
    let corpus = corpus();
    let census = Census::new(&corpus);
    let union = corpus
        .unions
        .iter()
        .find(|union| union.name == "NoticeDetail")
        .unwrap_or_else(|| unreachable!("the corpus carries the notice union"));
    let mut issues = Vec::new();
    let mut covered = BTreeSet::new();
    let removed = ledger(REMOVED_NOTICE_KINDS);
    for kind in removed.keys() {
        assert!(
            !union
                .variants
                .iter()
                .any(|variant| variant.value.as_ref().and_then(Value::as_str) == Some(kind)),
            "the reference declares the notice kind {kind} again; its removal entry is stale"
        );
    }
    for (kind, detail) in notice_probes() {
        if removed.contains_key(kind) {
            continue;
        }
        let entry = json!({
            "type": "notice",
            "id": "notice-1",
            "sessionId": PROBE_SESSION,
            "turnId": "turn-1",
            "createdAt": 1,
            "updatedAt": 1,
            "generationStatus": "completed",
            "level": "info",
            "message": "a notice",
            "detail": detail,
        });
        assert_eq!(entry["detail"]["kind"], kind);
        census.validate("", "PublicNoticeEntry", &entry, &mut issues);
        let variant = union
            .variants
            .iter()
            .find(|variant| variant.value.as_ref().and_then(Value::as_str) == Some(kind))
            .map_or("HookNoticeDetail", |variant| variant.model.as_str());
        covered.insert(variant.to_owned());
    }
    assert!(
        issues.is_empty(),
        "published notice entries diverge from the census: {issues:?}"
    );
    let expected = union
        .variants
        .iter()
        .map(|variant| variant.model.clone())
        .collect::<BTreeSet<_>>();
    assert_eq!(covered, expected, "a notice variant was never published");
    eprintln!(
        "app-server surface: notice details {}/{} variants validate",
        covered.len(),
        expected.len()
    );
}

#[test]
fn every_callback_union_form_validates_against_the_census() {
    use vibe_core::events::{
        ApprovalDecision, ApprovalDecisionType, CallbackDetail, CallbackOutput, EffectDetail,
        QuestionChoice, UserAnswer, UserQuestion, UserQuestionRequest, UserQuestionResult,
    };

    let corpus = corpus();
    let census = Census::new(&corpus);
    let request = UserQuestionRequest {
        questions: vec![UserQuestion {
            question: "Ship?".to_owned(),
            header: "Release".to_owned(),
            options: vec![QuestionChoice {
                label: "Yes".to_owned(),
                description: "Ship it".to_owned(),
            }],
            multi_select: false,
            hide_other: false,
        }],
        footer_note: None,
    };
    let details = [
        (
            "approval",
            CallbackDetail::Approval {
                effect: Box::new(EffectDetail::for_encoded_call(
                    "bash",
                    r#"{"command":"cargo test"}"#,
                )),
                required_permissions: vec![
                    vibe_core::policy::PermissionRequirement::command("cargo test"),
                    vibe_core::policy::PermissionRequirement::outside_path(std::path::Path::new(
                        "/srv/notes.txt",
                    )),
                ],
                choices: ApprovalDecisionType::ALL.to_vec(),
                path_scope_choices: vec![vibe_core::policy::PathGrantScope::Exact],
                related_entry_id: Some("entry-1".to_owned()),
                reason: None,
            },
        ),
        (
            "user_input",
            CallbackDetail::UserInput {
                request: request.clone(),
                related_entry_id: None,
            },
        ),
    ];
    let states = [
        ("open", json!({"status": "open"})),
        (
            "answered with an approval",
            json!({
                "status": "answered",
                "output": CallbackOutput::Approval {
                    decision: ApprovalDecision {
                        decision: ApprovalDecisionType::ApproveForSession,
                        path_scope: Some(vibe_core::policy::PathGrantScope::Exact),
                    },
                    feedback: None,
                },
            }),
        ),
        (
            "answered with an input",
            json!({
                "status": "answered",
                "output": CallbackOutput::UserInput {
                    result: UserQuestionResult {
                        answers: vec![UserAnswer {
                            question: "Ship?".to_owned(),
                            answer: "Yes".to_owned(),
                            is_other: false,
                        }],
                        cancelled: false,
                    },
                },
            }),
        ),
        (
            "cancelled",
            json!({"status": "cancelled", "reason": "interrupted"}),
        ),
        (
            "expired",
            json!({"status": "expired", "reason": "timed out"}),
        ),
    ];

    let mut issues = Vec::new();
    for (detail_label, detail) in &details {
        for (state_label, state) in &states {
            let entry = json!({
                "type": "callback",
                "id": "callback-entry",
                "sessionId": PROBE_SESSION,
                "turnId": "turn-1",
                "createdAt": 1,
                "updatedAt": 1,
                "generationStatus": "in_progress",
                "callbackId": "callback-1",
                "title": "Approve?",
                "detail": detail,
                "state": state,
            });
            let mut form = Vec::new();
            census.validate("", "PublicCallbackEntry", &entry, &mut form);
            if !form.is_empty() {
                issues.push(format!(
                    "{detail_label} / {state_label}: {}",
                    form.join("; ")
                ));
            }
        }
    }
    assert!(
        issues.is_empty(),
        "published callback entries diverge from the census:\n{}",
        issues.join("\n")
    );
    eprintln!(
        "app-server surface: callback unions {} details x {} states validate",
        details.len(),
        states.len()
    );
}

#[test]
fn a_callback_kind_the_client_did_not_declare_is_refused() {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    let batch = connection.dispatch(&frame(
        1,
        "initialize",
        &json!({
            "clientInfo": {"name": "surface-parity", "version": "1"},
            "capabilities": {
                "callbackKinds": ["approval"],
                "clientTools": [],
                "disabledNotifications": []
            }
        }),
    ));
    assert!(matches!(
        decode_frame(&batch.outbound[0]).expect("handshake answer"),
        Envelope::Success(_)
    ));
    connection.dispatch(
        &serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }))
        .expect("initialized frame"),
    );
    connection.dispatch(&frame(
        2,
        "session/start",
        &json!({"sessionId": PROBE_SESSION, "workingDirectory": "/workspace"}),
    ));

    let refused = connection.request_callback(
        PROBE_SESSION,
        "turn-1",
        vibe_core::events::CallbackKind::UserInput,
        "Ship?",
    );
    assert!(
        matches!(
            refused,
            Err(crate::server::ServerError::UnsupportedClientCallbackKind(_))
        ),
        "a user-input callback reached a client that declared only approvals: {refused:?}"
    );
}

fn issued_client_tool_requests() -> Vec<ClientToolRequest> {
    let session_id = PROBE_SESSION.to_owned();
    let terminal_id = "terminal-1".to_owned();
    vec![
        ClientToolRequest::ReadTextFile {
            session_id: session_id.clone(),
            path: "src/main.rs".to_owned(),
            line: Some(12),
            limit: Some(200),
        },
        ClientToolRequest::WriteTextFile {
            session_id: session_id.clone(),
            path: "src/main.rs".to_owned(),
            content: "fn main() {}\n".to_owned(),
        },
        ClientToolRequest::TerminalCreate {
            session_id: session_id.clone(),
            command: "cargo test".to_owned(),
            args: None,
            env: None,
            cwd: "/workspace".to_owned(),
            output_byte_limit: 1_048_576,
            tool_call_id: Some("call-1".to_owned()),
        },
        ClientToolRequest::TerminalWait {
            session_id: session_id.clone(),
            terminal_id: terminal_id.clone(),
        },
        ClientToolRequest::TerminalOutput {
            session_id: session_id.clone(),
            terminal_id: terminal_id.clone(),
        },
        ClientToolRequest::TerminalKill {
            session_id: session_id.clone(),
            terminal_id: terminal_id.clone(),
        },
        ClientToolRequest::TerminalRelease {
            session_id,
            terminal_id,
        },
    ]
}

#[test]
fn every_issued_client_tool_request_validates_against_the_census() {
    let corpus = corpus();
    let census = Census::new(&corpus);
    let issued = issued_client_tool_requests();

    let declared = corpus
        .client_tool_methods
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<BTreeSet<_>>();
    let issues_names = issued
        .iter()
        .map(ClientToolRequest::method)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        issues_names, declared,
        "the issued client-tool methods are not the reference set"
    );

    let params_models = corpus
        .client_tool_methods
        .iter()
        .filter_map(|entry| Some((entry.name.as_str(), entry.params.as_deref()?)))
        .collect::<BTreeMap<_, _>>();
    let mut issues = Vec::new();
    for request in &issued {
        let method = request.method();
        let envelope = serde_json::to_value(request).expect("a request serializes");
        let params = envelope.get("params").cloned().unwrap_or_else(|| json!({}));
        let model = params_models
            .get(method)
            .unwrap_or_else(|| unreachable!("{method} is not a corpus client-tool method"));
        let mut form = Vec::new();
        census.validate("", model, &params, &mut form);
        if !form.is_empty() {
            issues.push(format!("{method}: {}", form.join("; ")));
        }
    }

    for (model, answer) in [
        (
            "ClientToolReadTextFileResponse",
            json!({"content": "fn main() {}\n"}),
        ),
        (
            "ClientToolTerminalCreateResponse",
            json!({"terminalId": "terminal-1"}),
        ),
        (
            "ClientToolTerminalWaitResponse",
            json!({"exitCode": 0, "signal": null}),
        ),
        (
            "ClientToolTerminalOutputResponse",
            json!({"output": "ok", "truncated": false}),
        ),
        ("EmptyResponse", json!({})),
    ] {
        let mut form = Vec::new();
        census.validate("", model, &answer, &mut form);
        if !form.is_empty() {
            issues.push(format!("{model}: {}", form.join("; ")));
        }
    }

    assert!(
        issues.is_empty(),
        "issued client-tool bodies diverge from the census:\n{}",
        issues.join("\n")
    );
    eprintln!(
        "app-server surface: client-tool methods {}/{} issued",
        issued.len(),
        corpus.client_tool_methods.len()
    );
}

fn frame(id: i64, method: &str, params: &Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .expect("request frame")
}

fn handshake_response(connection: &mut ServerConnection) -> Value {
    let batch = connection.dispatch(&frame(
        1,
        "initialize",
        &json!({
            "clientInfo": {"name": "surface-parity", "version": "1"},
            "capabilities": {
                "callbackKinds": ["approval", "user_input"],
                "clientTools": [],
                "disabledNotifications": []
            }
        }),
    ));
    let response = decode_frame(&batch.outbound[0]).expect("handshake answer");
    let Envelope::Success(success) = response else {
        unreachable!("the handshake was rejected: {response:?}");
    };
    Value::Object(success.result.into_iter().collect())
}

fn probe_connection() -> (AppServer, ServerConnection) {
    let server = AppServer::default();
    let mut connection = server.connect(TransportKind::InProcess);
    handshake_response(&mut connection);
    connection.dispatch(
        &serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }))
        .expect("initialized frame"),
    );
    let started = connection.dispatch(&frame(
        2,
        "session/start",
        &json!({"sessionId": PROBE_SESSION, "workingDirectory": "/workspace"}),
    ));
    assert!(
        matches!(
            decode_frame(&started.outbound[0]).expect("session answer"),
            Envelope::Success(_)
        ),
        "the probe session did not start"
    );
    (server, connection)
}

fn probe(
    server: &AppServer,
    connection: &mut ServerConnection,
    method: &str,
    params: &Value,
) -> Option<Value> {
    let batch = connection.dispatch(&frame(99, method, params));
    let batch = match batch.outbound.first() {
        Some(_) => batch,
        None => run_deferred(server, batch)?,
    };
    match decode_frame(batch.outbound.first()?).ok()? {
        Envelope::Success(success) => Some(Value::Object(success.result.into_iter().collect())),
        _ => None,
    }
}

fn run_deferred(server: &AppServer, batch: DispatchBatch) -> Option<DispatchBatch> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    match batch.deferred.into_iter().next()? {
        DeferredWork::CloudRequest {
            request_id,
            method,
            params,
        } => Some(runtime.block_on(server.execute_cloud_request(request_id, method, params))),
        DeferredWork::McpCatalog {
            request_id,
            call,
            target,
            ..
        } => Some(runtime.block_on(server.execute_mcp_catalog(
            request_id,
            call,
            target,
            std::sync::Arc::new(|_, _| {}),
        ))),
        _ => None,
    }
}

fn wire_values<T: serde::Serialize>(values: &[T]) -> Vec<String> {
    values
        .iter()
        .filter_map(|value| {
            serde_json::to_value(value)
                .ok()
                .and_then(|value| value.as_str().map(ToOwned::to_owned))
        })
        .collect()
}

fn pinned_reference() -> Option<(PathBuf, PathBuf)> {
    let root = vibe_core::parity::replay::pinned_reference("app-server surface")?;
    let interpreter = pinned_interpreter(&root)?;
    Some((root, interpreter))
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    let Some((root, interpreter)) = pinned_reference() else {
        eprintln!("skipping the live app-server surface probe: no pinned checkout to capture from");
        return;
    };
    let workspace =
        vibe_core::platform::canonicalize(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .expect("workspace root");
    let temporary = tempfile::tempdir().expect("temporary root");
    let captured = temporary.path().join("corpus.json");
    let output = Command::new(&interpreter)
        .arg(workspace.join(CAPTURE_SCRIPT))
        .arg("--reference")
        .arg(&root)
        .arg("--output")
        .arg(&captured)
        .output()
        .expect("the capture script runs");
    assert!(
        output.status.success(),
        "{CAPTURE_SCRIPT} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let recaptured = fs::read_to_string(&captured).expect("captured corpus reads");
    let committed = fs::read_to_string(corpus_path()).expect("committed corpus reads");
    assert_eq!(
        recaptured.replace("\r\n", "\n"),
        committed.replace("\r\n", "\n"),
        "the committed corpus no longer matches the pinned reference; rerun {CAPTURE_SCRIPT}"
    );
}
