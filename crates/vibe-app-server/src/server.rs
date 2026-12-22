use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

mod approvals;
mod attachment;
mod batch;

pub(crate) use attachment::Execution;
use attachment::apply_agent_profile_settings;
mod callbacks;
mod compaction;
mod connection;
mod connector_catalog;
mod leases;
mod manual_shell;
mod methods;
mod projection;
mod registry;
mod review;
mod runtime;
mod session_callbacks;
mod session_management;
mod session_plugins;
mod titles;
mod turn_queue;
mod turns;
mod unified;
mod vibe_code_host;
mod wire;

pub use approvals::{ApprovalAgentFactory, SessionToolFactory};
pub(crate) use manual_shell::ShellOperation;
pub use methods::EMITTED_NOTIFICATIONS;
pub(crate) use methods::notification_method;
#[cfg(test)]
pub(crate) use methods::{routed_methods, stdio_routed_methods};
pub use projection::entry_preview;
pub(crate) use projection::message_preview;
pub use runtime::SessionView;
pub(crate) use runtime::*;
pub use unified::UnifiedTurnWork;
use unified::drive_unified_turn;
pub use wire::SessionIntent;
pub(crate) use wire::*;

use approvals::{ChainedSessionToolFactory, DefaultApprovalFactory, NoAdditionalTools};
use turns::scheduled_loop_turn;

use batch::*;
use callbacks::*;
pub use connection::ServerConnection;
use projection::*;
use registry::SessionRegistry;
pub use vibe_code_host::{ClientLaunch, FrameSink};

use crate::client::{TurnReservation, public_turn_failure};
use crate::client_tools::ClientToolBridge;
use crate::connector_catalog::ConnectorAuthAction;
use crate::harness::HarnessSelection;
use crate::host::{now_millis, vibe_home};
use crate::projects::{
    LoopFire, PROJECTS_METHODS, ProjectsDispatch, ProjectsService, ProjectsServiceError,
};
use crate::resources::{
    CoreResourceBackend, McpCatalogCall, McpCatalogError, McpCatalogNotify, McpCatalogOutcome,
    McpCatalogTarget, RESOURCE_METHODS, ResourceBackend, ResourceDispatch, ResourceError,
    ResourceService, ResourceSession, ResourceSignals,
};
use crate::workspace::{
    RuntimeAttachment, WORKSPACE_METHODS, WorkspaceService, WorkspaceServiceError,
};
use crate::worktrees::{self, WorktreeInput, WorktreeResolution};
use serde::Deserialize;
use serde_json::{Value, json};
use thiserror::Error;
use vibe_core::config::DotenvValues;
use vibe_core::engine::CompletionProvider;
use vibe_core::events::{
    CallbackDetail, CallbackKind as EngineCallbackKind, CallbackOutput, EffectDetail,
    EffectResultDisplay, LifecycleState, ModelMessage, NoticeDetail, ProjectionSnapshot,
    PublicCallbackState, PublicContentBlock, PublicEffectState, PublicEntryGenerationStatus,
    PublicEntryMetadata, PublicError, PublicHistoryEntry, PublicMessageRole, PublicMessageSource,
    PublicTurn, PublicTurnStatus, TurnErrorCode,
};
use vibe_core::extensions::{AgentApproval, AgentProfile};
use vibe_core::integrations::redact;
use vibe_core::matching::NameFilter;
use vibe_core::mcp::McpServerConfig;
use vibe_core::middleware::CompactionSettings;
use vibe_core::observability;
use vibe_core::observability::{FileLog, LogLevel, LogSettings};
use vibe_core::policy::{
    ApprovalAgent, ApprovalDecision, ApprovalFuture, ApprovalRequest, PermissionRequirement,
};
use vibe_core::policy::{PermissionRule, PermissionStore, ToolGuard, TrustDecision, TrustRootKind};
use vibe_core::scratchpad::Scratchpad;
use vibe_core::storage::HydratedSession;
use vibe_core::sync::lock;
use vibe_core::telemetry::{ClientTelemetry, NoClientTelemetry};
use vibe_core::tools::builtins::{BuiltinTools, WebSearchAccess};
use vibe_core::tools::shell::ShellTools;
use vibe_core::tools::{ToolExecutionOutput, ToolInvocation, ToolRegistry};
use vibe_core::workspace::{ReviewManager, Workspace, WorkspaceTools};
use vibe_core::worktree::lifecycle::SessionWorktrees;
use vibe_core::worktree::{ManagedWorktree, PreparedWorktree, naming_model};
use vibe_protocol::{
    CallbackKind, ClientCapabilities, ClientEntrypoint, Envelope, ErrorResponse, InitializeParams,
    InitializeResponse, InvalidParamsData, InvalidParamsIssue, JsonRpcVersion, Notification,
    PathSegment, ProtocolError, ProtocolErrorCode, RequestId, ServerInfo, ServerRequest,
    SuccessResponse, TransportKind, decode_frame, encode_frame, is_server_method,
};

const INITIALIZE_METHOD: &str = "initialize";
const INITIALIZED_NOTIFICATION: &str = "initialized";
const SHUTDOWN_METHOD: &str = "shutdown";
const EXIT_NOTIFICATION: &str = "exit";
pub(crate) const CONFIG_FILE_LABEL: &str = "config.toml";
pub(crate) const FILE_HISTORY_LABEL: &str = "file history";
const MAX_CALLBACK_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_CALLBACK_REQUEST_BYTES: usize = 64 * 1024;
const MAX_CALLBACK_ANSWERS: usize = 16;
const MAX_CALLBACK_OPTIONS: usize = 32;
const MAX_CALLBACK_TEXT_BYTES: usize = 8 * 1024;

pub const INTERNAL_METHOD_PREFIX: &str = "internal/";

const INTERNAL_METHODS: &[&str] = &[
    "history/list",
    "session/continue",
    "session/delete",
    "session/fork",
    "session/history/clear",
    "session/list",
    "session/log/read",
    "session/resume",
    "session/title/update",
];

pub(crate) fn internal_method(transport: TransportKind, method: &str) -> Option<&str> {
    let method = method.strip_prefix(INTERNAL_METHOD_PREFIX)?;
    (transport == TransportKind::InProcess && INTERNAL_METHODS.contains(&method)).then_some(method)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HandoffNotice {
    Compacted { summary_length: usize },
    ContextCleared { plan_file_path: Option<String> },
}

type ConnectorAuthRequest = (String, String, String, ConnectorAuthAction);

pub(crate) const CONNECTION_ROOT_PARAM: &str = "\u{0}connectionRoot";

pub(crate) const CONNECTION_LAUNCH_PARAM: &str = "\u{0}connectionLaunch";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    New,
    AwaitingInitialized,
    Ready,
    ShuttingDown,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeferredWork {
    RunUnifiedTurn(unified::UnifiedTurnWork),
    AttachUnified {
        session_id: String,
    },
    ReleaseUnifiedCallback {
        session_id: String,
        callback_id: String,
        cancel_turn: bool,
    },
    RunTurn {
        session_id: String,
        turn_id: String,
        prompt: String,
        input: Vec<PublicContentBlock>,
        injected: bool,
        client_user_message_id: Option<String>,
        auto_title: Option<String>,
        user_display_content: Option<Value>,
        mention_stats: Option<Value>,
    },
    InterruptTurn {
        session_id: String,
        turn_id: String,
    },
    SteerTurn {
        session_id: String,
        turn_id: String,
        content: String,
        inject_invoked_skill: bool,
    },
    InjectContext {
        session_id: String,
        content: String,
        as_message: bool,
        inject_invoked_skill: bool,
    },
    ResolveCallback {
        session_id: String,
        turn_id: String,
        callback_id: String,
        accepted: bool,
        value: Option<String>,
    },
    CloudRequest {
        request_id: RequestId,
        method: String,
        params: BTreeMap<String, Value>,
    },
    ConfigureMcp {
        session_id: String,
        configs: Vec<McpServerConfig>,
    },
    McpCatalog {
        request_id: RequestId,
        call: McpCatalogCall,
        target: McpCatalogTarget,
        publish: bool,
    },
    VibeCode {
        request_id: RequestId,
        session_id: String,
        method: String,
        params: BTreeMap<String, Value>,
        launch: vibe_code_host::ClientLaunch,
    },
    CompactSession {
        request_id: RequestId,
        session_id: String,
        working_directory: String,
        extra_instructions: String,
    },
    ShellCommand {
        request_id: RequestId,
        session_id: String,
        operation_id: String,
        command: String,
        cwd: String,
        timeout_ms: u64,
    },
    ShellInterrupt {
        request_id: RequestId,
        session_id: String,
        operation_id: String,
    },
    CloseResources {
        session_id: String,
        generation: u64,
    },
}

pub fn mcp_catalog_notifier(
    publish: bool,
    deliver: impl Fn(Vec<u8>) + Send + Sync + 'static,
) -> McpCatalogNotify {
    Arc::new(move |method, params| {
        if publish {
            deliver(encode_notification(
                notification_method(method),
                params.into_iter().collect(),
            ));
        }
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DispatchBatch {
    pub outbound: Vec<Vec<u8>>,
    pub deferred: Vec<DeferredWork>,
    pub close_after_flush: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledLoopWork {
    pub fire: LoopFire,
    pub work: DeferredWork,
}

impl DispatchBatch {
    fn empty() -> Self {
        Self {
            outbound: Vec::new(),
            deferred: Vec::new(),
            close_after_flush: false,
        }
    }
}

#[derive(Clone)]
pub struct AppServer {
    sessions: Arc<Mutex<SessionRegistry>>,
    resources: Arc<Mutex<ResourceService>>,
    resource_backend: Option<Arc<dyn ResourceBackend>>,
    workspace: Arc<WorkspaceService>,
    projects: Arc<ProjectsService>,
    approval_factory: Arc<dyn ApprovalAgentFactory>,
    session_tool_factory: Arc<dyn SessionToolFactory>,
    builtin_tools: Arc<BuiltinTools>,
    shell_tools: Arc<ShellTools>,
    pub(crate) client_tools: Arc<ClientToolBridge>,
    client_telemetry: Arc<dyn ClientTelemetry>,
    utility_provider: Option<Arc<dyn CompletionProvider>>,
    secondary_provider: Option<Arc<dyn CompletionProvider>>,
    harness: Arc<HarnessSelection>,
    #[cfg(test)]
    next_turn: Arc<AtomicU64>,
    next_callback: Arc<AtomicU64>,
    leases: leases::Leases,
    connector_catalogs:
        Arc<Mutex<BTreeMap<String, (crate::connector_catalog::ResolvedCatalog, i64)>>>,
    connector_auth_requests: Arc<Mutex<BTreeSet<ConnectorAuthRequest>>>,
    session_plugins: Arc<Mutex<BTreeMap<String, Arc<crate::plugins::SessionPlugins>>>>,
    pluginless: Arc<Mutex<BTreeSet<String>>>,
    unified: Arc<Mutex<BTreeMap<String, Arc<unified::UnifiedSession>>>>,
}

impl Default for AppServer {
    fn default() -> Self {
        let home = vibe_home();
        Self {
            sessions: Arc::new(Mutex::new(SessionRegistry::default())),
            resources: Arc::new(Mutex::new(ResourceService::default().logging_to(
                FileLog::in_home(&home, LogSettings::from_environment().unwrap_or_default()),
            ))),
            resource_backend: Some(Arc::new(CoreResourceBackend::default())),
            workspace: Arc::new(WorkspaceService::default()),
            projects: Arc::new(ProjectsService::default()),
            approval_factory: Arc::new(DefaultApprovalFactory),
            session_tool_factory: Arc::new(NoAdditionalTools),
            builtin_tools: Arc::new(BuiltinTools::new(
                home.clone(),
                WebSearchAccess::from_environment(&DotenvValues::global(&home), "MISTRAL_API_KEY"),
            )),
            shell_tools: Arc::new(ShellTools::new(home)),
            client_tools: Arc::new(ClientToolBridge::default()),
            client_telemetry: Arc::new(NoClientTelemetry),
            utility_provider: None,
            secondary_provider: None,
            harness: Arc::new(HarnessSelection::default()),
            #[cfg(test)]
            next_turn: Arc::new(AtomicU64::new(1)),
            next_callback: Arc::new(AtomicU64::new(1)),
            leases: Arc::new(Mutex::new(BTreeMap::new())),
            connector_catalogs: Arc::new(Mutex::new(BTreeMap::new())),
            connector_auth_requests: Arc::new(Mutex::new(BTreeSet::new())),
            session_plugins: Arc::new(Mutex::new(BTreeMap::new())),
            pluginless: Arc::new(Mutex::new(BTreeSet::new())),
            unified: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }
}

impl AppServer {
    #[must_use]
    pub fn with_resource_backend(backend: Arc<dyn ResourceBackend>) -> Self {
        Self {
            resource_backend: Some(backend),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn with_workspace_service(service: WorkspaceService) -> Self {
        Self::default().using_workspace_service(service)
    }

    #[must_use]
    pub fn with_projects_service(service: ProjectsService) -> Self {
        Self {
            projects: Arc::new(service),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn using_workspace_service(self, service: WorkspaceService) -> Self {
        let log = FileLog::in_home(
            service.vibe_home(),
            LogSettings::from_environment().unwrap_or_default(),
        );
        let _ = vibe_core::trust::TrustStore::for_vibe_home(service.vibe_home());
        let mut server = self.logging_to(log);
        let unified = server.harness.use_unified;
        server.workspace = Arc::new(service.with_unified_views(unified));
        server
    }

    #[must_use]
    pub fn logging_to(self, log: FileLog) -> Self {
        lock(&self.resources).set_log(log);
        self
    }

    #[must_use]
    pub fn using_projects_service(mut self, service: ProjectsService) -> Self {
        self.projects = Arc::new(service);
        self
    }

    #[must_use]
    pub fn using_client_telemetry(mut self, telemetry: Arc<dyn ClientTelemetry>) -> Self {
        self.client_telemetry = telemetry;
        self
    }

    pub(crate) fn client_telemetry(&self) -> Arc<dyn ClientTelemetry> {
        Arc::clone(&self.client_telemetry)
    }

    #[must_use]
    pub fn using_harness_selection(mut self, harness: HarnessSelection) -> Self {
        self.workspace = Arc::new(
            (*self.workspace)
                .clone()
                .with_unified_views(harness.use_unified),
        );
        self.harness = Arc::new(harness);
        self
    }

    #[must_use]
    pub fn harness_selection(&self) -> &HarnessSelection {
        &self.harness
    }

    #[must_use]
    pub fn using_utility_provider(mut self, provider: Option<Arc<dyn CompletionProvider>>) -> Self {
        self.utility_provider = provider;
        self
    }

    #[must_use]
    pub fn using_secondary_provider(
        mut self,
        provider: Option<Arc<dyn CompletionProvider>>,
    ) -> Self {
        self.secondary_provider = provider;
        self
    }

    #[must_use]
    pub(crate) fn defaulting_secondary_provider(
        self,
        provider: Option<Arc<dyn CompletionProvider>>,
    ) -> Self {
        if self.secondary_provider.is_some() {
            return self;
        }
        self.using_secondary_provider(provider)
    }

    #[must_use]
    pub(crate) fn using_approval_factory(
        mut self,
        approval_factory: Arc<dyn ApprovalAgentFactory>,
    ) -> Self {
        self.approval_factory = approval_factory;
        self
    }

    #[must_use]
    pub fn using_session_tool_factory(
        mut self,
        session_tool_factory: Arc<dyn SessionToolFactory>,
    ) -> Self {
        self.session_tool_factory = Arc::new(ChainedSessionToolFactory {
            existing: self.session_tool_factory,
            additional: session_tool_factory,
        });
        self
    }

    #[must_use]
    pub fn using_web_search_access(mut self, access: Option<WebSearchAccess>) -> Self {
        self.builtin_tools = Arc::new(self.builtin_tools.as_ref().clone().with_web_search(access));
        self
    }

    #[must_use]
    pub fn using_surface_extension(
        mut self,
        approval_factory: Arc<dyn ApprovalAgentFactory>,
        session_tool_factory: Arc<dyn SessionToolFactory>,
    ) -> Self {
        self.approval_factory = approval_factory;
        self.session_tool_factory = Arc::new(ChainedSessionToolFactory {
            existing: self.session_tool_factory,
            additional: session_tool_factory,
        });
        self
    }

    #[must_use]
    pub fn workspace_service(&self) -> WorkspaceService {
        self.workspace.as_ref().clone()
    }

    pub fn connect(&self, transport: TransportKind) -> ServerConnection {
        ServerConnection {
            server: self.clone(),
            state: ConnectionState::New,
            transport,
            capabilities: ClientCapabilities::default(),
            attached_sessions: BTreeSet::new(),
            root: None,
            entrypoint: ClientEntrypoint::Unknown,
            client_name: None,
            launch: None,
            pending_server_requests: HashMap::new(),
        }
    }

    pub fn session(&self, session_id: &str) -> Result<SessionView, ServerError> {
        let sessions = self.lock_sessions();
        sessions
            .get(session_id)
            .map(SessionView::from)
            .ok_or_else(|| ServerError::SessionNotFound(session_id.to_owned()))
    }

    pub(crate) fn tool_registry(&self, session_id: &str) -> Result<ToolRegistry, ServerError> {
        let sessions = self.lock_sessions();
        sessions
            .get(session_id)
            .map(|session| session.tools.clone())
            .ok_or_else(|| ServerError::SessionNotFound(session_id.to_owned()))
    }

    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, SessionRegistry> {
        lock(&self.sessions)
    }

    pub(crate) fn start_registry_sync(&self, session_id: &str) {
        if !self.workspace.registry_skills_enabled() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some((working_directory, trusted)) = self
            .lock_sessions()
            .get(session_id)
            .map(|session| (session.working_directory.clone(), session.intent.trusted))
        else {
            return;
        };
        let workspace = Arc::clone(&self.workspace);
        let sessions = Arc::clone(&self.sessions);
        let session_id = session_id.to_owned();
        runtime.spawn(async move {
            let result = workspace
                .refresh_registry_skills(std::path::Path::new(&working_directory), trusted)
                .await;
            if result.status != vibe_core::skills::registry::sync::SyncStatus::Ok {
                return;
            }
            if let Some(session) = lock(&sessions).get_mut(&session_id) {
                session.system_prompt = None;
            }
        });
    }
}

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("connection is not initialized")]
    NotInitialized,
    #[error("session `{0}` was not found")]
    SessionNotFound(String),
    #[error("session `{0}` already exists")]
    SessionConflict(String),
    #[error("projects workflow failed: {0}")]
    Projects(String),
    #[error("turn `{0}` is stale")]
    StaleTurn(String),
    #[error("deferred work reserved no turn")]
    MissingTurnReservation,
    #[error("turn completion is not terminal: {0:?}")]
    NonTerminalCompletion(LifecycleState),
    #[error("another callback is already pending")]
    CallbackConflict,
    #[error("callback kind `{0:?}` is not supported")]
    UnsupportedCallbackKind(EngineCallbackKind),
    #[error("client does not support callback kind `{0:?}`")]
    UnsupportedClientCallbackKind(EngineCallbackKind),
    #[error("callback detail is invalid: {0}")]
    InvalidCallbackDetail(String),
    #[error("tool execution failed: {0}")]
    Tool(String),
    #[error("resource cleanup failed: {0}")]
    Resource(String),
    #[error(transparent)]
    Json(serde_json::Error),
    #[error(transparent)]
    Protocol(#[from] vibe_protocol::ProtocolValidationError),
}

pub(crate) struct ParamsRejection {
    message: String,
    issues: Vec<InvalidParamsIssue>,
}

impl ParamsRejection {
    fn with_issues(issues: Vec<InvalidParamsIssue>) -> Self {
        Self {
            message: "Invalid request parameters".to_owned(),
            issues,
        }
    }

    fn at_root(message: String) -> Self {
        Self {
            issues: vec![InvalidParamsIssue {
                path: Vec::new(),
                message: message.clone(),
            }],
            message,
        }
    }
}

fn from_params<T: for<'de> Deserialize<'de>>(
    params: &BTreeMap<String, Value>,
) -> Result<T, ParamsRejection> {
    let value = Value::Object(
        params
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error
            .path()
            .iter()
            .filter_map(|segment| match segment {
                serde_path_to_error::Segment::Seq { index } => Some(PathSegment::Index(*index)),
                serde_path_to_error::Segment::Map { key }
                | serde_path_to_error::Segment::Enum { variant: key } => {
                    Some(PathSegment::Field(key.clone()))
                }
                serde_path_to_error::Segment::Unknown => None,
            })
            .collect();
        let message = error.into_inner().to_string();
        ParamsRejection {
            issues: vec![InvalidParamsIssue {
                path,
                message: message.clone(),
            }],
            message,
        }
    })
}

fn result_map<const N: usize>(entries: [(&str, Value); N]) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

fn next_event_id(session: &mut SessionRuntime) -> u64 {
    session.event_watermark = session.event_watermark.saturating_add(1);
    session.event_watermark
}

fn session_updated_frame(session: &mut SessionRuntime) -> Vec<u8> {
    let status = public_session_status(session);
    let updated_at = session.updated_at;
    let event_id = next_event_id(session);
    encode_notification(
        "session/updated",
        result_map([
            ("eventId", json!(event_id)),
            ("sessionId", json!(session.id)),
            (
                "patch",
                json!([
                    {"op": "replace", "path": "/status", "value": status},
                    {"op": "replace", "path": "/updatedAt", "value": updated_at},
                ]),
            ),
            ("emittedAt", json!(now_millis())),
        ]),
    )
}

fn session_snapshot_frame(session: &mut SessionRuntime) -> Vec<u8> {
    let event_id = next_event_id(session);
    let state = public_session_state(session);
    encode_notification(
        "session/snapshot",
        result_map([
            ("eventId", json!(event_id)),
            ("sessionId", json!(session.id)),
            ("state", state),
            ("emittedAt", json!(now_millis())),
        ]),
    )
}

fn rejection_frames(status: Vec<u8>) -> Vec<Vec<u8>> {
    if status.is_empty() {
        Vec::new()
    } else {
        vec![status]
    }
}

fn object(value: Value) -> BTreeMap<String, Value> {
    match value {
        Value::Object(map) => map.into_iter().collect(),
        _ => BTreeMap::new(),
    }
}

impl AppServer {
    pub(crate) fn mint_turn_id(&self) -> String {
        #[cfg(test)]
        {
            format!("turn-{}", self.next_turn.fetch_add(1, Ordering::Relaxed))
        }
        #[cfg(not(test))]
        {
            vibe_core::session_id::uuid_v4()
        }
    }
}

#[cfg(test)]
mod server_tests;
