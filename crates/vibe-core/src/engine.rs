use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::compaction::{CompactionFailure, CompactionFailureReason};
use crate::events::{
    EngineEvent, EventEnvelope, ModelMessage, ProjectionError, ProjectionSnapshot,
    PublicContentBlock,
};
use crate::hooks::{HookSessionContext, HooksManager};
use crate::middleware::{CompactionSettings, ConversationMiddleware};
use crate::provider::{AssistantMessage, ProviderError, ProviderStream, Usage};
use crate::tools::{ToolExecutionOutput, ToolVerdict};
use crate::tracing::{BackendFailure, TracedError};

mod compact;
mod contracts;
mod controls;
mod ledger;
mod streaming;
mod tool_call;
mod tool_round;
mod turn;

pub use compact::SummaryRequestRecorder;
pub use contracts::{
    Compactor, CompletionProvider, CompositeEventObserver, EventObserver, NoTools,
    NoopEventObserver, NoopTranscriptSink, RejectCompaction, SessionTranscriptSink, ToolExecutor,
    TranscriptSink, chunks_of, session_token_cost,
};
pub use controls::{CancellationToken, TurnControl, TurnControlHandle};

pub type ProviderFuture<'a> =
    Pin<Box<dyn Future<Output = Result<AssistantMessage, ProviderError>> + Send + 'a>>;
pub type ProviderStreamFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ProviderStream<'a>, ProviderError>> + Send + 'a>>;

pub type ToolFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ToolExecutionOutput, String>> + Send + 'a>>;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolStreamItem {
    Output(String),
    ChildSession(String),
}

impl From<String> for ToolStreamItem {
    fn from(chunk: String) -> Self {
        Self::Output(chunk)
    }
}

pub type ToolStreamSink = Arc<dyn Fn(ToolStreamItem) -> Result<(), String> + Send + Sync>;
pub type CompactionFuture<'a> =
    Pin<Box<dyn Future<Output = Result<CompactionResult, CompactionFailure>> + Send + 'a>>;
pub type PersistenceFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

const INTERRUPTED_TOOL_RESULT: &str =
    "<user_cancellation>Tool execution interrupted</user_cancellation>";
pub const DEFAULT_AGENT_PROFILE: &str = "default";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionStats {
    pub usage: Usage,
    pub context_tokens: u64,
    pub steps: u32,
    pub last_call: Option<ModelCallStats>,
    pub tool_calls: ToolCallTally,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelCallStats {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub cached_tokens: u64,
    pub duration_ms: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolCallTally {
    pub agreed: u64,
    pub rejected: u64,
    pub hook_denied: u64,
    pub failed: u64,
    pub succeeded: u64,
}

impl ToolCallTally {
    pub fn observe(&mut self, event: &EngineEvent) {
        let (before, after) = Self::settled_by(event);
        *self = self
            .plus(before)
            .plus(after)
            .plus(Self::abandoned_by(event));
    }

    #[must_use]
    pub fn abandoned_by(event: &EngineEvent) -> Self {
        Self {
            failed: u64::from(matches!(event, EngineEvent::ToolCallAbandoned { .. })),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn settled_by(event: &EngineEvent) -> (Self, Self) {
        let mut before = Self::default();
        let mut after = Self::default();
        let EngineEvent::ToolResult {
            is_error,
            skipped,
            approval,
            ..
        } = event
        else {
            return (before, after);
        };
        if *skipped {
            if approval.is_unset() {
                before.hook_denied = 1;
            } else {
                before.rejected = 1;
            }
        } else if !*is_error {
            before.agreed = 1;
            after.succeeded = 1;
        } else if approval.is_unset() {
            after.failed = 1;
        } else {
            if approval.decision == Some(ToolVerdict::Execute) {
                before.agreed = 1;
            }
            before.failed = 1;
        }
        (before, after)
    }

    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        Self {
            agreed: self.agreed.saturating_add(other.agreed),
            rejected: self.rejected.saturating_add(other.rejected),
            hook_denied: self.hook_denied.saturating_add(other.hook_denied),
            failed: self.failed.saturating_add(other.failed),
            succeeded: self.succeeded.saturating_add(other.succeeded),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EngineLimits {
    pub max_steps: i64,
    pub max_total_tokens: i64,
    pub max_price_micros: i64,
    pub input_price_per_million_micros: u64,
    pub output_price_per_million_micros: u64,
    pub max_response_bytes: usize,
}

impl Default for EngineLimits {
    fn default() -> Self {
        Self {
            max_steps: i64::MAX,
            max_total_tokens: i64::MAX,
            max_price_micros: i64::MAX,
            input_price_per_million_micros: 0,
            output_price_per_million_micros: 0,
            max_response_bytes: 2 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionResult {
    pub new_session_id: String,
    pub summary: String,
    pub messages: Vec<ModelMessage>,
    pub usage: Usage,
    pub failure: Option<CompactionFailureReason>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnStopReason {
    Complete,
    MaxSteps,
    TokenLimit,
    PriceLimit,
    Refusal,
    ResponseLength,
    Cancelled,
    Failed,
}

impl TurnStopReason {
    #[must_use]
    pub const fn is_limit(&self) -> bool {
        matches!(self, Self::MaxSteps | Self::TokenLimit | Self::PriceLimit)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnOutcome {
    pub session_id: String,
    pub events: Vec<EventEnvelope>,
    pub snapshot: ProjectionSnapshot,
    pub messages: Vec<ModelMessage>,
    pub usage: Usage,
    pub context_tokens: u64,
    pub price_micros: u64,
    pub steps: u32,
    pub checkpoints: u32,
    pub stop_reason: TurnStopReason,
}

struct TurnSettings {
    limits: EngineLimits,
    baseline: SessionStats,
    observer: Arc<dyn EventObserver>,
    middleware: Vec<Arc<dyn ConversationMiddleware>>,
    compaction: CompactionSettings,
    invoked_skills: Option<Arc<dyn crate::skills::InvokedSkillResolver>>,
    injected_prompt: bool,
    user_message_id: Option<String>,
    user_attachments: Vec<PublicContentBlock>,
    user_input_text: Option<String>,
    user_display_content: Option<Value>,
    agent_profile: String,
    working_directory: Option<PathBuf>,
    hooks: Option<TurnHooks>,
    request_census: Option<crate::telemetry::TelemetryContext>,
}

#[derive(Clone)]
pub struct TurnHooks {
    pub manager: Arc<HooksManager>,
    pub transcript_path: String,
    pub cwd: String,
    pub parent_session_id: Option<String>,
}

impl TurnHooks {
    fn context(&self, session_id: &str) -> HookSessionContext {
        HookSessionContext {
            session_id: session_id.to_owned(),
            transcript_path: self.transcript_path.clone(),
            cwd: self.cwd.clone(),
            parent_session_id: self.parent_session_id.clone(),
        }
    }
}

impl Default for TurnSettings {
    fn default() -> Self {
        Self {
            limits: EngineLimits::default(),
            baseline: SessionStats::default(),
            observer: Arc::new(NoopEventObserver),
            middleware: Vec::new(),
            compaction: CompactionSettings::default(),
            invoked_skills: None,
            injected_prompt: false,
            user_message_id: None,
            user_attachments: Vec::new(),
            user_input_text: None,
            user_display_content: None,
            agent_profile: DEFAULT_AGENT_PROFILE.to_owned(),
            working_directory: None,
            hooks: None,
            request_census: None,
        }
    }
}

pub struct ConversationEngine<P, T = NoTools, C = RejectCompaction, S = NoopTranscriptSink> {
    provider: P,
    tools: T,
    compactor: C,
    sink: S,
    settings: TurnSettings,
}

impl<P> ConversationEngine<P> {
    #[must_use]
    pub fn new(provider: P) -> Self {
        Self {
            provider,
            tools: NoTools,
            compactor: RejectCompaction,
            sink: NoopTranscriptSink,
            settings: TurnSettings::default(),
        }
    }
}

impl<P, T, C, S> ConversationEngine<P, T, C, S> {
    #[must_use]
    pub fn with_tools<T2>(self, tools: T2) -> ConversationEngine<P, T2, C, S> {
        ConversationEngine {
            provider: self.provider,
            tools,
            compactor: self.compactor,
            sink: self.sink,
            settings: self.settings,
        }
    }

    #[must_use]
    pub fn with_compactor<C2>(self, compactor: C2) -> ConversationEngine<P, T, C2, S> {
        ConversationEngine {
            provider: self.provider,
            tools: self.tools,
            compactor,
            sink: self.sink,
            settings: self.settings,
        }
    }

    #[must_use]
    pub fn with_sink<S2>(self, sink: S2) -> ConversationEngine<P, T, C, S2> {
        ConversationEngine {
            provider: self.provider,
            tools: self.tools,
            compactor: self.compactor,
            sink,
            settings: self.settings,
        }
    }

    #[must_use]
    pub fn with_limits(mut self, limits: EngineLimits) -> Self {
        self.settings.limits = limits;
        self
    }

    #[must_use]
    pub fn with_middleware(mut self, middleware: Arc<dyn ConversationMiddleware>) -> Self {
        self.settings.middleware.push(middleware);
        self
    }

    #[must_use]
    pub fn with_compaction_settings(mut self, compaction: CompactionSettings) -> Self {
        self.settings.compaction = compaction;
        self
    }

    #[must_use]
    pub fn with_baseline(mut self, baseline: SessionStats) -> Self {
        self.settings.baseline = baseline;
        self
    }

    #[must_use]
    pub fn with_observer(mut self, observer: Arc<dyn EventObserver>) -> Self {
        self.settings.observer = observer;
        self
    }

    #[must_use]
    pub fn with_user_message_id(mut self, message_id: impl Into<String>) -> Self {
        self.settings.user_message_id = Some(message_id.into());
        self
    }

    #[must_use]
    pub fn with_user_attachments(mut self, attachments: Vec<PublicContentBlock>) -> Self {
        self.settings.user_attachments = attachments;
        self
    }

    #[must_use]
    pub fn with_user_input(
        mut self,
        input_text: Option<String>,
        user_display_content: Option<Value>,
    ) -> Self {
        self.settings.user_input_text = input_text;
        self.settings.user_display_content = user_display_content;
        self
    }

    #[must_use]
    pub fn with_injected_prompt(mut self) -> Self {
        self.settings.injected_prompt = true;
        self
    }

    #[must_use]
    pub fn with_invoked_skills(
        mut self,
        resolver: Arc<dyn crate::skills::InvokedSkillResolver>,
    ) -> Self {
        self.settings.invoked_skills = Some(resolver);
        self
    }

    #[must_use]
    pub fn with_request_census(mut self, context: crate::telemetry::TelemetryContext) -> Self {
        self.settings.request_census = Some(context);
        self
    }

    #[must_use]
    pub fn with_agent_profile(mut self, profile: impl Into<String>) -> Self {
        self.settings.agent_profile = profile.into();
        self
    }

    #[must_use]
    pub fn with_hooks(mut self, hooks: TurnHooks) -> Self {
        self.settings.hooks = Some(hooks);
        self
    }

    #[must_use]
    pub fn with_working_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.settings.working_directory = Some(directory.into());
        self
    }
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error(transparent)]
    Projection(#[from] ProjectionError),
    #[error(transparent)]
    Provider(ProviderError),
    #[error("compaction failed: {0}")]
    Compaction(String),
    #[error("persistence failed: {0}")]
    Persistence(String),
    #[error("event observation failed: {0}")]
    Observation(String),
    #[error("{0}")]
    ToolFailure(String),
}

impl TracedError for EngineError {
    fn error_type(&self) -> &'static str {
        "EngineError"
    }

    fn backend_failure(&self) -> Option<BackendFailure> {
        match self {
            Self::Provider(error) => error.backend_failure(),
            _ => None,
        }
    }
}

#[cfg(test)]
mod engine_tests;
