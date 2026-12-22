use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::engine::{ToolStreamItem, ToolStreamSink};
use crate::text::truncate_utf8;

pub mod document;
mod registry;
mod validate;

pub use registry::{RegistrationOutcome, ToolCondition, ToolRegistry};
pub(crate) use validate::validate_arguments;
pub use validate::{SchemaViolation, apply_defaults, coerce_and_validate};
use validate::{
    render_violations, validate_output_schema, validate_schema_object, validate_tool_name,
};

pub mod builtins;
pub mod config;
pub mod descriptions;
pub mod shell;

#[cfg(test)]
mod coercion_tests;

pub const DEFAULT_MAX_TOOL_OUTPUT_BYTES: usize = 1_048_576;
pub(crate) const MAX_TOOL_ERROR_BYTES: usize = 16_384;

pub type ToolHandlerFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ToolExecutionOutput, ToolError>> + Send + 'a>>;
pub type OwnedToolHandlerFuture =
    Pin<Box<dyn Future<Output = Result<ToolExecutionOutput, ToolError>> + Send + 'static>>;

#[derive(Clone)]
pub struct ToolOutputSink {
    stream: Option<ToolStreamSink>,
    streamed_bytes: Arc<AtomicU64>,
    max_output_bytes: usize,
}

impl ToolOutputSink {
    fn new(stream: Option<ToolStreamSink>, max_output_bytes: usize) -> Self {
        Self {
            stream,
            streamed_bytes: Arc::new(AtomicU64::new(0)),
            max_output_bytes,
        }
    }

    #[must_use]
    pub fn discard(max_output_bytes: usize) -> Self {
        Self::new(None, max_output_bytes)
    }

    pub fn emit(&self, chunk: impl Into<String>) -> Result<(), ToolError> {
        let chunk = chunk.into();
        let chunk_bytes = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        let mut previous = self.streamed_bytes.load(Ordering::Acquire);
        while let Err(current) = self.streamed_bytes.compare_exchange_weak(
            previous,
            previous.saturating_add(chunk_bytes),
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            previous = current;
        }
        let actual = previous.saturating_add(chunk_bytes);
        let limit = u64::try_from(self.max_output_bytes).unwrap_or(u64::MAX);
        if actual > limit {
            return Err(ToolError::OutputTooLarge {
                actual: usize::try_from(actual).unwrap_or(usize::MAX),
                limit: self.max_output_bytes,
            });
        }
        if let Some(stream) = &self.stream {
            stream(ToolStreamItem::Output(chunk)).map_err(ToolError::Execution)?;
        }
        Ok(())
    }

    pub fn link_child_session(&self, child_session_id: &str) -> Result<(), ToolError> {
        if let Some(stream) = &self.stream {
            stream(ToolStreamItem::ChildSession(child_session_id.to_owned()))
                .map_err(ToolError::Execution)?;
        }
        Ok(())
    }

    fn bytes(&self) -> usize {
        usize::try_from(self.streamed_bytes.load(Ordering::Acquire)).unwrap_or(usize::MAX)
    }

    #[must_use]
    pub fn remaining_bytes(&self) -> usize {
        self.max_output_bytes.saturating_sub(self.bytes())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolAvailability {
    Available,
    Disabled,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPresentationKind {
    Generic,
    Read,
    Search,
    Diff,
    Shell,
    Mcp,
    Connector,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSource {
    BuiltIn,
    Mcp,
    Connector,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    #[serde(default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub config: Value,
    #[serde(default)]
    pub state: Value,
    pub availability: ToolAvailability,
    pub presentation: ToolPresentationKind,
    pub source: ToolSource,
    #[serde(default)]
    pub selection_priority: i32,
}

impl ToolSpec {
    pub fn validate(&self) -> Result<(), ToolError> {
        validate_tool_name(&self.name)?;
        validate_schema_object(&self.input_schema, "input")?;
        if let Some(schema) = &self.output_schema {
            validate_output_schema(schema)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInvocation {
    pub call_id: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolExecutionOutput {
    pub typed_result: Value,
    #[serde(default)]
    pub projected_result: Value,
    pub model_text: String,
    #[serde(default)]
    pub display: Value,
    #[serde(default)]
    pub chunks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<ToolSkip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<ToolApproval>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_injection: Option<String>,
    #[serde(skip)]
    pub remote_result: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolApproval {
    pub decision: ToolVerdict,
    pub approval_type: ToolApprovalType,
    pub approval_source: ToolApprovalSource,
}

impl ToolApproval {
    #[must_use]
    pub fn declined() -> Self {
        Self {
            decision: ToolVerdict::Skip,
            approval_type: ToolApprovalType::Ask,
            approval_source: ToolApprovalSource::User,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolVerdict {
    Execute,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalType {
    Always,
    Never,
    Ask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolApprovalSource {
    Config,
    Smart,
    User,
    Bypass,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSkip {
    pub cancelled: bool,
}

impl ToolExecutionOutput {
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            typed_result: Value::String(text.clone()),
            projected_result: Value::Null,
            model_text: text,
            display: Value::Null,
            chunks: Vec::new(),
            skip: None,
            turn_failure: None,
            approval: None,
            failure: None,
            pending_injection: None,
            remote_result: None,
        }
    }

    #[must_use]
    pub fn new(model_text: impl Into<String>) -> Self {
        Self {
            typed_result: Value::Null,
            projected_result: Value::Null,
            model_text: model_text.into(),
            display: Value::Null,
            chunks: Vec::new(),
            skip: None,
            turn_failure: None,
            approval: None,
            failure: None,
            pending_injection: None,
            remote_result: None,
        }
    }

    #[must_use]
    pub fn displayed_as(mut self, display: Value) -> Self {
        self.display = display;
        self
    }

    #[must_use]
    pub fn typed(mut self, typed_result: Value) -> Self {
        self.typed_result = typed_result;
        self
    }

    #[must_use]
    pub fn projected(mut self, projected_result: Value) -> Self {
        self.projected_result = projected_result;
        self
    }

    #[must_use]
    pub fn from_remote(mut self, result: Value) -> Self {
        self.remote_result = Some(result);
        self
    }
}

tokio::task_local! {
    static CALL_PROGRESS: Arc<CallProgress>;
}

#[derive(Debug, Default)]
pub struct CallProgress {
    started: std::sync::atomic::AtomicBool,
    approval: std::sync::Mutex<Option<ToolApproval>>,
    awaiting_approval: std::sync::atomic::AtomicBool,
}

impl CallProgress {
    #[must_use]
    pub fn started(&self) -> bool {
        self.started.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[must_use]
    pub fn approval(&self) -> Option<ToolApproval> {
        *crate::sync::lock(&self.approval)
    }

    #[must_use]
    pub fn awaiting_approval(&self) -> bool {
        self.awaiting_approval
            .load(std::sync::atomic::Ordering::SeqCst)
    }
}

pub fn mark_awaiting_approval(waiting: bool) {
    let _ = CALL_PROGRESS.try_with(|progress| {
        progress
            .awaiting_approval
            .store(waiting, std::sync::atomic::Ordering::SeqCst);
    });
}

pub fn mark_call_started(approval: ToolApproval) {
    let _ = CALL_PROGRESS.try_with(|progress| {
        *crate::sync::lock(&progress.approval) = Some(approval);
        progress
            .started
            .store(true, std::sync::atomic::Ordering::SeqCst);
    });
}

tokio::task_local! {
    static GATED: ToolApproval;
}

pub async fn run_gated<F: std::future::Future>(approval: ToolApproval, future: F) -> F::Output {
    GATED.scope(approval, future).await
}

#[must_use]
pub fn gated_approval() -> Option<ToolApproval> {
    GATED.try_with(|approval| *approval).ok()
}

pub async fn track_call_start<F: std::future::Future>(
    progress: Arc<CallProgress>,
    future: F,
) -> F::Output {
    CALL_PROGRESS.scope(progress, future).await
}

pub type PermissionFuture<'a> = Pin<
    Box<
        dyn Future<Output = Result<crate::policy::PermissionOutcome, crate::policy::PolicyError>>
            + Send
            + 'a,
    >,
>;

pub trait ToolHandler: Send + Sync {
    fn invoke<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
        output: ToolOutputSink,
    ) -> ToolHandlerFuture<'a>;

    fn resolve_permission<'a>(
        &'a self,
        _invocation: &'a ToolInvocation,
    ) -> Option<PermissionFuture<'a>> {
        None
    }
}

impl<F> ToolHandler for F
where
    F: Fn(&ToolInvocation, ToolOutputSink) -> OwnedToolHandlerFuture + Send + Sync,
{
    fn invoke<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
        output: ToolOutputSink,
    ) -> ToolHandlerFuture<'a> {
        self(invocation, output)
    }
}

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("{source}")]
    Approved {
        approval: ToolApproval,
        source: Box<ToolError>,
    },
    #[error("{0}")]
    TurnFailed(String),
    #[error("invalid tool name `{0}`")]
    InvalidName(String),
    #[error("tool `{name}` is published by two sources: {existing}, {incoming}")]
    DuplicateName {
        name: String,
        existing: String,
        incoming: String,
    },
    #[error("tool `{0}` is unavailable")]
    Unavailable(String),
    #[error("tool `{0}` panicked during execution")]
    Panicked(String),
    #[error("invalid {kind} schema: {message}")]
    InvalidSchema { kind: &'static str, message: String },
    #[error("schema validation failed at {path}: {message}")]
    SchemaViolation { path: String, message: String },
    #[error("tool `{tool}` rejected the arguments: {}", render_violations(.violations))]
    InvalidArguments {
        tool: String,
        violations: Vec<SchemaViolation>,
    },
    #[error("invalid typed tool result: {0}")]
    InvalidResult(String),
    #[error("tool output is {actual} bytes, exceeding the {limit}-byte limit")]
    OutputTooLarge { actual: usize, limit: usize },
    #[error("{0}")]
    Execution(String),
}

impl ToolError {
    fn bounded(self) -> Self {
        match self {
            Self::Execution(message) => {
                Self::Execution(truncate_utf8(&message, MAX_TOOL_ERROR_BYTES).to_owned())
            }
            Self::InvalidResult(message) => {
                Self::InvalidResult(truncate_utf8(&message, MAX_TOOL_ERROR_BYTES).to_owned())
            }
            error => error,
        }
    }
}

#[cfg(test)]
mod tools_tests;
