use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use vibe_core::engine::{EngineError, SessionStats, TurnOutcome, TurnStopReason};
use vibe_core::events::{
    ApplyOutcome, EventEnvelope, LifecycleState, ModelMessage, ProjectionReducer,
};
use vibe_core::llm::error::FailureCode;
use vibe_core::mcp::McpServerConfig;
use vibe_core::middleware::CompactionSettings;
use vibe_core::provider::{ProviderError, Usage};
use vibe_core::storage::HydratedSession;
use vibe_core::sync::lock;
use vibe_core::telemetry::ClientTelemetry;
use vibe_core::tools::ToolRegistry;
pub use vibe_protocol::{
    CallbackKind as ClientCallbackKind, ClientCapabilities, ClientEntrypoint, ClientInfo,
    ProtocolErrorCode,
};
use vibe_protocol::{
    Envelope, ErrorResponse, ProtocolError, RequestId, SuccessResponse, TerminalEmulator,
    TransportKind, decode_frame,
};

pub use crate::images::PreparedImages;
use crate::images::{provider_images, snapshot_attachments, validate_prepared_images};
use crate::server::{
    AppServer, DeferredWork, DispatchBatch, Execution, FrameSink, ServerConnection, ServerError,
    SessionIntent, SessionView,
};

pub use vibe_core::engine::EventObserver;
pub use vibe_core::events::{
    ApprovalDecisionType, CallbackDetail, EffectDetail, EffectResultDisplay, HookNotice, HookScope,
    HookSeverity, NoticeDetail, PublicCallbackState, PublicContentBlock, PublicEffectState,
    PublicEntryGenerationStatus, PublicEntryMetadata, PublicError, PublicHistoryEntry,
    PublicMessageRole, PublicNoticeLevel, ToolEffectKind, TurnErrorCode, UserQuestionRequest,
};
pub use vibe_harness::reconcile::AgentStatsSnapshot;

pub type DriverFuture<'a> =
    Pin<Box<dyn Future<Output = Result<TurnOutcome, DriverError>> + Send + 'a>>;
pub type TitleFuture = Pin<Box<dyn Future<Output = Option<String>> + Send + 'static>>;
pub type CompactionDriverFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SessionCompaction, DriverError>> + Send + 'a>>;

#[derive(Debug, Clone)]
pub struct SessionCompaction {
    pub summary: String,
    pub hydrated: HydratedSession,
}

pub trait TurnDriver: Send + Sync + 'static {
    fn run<'a>(&'a self, reservation: &'a TurnReservation) -> DriverFuture<'a>;

    fn plan_directory(&self) -> Option<PathBuf> {
        None
    }

    fn summary_provider(&self) -> Option<Arc<dyn vibe_core::engine::CompletionProvider>> {
        None
    }

    fn run_observed<'a>(
        &'a self,
        reservation: &'a TurnReservation,
        observer: Arc<dyn EventObserver>,
    ) -> DriverFuture<'a> {
        Box::pin(async move {
            let outcome = self.run(reservation).await?;
            for event in &outcome.events {
                observer.observe(event).map_err(DriverError::Observation)?;
            }
            Ok(outcome)
        })
    }

    fn interrupt(&self, _session_id: &str, _turn_id: &str) -> Result<(), DriverError> {
        Ok(())
    }

    fn steer(
        &self,
        _session_id: &str,
        _turn_id: &str,
        _content: &str,
        _inject_invoked_skill: bool,
    ) -> Result<(), DriverError> {
        Err(DriverError::UnsupportedControl("turn/steer"))
    }

    fn inject_context(
        &self,
        _session_id: &str,
        _content: &str,
        _as_message: bool,
        _inject_invoked_skill: bool,
    ) -> Result<(), DriverError> {
        Err(DriverError::UnsupportedControl("session/context/inject"))
    }

    fn resolve_callback(
        &self,
        _session_id: &str,
        _turn_id: &str,
        _callback_id: &str,
        _accepted: bool,
        _value: Option<&str>,
    ) -> Result<(), DriverError> {
        Err(DriverError::UnsupportedControl("callback/respond"))
    }

    fn compact<'a>(
        &'a self,
        _session_id: &'a str,
        _working_directory: &'a str,
        _extra_instructions: &'a str,
    ) -> CompactionDriverFuture<'a> {
        Box::pin(async { Err(DriverError::UnsupportedControl("session/compact/start")) })
    }

    fn title_model_is_fast(&self) -> Option<bool> {
        None
    }

    fn probe_utility_models(&self) {}

    fn generate_title(
        &self,
        _session_id: String,
        _messages: Vec<ModelMessage>,
        _previous_title: Option<String>,
        _telemetry: Arc<dyn ClientTelemetry>,
    ) -> TitleFuture {
        Box::pin(async { None })
    }

    fn clear_context(
        &self,
        _session_id: &str,
        _turn_id: &str,
        _continuation: &str,
        _plan_file_path: Option<&str>,
    ) -> Result<(), DriverError> {
        Err(DriverError::UnsupportedControl("session/context/clear"))
    }

    fn switch_agent(
        &self,
        _session_id: &str,
        _turn_id: &str,
        _profile: &vibe_core::extensions::AgentProfile,
        _intent: &SessionIntent,
        _tools: &ToolRegistry,
    ) -> Result<(), DriverError> {
        Err(DriverError::UnsupportedControl("agent switch"))
    }
}

pub(crate) fn schedule_title<D>(
    server: &AppServer,
    driver: &D,
    session_id: &str,
    turn_completing: bool,
    publish: impl Fn(Vec<u8>) + Send + 'static,
) where
    D: TurnDriver,
{
    let Some(periodic) = driver.title_model_is_fast() else {
        return;
    };
    let Some((job, started)) = server.title_job(session_id, periodic, turn_completing) else {
        return;
    };
    publish(started);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        server.land_title(job, None).into_iter().for_each(publish);
        return;
    };
    let title = driver.generate_title(
        job.session_id.clone(),
        job.messages.clone(),
        job.previous_title.clone(),
        server.client_telemetry(),
    );
    let server = server.clone();
    runtime.spawn(async move {
        let title = title.await;
        server.land_title(job, title).into_iter().for_each(publish);
    });
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOptions {
    pub working_directory: String,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub add_directories: Vec<String>,
    #[serde(default)]
    pub trusted: bool,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub tool_filters: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_tools: Vec<String>,
    #[serde(default)]
    pub disabled_tools: Vec<String>,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub max_turns: Option<i64>,
    #[serde(default)]
    pub max_tokens: Option<i64>,
    #[serde(default)]
    pub max_price_micros: Option<i64>,
    #[serde(default)]
    pub mode: Option<String>,
    #[serde(default)]
    pub thinking: bool,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub auto_approve: bool,
    #[serde(default)]
    pub headless: bool,
    #[serde(default)]
    pub resume: Option<String>,
    #[serde(default, rename = "continue")]
    pub continue_session: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TurnReservation {
    pub session_id: String,
    pub turn_id: String,
    pub prompt: String,
    pub input: Vec<PublicContentBlock>,
    pub prepared_images: Option<PreparedImages>,
    pub injected: bool,
    pub client_user_message_id: Option<String>,
    pub auto_title: Option<String>,
    pub user_display_content: Option<Value>,
    pub mention_stats: Option<Value>,
    pub working_directory: String,
    pub intent: SessionIntent,
    pub compaction: CompactionSettings,
    pub tools: ToolRegistry,
    pub hooks: crate::session_hooks::SessionHooks,
    pub system_prompt: Option<SessionSystemPrompt>,
    pub pricing: (f64, f64, Option<f64>),
}

pub type SubagentPromptComposer =
    Arc<dyn Fn(&vibe_core::extensions::AgentProfile) -> Result<String, String> + Send + Sync>;

pub type SubagentModelResolver = Arc<
    dyn Fn(&vibe_core::extensions::AgentProfile) -> Option<vibe_core::provider::config::ModelConfig>
        + Send
        + Sync,
>;

#[derive(Clone)]
pub struct SessionSystemPrompt {
    pub text: String,
    pub subagent: SubagentPromptComposer,
    pub model: Option<vibe_core::provider::config::ModelConfig>,
    pub subagent_model: SubagentModelResolver,
    pub agents: Vec<vibe_core::extensions::AgentProfile>,
}

impl std::fmt::Debug for SessionSystemPrompt {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SessionSystemPrompt")
            .field("text", &self.text)
            .finish_non_exhaustive()
    }
}

impl PartialEq for SessionSystemPrompt {
    fn eq(&self, other: &Self) -> bool {
        self.text == other.text
    }
}

impl Eq for SessionSystemPrompt {}

#[derive(Debug, Clone)]
pub struct ScheduledTurn {
    pub loop_id: String,
    pub reservation: TurnReservation,
    pub notice: PublicNotification,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnRequest {
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub prompt: String,
    #[serde(rename = "message")]
    pub input: Vec<PublicContentBlock>,
    #[serde(default)]
    pub injected: bool,
    #[serde(default)]
    pub client_user_message_id: Option<String>,
    #[serde(default)]
    pub auto_title: Option<String>,
    #[serde(default)]
    pub user_display_content: Option<Value>,
    #[serde(default)]
    pub mention_stats: Option<Value>,
}

impl TurnRequest {
    #[must_use]
    pub fn text(prompt: impl Into<String>) -> Self {
        let prompt = prompt.into();
        Self {
            idempotency_key: None,
            input: vec![PublicContentBlock::Text {
                text: prompt.clone(),
            }],
            prompt,
            injected: false,
            client_user_message_id: None,
            auto_title: None,
            user_display_content: None,
            mention_stats: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub price_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgrammaticTurn {
    pub session_id: String,
    pub turn_id: String,
    pub final_assistant: String,
    pub history: Vec<PublicHistoryEntry>,
    pub events: Vec<Value>,
    pub usage: PublicUsage,
    pub context_tokens: u64,
    pub steps: u32,
    pub checkpoints: u32,
    pub stop_reason: TurnStopReason,
    #[serde(default)]
    pub teleport_events: Vec<ProgrammaticTeleportEvent>,
}

impl ProgrammaticTurn {
    fn settled(turn_id: &str, outcome: TurnOutcome) -> Result<Self, ClientError> {
        let final_assistant = outcome
            .snapshot
            .history
            .iter()
            .rev()
            .find_map(|entry| match entry {
                PublicHistoryEntry::Message {
                    role: PublicMessageRole::Assistant,
                    content,
                    ..
                } => {
                    let text = content
                        .iter()
                        .filter_map(|block| match block {
                            PublicContentBlock::Text { text } => Some(text.as_str()),
                            PublicContentBlock::Image { .. }
                            | PublicContentBlock::Resource { .. } => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n\n");
                    (!text.is_empty()).then_some(text)
                }
                _ => None,
            })
            .unwrap_or_default();
        let events = outcome
            .events
            .iter()
            .map(serde_json::to_value)
            .collect::<Result<Vec<_>, _>>()
            .map_err(ClientError::Json)?;
        Ok(Self {
            session_id: outcome.session_id,
            turn_id: turn_id.to_owned(),
            final_assistant,
            history: outcome.snapshot.history,
            events,
            usage: PublicUsage {
                input_tokens: outcome.usage.input_tokens,
                output_tokens: outcome.usage.output_tokens,
                price_micros: outcome.price_micros,
            },
            context_tokens: outcome.context_tokens,
            steps: outcome.steps,
            checkpoints: outcome.checkpoints,
            stop_reason: outcome.stop_reason,
            teleport_events: Vec::new(),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PublicNotification {
    pub method: String,
    pub params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PublicDispatch {
    pub result: BTreeMap<String, Value>,
    pub notifications: Vec<PublicNotification>,
}

#[derive(Debug)]
pub enum InterruptOutcome {
    Complete,
    DriverOnly { canonical_error: ClientError },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ProgrammaticTeleportEvent {
    SummarizingContext {
        operation_id: String,
    },
    CheckingGit {
        operation_id: String,
    },
    PushRequired {
        operation_id: String,
        #[serde(default)]
        unpushed_count: u64,
        #[serde(default)]
        branch_not_pushed: bool,
    },
    Pushing {
        operation_id: String,
    },
    StartingWorkflow {
        operation_id: String,
    },
    Complete {
        operation_id: String,
        url: String,
    },
    #[serde(alias = "cancelled")]
    Failed {
        operation_id: String,
        #[serde(default = "teleport_cancelled")]
        error: vibe_core::events::PublicError,
    },
}

fn teleport_cancelled() -> PublicError {
    PublicError {
        message: "Teleport was cancelled".to_owned(),
        code: Some("teleport_cancelled".to_owned()),
        details: Value::Null,
    }
}

impl ProgrammaticTeleportEvent {
    #[must_use]
    pub fn operation_id(&self) -> &str {
        match self {
            Self::SummarizingContext { operation_id }
            | Self::CheckingGit { operation_id }
            | Self::PushRequired { operation_id, .. }
            | Self::Pushing { operation_id }
            | Self::StartingWorkflow { operation_id }
            | Self::Complete { operation_id, .. }
            | Self::Failed { operation_id, .. } => operation_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProgrammaticUpdate {
    HistoryEntry {
        event_id: u64,
        emitted_at: u64,
        entry: Box<PublicHistoryEntry>,
    },
    Watermark {
        event_id: u64,
        emitted_at: u64,
    },
    Stats {
        context_tokens: u64,
        input_tokens: u64,
        output_tokens: u64,
    },
    Accounting {
        stats: AgentStatsSnapshot,
        context_window: u64,
    },
    Renamed {
        title: Option<String>,
        preview: Option<String>,
    },
}

const MAX_PROGRAMMATIC_UPDATES: usize = 1_024;
pub(crate) const MAX_INTERACTIVE_CALLBACKS: usize = 8;
const MAX_INTERACTIVE_QUESTIONS: usize = 16;
const MAX_INTERACTIVE_OPTIONS_PER_QUESTION: usize = 32;
const MAX_INTERACTIVE_REQUEST_BYTES: usize = 64 * 1_024;

pub fn programmatic_update_channel(
    session_id: impl Into<String>,
) -> (
    Arc<dyn EventObserver>,
    tokio::sync::mpsc::Receiver<ProgrammaticUpdate>,
) {
    let (sender, receiver) = tokio::sync::mpsc::channel(MAX_PROGRAMMATIC_UPDATES);
    (
        Arc::new(ProgrammaticEventObserver {
            reducer: Mutex::new(ProjectionReducer::new(session_id)),
            emitted: Mutex::new(BTreeMap::new()),
            sender,
            next_update_id: AtomicU64::new(1),
        }),
        receiver,
    )
}

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("invalid app-server response: {0}")]
    InvalidResponse(String),
    #[error("app-server error {0:?}: {1}")]
    Protocol(vibe_protocol::ProtocolErrorCode, String),
    #[error(transparent)]
    Json(serde_json::Error),
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error("a unified session's work needs a Tokio runtime to run on")]
    NoRuntime,
}

#[derive(Debug, Error)]
pub enum DriverError {
    #[error("credential environment `{0}` is unavailable")]
    MissingCredentialEnvironment(String),
    #[error("turn `{0}` is stale")]
    StaleTurn(String),
    #[error("turn driver does not support `{0}`")]
    UnsupportedControl(&'static str),
    #[error("image attachment is invalid: {0}")]
    ImageAttachment(String),
    #[error("event observer failed: {0}")]
    Observation(String),
    #[error("compaction failed: {0}")]
    Compaction(String),
    #[error("tool registry failed: {0}")]
    Tool(String),
    #[error(transparent)]
    Provider(vibe_core::provider::ProviderError),
    #[error(transparent)]
    Storage(vibe_core::storage::StorageError),
    #[error(transparent)]
    Engine(vibe_core::engine::EngineError),
    #[error("{}", .0.message)]
    Published(PublicError),
}

fn request_bytes(id: RequestId, method: &str, params: Value) -> Result<Vec<u8>, ClientError> {
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .map_err(ClientError::Json)
}

fn session_stats(metadata: &vibe_core::storage::SessionMetadata) -> SessionStats {
    let value = |key: &str| {
        metadata
            .statistics
            .get(key)
            .and_then(Value::as_u64)
            .unwrap_or_default()
    };
    let seconds = metadata
        .statistics
        .get("last_turn_duration")
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let last_call = metadata
        .statistics
        .contains_key("last_turn_prompt_tokens")
        .then(|| vibe_core::engine::ModelCallStats {
            prompt_tokens: value("last_turn_prompt_tokens"),
            completion_tokens: value("last_turn_completion_tokens"),
            cached_tokens: value("last_turn_cached_tokens"),
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            duration_ms: if seconds.is_finite() && seconds > 0.0 {
                (seconds * 1_000.0).round() as u64
            } else {
                0
            },
        });
    SessionStats {
        last_call,
        usage: Usage {
            input_tokens: value("session_prompt_tokens"),
            output_tokens: value("session_completion_tokens"),
            cached_tokens: value("session_cached_tokens"),
        },
        context_tokens: value("context_tokens"),
        steps: u32::try_from(value("steps")).unwrap_or(u32::MAX),
        tool_calls: vibe_core::engine::ToolCallTally {
            agreed: value("tool_calls_agreed"),
            rejected: value("tool_calls_rejected"),
            hook_denied: value("tool_calls_hook_denied"),
            failed: value("tool_calls_failed"),
            succeeded: value("tool_calls_succeeded"),
        },
    }
}

#[must_use]
pub fn public_turn_error(reason: &TurnStopReason) -> Option<PublicError> {
    match reason {
        TurnStopReason::Refusal => Some(public_turn_failure(
            TurnErrorCode::Refusal,
            "Provider refused the request",
        )),
        TurnStopReason::ResponseLength => Some(public_turn_failure(
            TurnErrorCode::ResponseTooLong,
            "The model's response exceeded the maximum output token limit.",
        )),
        TurnStopReason::Failed => Some(public_turn_failure(
            TurnErrorCode::BackendError,
            "Turn failed",
        )),
        TurnStopReason::Complete
        | TurnStopReason::MaxSteps
        | TurnStopReason::TokenLimit
        | TurnStopReason::PriceLimit
        | TurnStopReason::Cancelled => None,
    }
}

pub(crate) fn public_turn_failure(code: TurnErrorCode, message: &str) -> PublicError {
    PublicError {
        message: message.to_owned(),
        code: serde_json::to_value(code)
            .ok()
            .and_then(|value| value.as_str().map(str::to_owned)),
        details: Value::Null,
    }
}

#[must_use]
pub fn turn_error_code(error: &DriverError) -> TurnErrorCode {
    match error {
        DriverError::ImageAttachment(_) => TurnErrorCode::InvalidImageAttachment,
        DriverError::Compaction(_) => TurnErrorCode::CompactionFailed,
        DriverError::MissingCredentialEnvironment(_) => TurnErrorCode::BackendError,
        DriverError::Provider(provider) => provider_error_code(provider),
        DriverError::Engine(EngineError::Provider(provider)) => provider_error_code(provider),
        DriverError::Engine(EngineError::Compaction(_)) => TurnErrorCode::CompactionFailed,
        DriverError::Published(error) => error
            .code
            .as_deref()
            .and_then(|code| serde_json::from_value(Value::String(code.to_owned())).ok())
            .unwrap_or(TurnErrorCode::InternalError),
        DriverError::StaleTurn(_)
        | DriverError::UnsupportedControl(_)
        | DriverError::Observation(_)
        | DriverError::Tool(_)
        | DriverError::Storage(_)
        | DriverError::Engine(_) => TurnErrorCode::InternalError,
    }
}

fn provider_error_code(error: &ProviderError) -> TurnErrorCode {
    match error {
        ProviderError::Call(call) => match call.failure.code() {
            FailureCode::RateLimit => TurnErrorCode::RateLimit,
            FailureCode::ContextTooLong => TurnErrorCode::ContextTooLong,
            FailureCode::ResponseTooLong => TurnErrorCode::ResponseTooLong,
            FailureCode::Refusal => TurnErrorCode::Refusal,
            FailureCode::IncompleteStream => TurnErrorCode::IncompleteStream,
            FailureCode::InvalidModel => TurnErrorCode::InvalidModel,
            FailureCode::InvalidApiKey => TurnErrorCode::InvalidApiKey,
            FailureCode::BackendError => TurnErrorCode::BackendError,
            FailureCode::InternalError => TurnErrorCode::InternalError,
        },
        ProviderError::ContextOverflow => TurnErrorCode::ContextTooLong,
        ProviderError::Refusal(_) => TurnErrorCode::Refusal,
        ProviderError::HttpStatus { status: 429 } => TurnErrorCode::RateLimit,
        ProviderError::HttpStatus { .. }
        | ProviderError::MalformedStream(_)
        | ProviderError::MissingUsage => TurnErrorCode::BackendError,
        ProviderError::InvalidRequest(_) => TurnErrorCode::InternalError,
    }
}

#[must_use]
pub fn public_driver_error(error: &DriverError) -> PublicError {
    if let DriverError::Published(error) = error {
        return error.clone();
    }
    PublicError {
        details: turn_error_details(error),
        ..public_turn_failure(turn_error_code(error), &error.to_string())
    }
}

#[must_use]
pub fn turn_error_details(error: &DriverError) -> Value {
    let provider = match error {
        DriverError::Provider(provider) | DriverError::Engine(EngineError::Provider(provider)) => {
            provider
        }
        _ => return Value::Null,
    };
    provider
        .call_failure()
        .and_then(vibe_core::llm::error::CallFailure::details)
        .map_or(Value::Null, Value::Object)
}

fn response_frame(outbound: Vec<Vec<u8>>) -> Result<Vec<u8>, ClientError> {
    let received = outbound.len();
    outbound
        .into_iter()
        .find(|frame| {
            matches!(
                decode_frame(frame),
                Ok(Envelope::Success(_) | Envelope::Error(_))
            )
        })
        .ok_or_else(|| {
            ClientError::InvalidResponse(format!(
                "no response among the {received} frames the request produced"
            ))
        })
}

fn response_result(
    bytes: Vec<u8>,
    expected_id: &RequestId,
) -> Result<BTreeMap<String, Value>, ClientError> {
    match decode_frame(&bytes).map_err(|error| ClientError::InvalidResponse(error.to_string()))? {
        Envelope::Success(SuccessResponse { id, result, .. }) if &id == expected_id => Ok(result),
        Envelope::Error(ErrorResponse {
            id,
            error: ProtocolError { code, message, .. },
            ..
        }) if &id == expected_id => Err(ClientError::Protocol(code, message)),
        _ => Err(ClientError::InvalidResponse(
            "response ID or shape does not match request".to_owned(),
        )),
    }
}

fn decode_public_dispatch(
    outbound: Vec<Vec<u8>>,
    request_id: &RequestId,
    method: &str,
) -> Result<PublicDispatch, ClientError> {
    let mut result = None;
    let mut notifications = Vec::new();
    for bytes in outbound {
        match decode_frame(&bytes)
            .map_err(|error| ClientError::InvalidResponse(error.to_string()))?
        {
            Envelope::Success(SuccessResponse {
                id,
                result: response,
                ..
            }) if &id == request_id => result = Some(response),
            Envelope::Error(ErrorResponse {
                id,
                error: ProtocolError { code, message, .. },
                ..
            }) if &id == request_id => return Err(ClientError::Protocol(code, message)),
            Envelope::Notification(notification) => {
                notifications.push(PublicNotification {
                    method: notification.method,
                    params: notification.params,
                });
            }
            _ => {
                return Err(ClientError::InvalidResponse(format!(
                    "unexpected frame returned by `{method}`"
                )));
            }
        }
    }
    Ok(PublicDispatch {
        result: result.ok_or_else(|| {
            ClientError::InvalidResponse(format!("missing response for `{method}`"))
        })?,
        notifications,
    })
}

mod echo;
pub(crate) mod headless;
pub(crate) mod in_process;
pub(crate) mod interactive;
pub(crate) mod live;
pub(crate) mod unified;

pub use echo::EchoTurnDriver;
pub use headless::{
    HeadlessService, HistoryPage, OpeningHistory, PublishedField, SavedSessions, StoredHistory,
    StoredPage, TeleportEvents,
};
pub use in_process::{InProcessClient, LiveNotificationListener, PendingPublicCall};

use in_process::ProgrammaticEventObserver;

pub use live::{LiveDriverConfig, LiveTurnDriver};

#[cfg(test)]
mod client_tests;
