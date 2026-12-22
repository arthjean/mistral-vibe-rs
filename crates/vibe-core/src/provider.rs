use std::collections::BTreeMap;
use std::pin::Pin;

use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::events::{ModelMessage, ModelToolCall};
use crate::llm::error::CallFailure;

pub mod config;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInput {
    #[serde(skip)]
    pub turn_id: Option<String>,
    #[serde(skip)]
    pub session_id: Option<String>,
    #[serde(skip)]
    pub model_override: Option<String>,
    #[serde(skip)]
    pub model: Option<config::ModelConfig>,
    pub messages: Vec<ModelMessage>,
    #[serde(default = "default_streaming")]
    pub stream: bool,
    #[serde(default)]
    pub images: Vec<ImageInput>,
    #[serde(default)]
    pub tools: Vec<ToolDefinition>,
    #[serde(default)]
    pub tool_choice: Option<ToolChoice>,
    #[serde(default)]
    pub thinking: bool,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub limits: RequestLimits,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    #[serde(skip)]
    pub dialect: RequestDialect,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RequestDialect {
    #[default]
    Legacy,
    Unified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInput {
    pub media_type: String,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolChoice {
    Auto,
    None,
    Required,
    Tool { name: String },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestLimits {
    #[serde(default)]
    pub max_tokens: Option<u32>,
    #[serde(default)]
    pub temperature_millis: Option<u16>,
}

const fn default_streaming() -> bool {
    true
}

pub type ProviderChunkStream<'a> =
    Pin<Box<dyn Stream<Item = Result<ProviderChunk, ProviderError>> + Send + 'a>>;

pub struct ProviderStream<'a> {
    pub correlation_id: Option<String>,
    pub chunks: ProviderChunkStream<'a>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderChunk {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    ReasoningPayload {
        payload: Map<String, Value>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    Usage {
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default, skip_serializing_if = "is_zero")]
        cached_tokens: u64,
    },
    Refusal {
        message: String,
    },
    Stop {
        reason: String,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cached_tokens: u64,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_zero(value: &u64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCallDescriptor {
    pub provider_name: String,
    pub api_style: String,
    pub endpoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistantMessage {
    pub text: String,
    #[serde(default)]
    pub reasoning: Option<String>,
    #[serde(default)]
    pub reasoning_payloads: Vec<Map<String, Value>>,
    #[serde(default)]
    pub tool_calls: Vec<ModelToolCall>,
    pub usage: Usage,
    #[serde(default)]
    pub refusal: Option<String>,
    pub stop_reason: String,
    #[serde(default)]
    pub correlation_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallError {
    pub failure: CallFailure,
    pub appended: Option<AssistantMessage>,
}

#[derive(Debug, Error, PartialEq)]
pub enum ProviderError {
    #[error("{}", .0.failure)]
    Call(Box<CallError>),
    #[error("invalid provider request: {0}")]
    InvalidRequest(String),
    #[error("provider context window is full")]
    ContextOverflow,
    #[error("provider returned HTTP {status}")]
    HttpStatus { status: u16 },
    #[error("malformed provider stream: {0}")]
    MalformedStream(String),
    #[error("provider response omitted final usage")]
    MissingUsage,
    #[error("provider response was refused: {0}")]
    Refusal(String),
}

impl ProviderError {
    #[must_use]
    pub fn is_context_overflow(&self) -> bool {
        match self {
            Self::ContextOverflow => true,
            Self::Call(call) => matches!(call.failure, CallFailure::ContextTooLong { .. }),
            _ => false,
        }
    }

    #[must_use]
    pub fn is_refusal(&self) -> bool {
        match self {
            Self::Refusal(_) => true,
            Self::Call(call) => matches!(call.failure, CallFailure::Refusal { .. }),
            _ => false,
        }
    }

    #[must_use]
    pub fn is_response_too_long(&self) -> bool {
        matches!(self, Self::Call(call) if matches!(call.failure, CallFailure::ResponseTooLong { .. }))
    }

    #[must_use]
    pub fn call_failure(&self) -> Option<&CallFailure> {
        match self {
            Self::Call(call) => Some(&call.failure),
            _ => None,
        }
    }
}

impl crate::tracing::TracedError for ProviderError {
    fn error_type(&self) -> &'static str {
        "ProviderError"
    }

    fn backend_failure(&self) -> Option<crate::tracing::BackendFailure> {
        match self {
            Self::Call(call) => {
                call.failure
                    .backend_error()
                    .map(|error| crate::tracing::BackendFailure {
                        provider: Some(error.provider.clone()),
                        status: error.status.map(i64::from),
                    })
            }
            Self::HttpStatus { status } => Some(crate::tracing::BackendFailure {
                provider: None,
                status: Some(i64::from(*status)),
            }),
            Self::ContextOverflow => Some(crate::tracing::BackendFailure {
                provider: None,
                status: Some(413),
            }),
            _ => None,
        }
    }
}

pub(crate) fn aggregate_provider_chunks(
    chunks: Vec<ProviderChunk>,
    correlation_id: Option<String>,
) -> Result<AssistantMessage, ProviderError> {
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut reasoning_payloads = Vec::new();
    let mut tool_calls = Vec::<ModelToolCall>::new();
    let mut usage: Option<Usage> = None;
    let mut refusal = None;
    let mut stop_reason = None;
    for chunk in chunks {
        match chunk {
            ProviderChunk::Text { text: delta } => text.push_str(&delta),
            ProviderChunk::Reasoning { text: delta } => reasoning.push_str(&delta),
            ProviderChunk::ReasoningPayload { payload } => reasoning_payloads.push(payload),
            ProviderChunk::ToolCall {
                id,
                name,
                arguments,
            } => {
                if let Some(existing) = tool_calls.iter_mut().find(|call| call.id == id) {
                    if !name.is_empty() {
                        existing.name = name;
                    }
                    existing.arguments.push_str(&arguments);
                } else {
                    tool_calls.push(ModelToolCall {
                        id,
                        name,
                        arguments,
                        presentation: None,
                    });
                }
            }
            ProviderChunk::Usage {
                input_tokens,
                output_tokens,
                cached_tokens,
            } => match &mut usage {
                Some(usage) => {
                    if input_tokens > 0 {
                        usage.input_tokens = input_tokens;
                    }
                    if output_tokens > 0 {
                        usage.output_tokens = output_tokens;
                    }
                    if cached_tokens > 0 {
                        usage.cached_tokens = cached_tokens;
                    }
                }
                None => {
                    usage = Some(Usage {
                        input_tokens,
                        output_tokens,
                        cached_tokens,
                    });
                }
            },
            ProviderChunk::Refusal { message } => refusal = Some(message),
            ProviderChunk::Stop { reason } => stop_reason = Some(reason),
        }
    }
    let usage = usage.ok_or(ProviderError::MissingUsage)?;
    if let Some(message) = &refusal {
        return Err(ProviderError::Refusal(message.clone()));
    }
    let stop_reason = stop_reason.ok_or_else(|| {
        ProviderError::MalformedStream("provider response omitted stop state".to_owned())
    })?;
    Ok(AssistantMessage {
        text,
        reasoning: (!reasoning.is_empty()).then_some(reasoning),
        reasoning_payloads,
        tool_calls,
        usage,
        refusal,
        stop_reason,
        correlation_id,
    })
}
