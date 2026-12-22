use serde_json::{Map, Value, json};

use super::{PublicError, TokenUsage};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReasoningPart {
    pub text: Vec<String>,
    pub summary: Vec<String>,
    pub redacted: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolResult {
    Success {
        content: Vec<Value>,
        structured_content: Option<Value>,
        meta: Option<Map<String, Value>>,
    },
    Failure {
        content: Vec<Value>,
        code: String,
        message: String,
        details: Option<Value>,
        retryable: bool,
        meta: Option<Map<String, Value>>,
    },
}

impl ToolResult {
    #[must_use]
    pub fn failed(code: &str, message: impl Into<String>) -> Self {
        Self::Failure {
            content: Vec::new(),
            code: code.to_owned(),
            message: message.into(),
            details: None,
            retryable: false,
            meta: None,
        }
    }

    #[must_use]
    pub fn meta(&self) -> Option<&Map<String, Value>> {
        match self {
            Self::Success { meta, .. } | Self::Failure { meta, .. } => meta.as_ref(),
        }
    }

    pub fn meta_mut(&mut self) -> &mut Option<Map<String, Value>> {
        match self {
            Self::Success { meta, .. } | Self::Failure { meta, .. } => meta,
        }
    }

    #[must_use]
    pub fn content(&self) -> &[Value] {
        match self {
            Self::Success { content, .. } | Self::Failure { content, .. } => content,
        }
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        match self {
            Self::Success {
                content,
                structured_content,
                meta,
            } => {
                out.insert("type".into(), json!("success"));
                out.insert("content".into(), json!(content));
                if let Some(structured) = structured_content {
                    out.insert("structured_content".into(), structured.clone());
                }
                if let Some(meta) = meta {
                    out.insert("_meta".into(), Value::Object(meta.clone()));
                }
            }
            Self::Failure {
                content,
                code,
                message,
                details,
                retryable,
                meta,
            } => {
                out.insert("type".into(), json!("failure"));
                out.insert("content".into(), json!(content));
                if let Some(meta) = meta {
                    out.insert("_meta".into(), Value::Object(meta.clone()));
                }
                let mut error = Map::new();
                error.insert("code".into(), json!(code));
                error.insert("message".into(), json!(message));
                if let Some(details) = details {
                    error.insert("details".into(), details.clone());
                }
                error.insert("retryable".into(), json!(retryable));
                out.insert("error".into(), Value::Object(error));
            }
        }
        Value::Object(out)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Observation {
    TurnStarted {
        turn_id: String,
        content: Vec<Value>,
        injected: bool,
        queue_item_id: Option<String>,
        client_message_id: Option<String>,
        user_display_content: Option<Value>,
    },
    TurnSteeringReceived {
        turn_id: String,
        content: Vec<Value>,
        client_message_id: Option<String>,
        user_display_content: Option<Value>,
    },
    TurnSteered {
        turn_id: String,
        client_message_id: Option<String>,
    },
    AssistantMessageCommitted {
        turn_id: String,
        action_id: String,
        reasoning: Vec<ReasoningPart>,
        content: Vec<Value>,
        usage: Option<TokenUsage>,
    },
    ToolResultCommitted {
        turn_id: String,
        action_id: String,
        result: ToolResult,
    },
    ToolDiscoveryFinished {
        turn_id: String,
        call_id: String,
        mode: String,
        tool_count: u64,
        connector_notice_count: u64,
    },
    ContextCompacted {
        turn_id: Option<String>,
        compaction_id: String,
        trigger: String,
        attempt: u64,
        summary_len: usize,
        usage: Option<TokenUsage>,
    },
    ContextCompactionFailed {
        turn_id: Option<String>,
        compaction_id: String,
        trigger: String,
        attempt: u64,
        code: String,
        reason: Option<String>,
    },
    TurnCompleted {
        turn_id: String,
    },
    TurnInterrupted {
        turn_id: String,
        reason: Option<String>,
    },
    TurnFailed {
        turn_id: String,
        error: PublicError,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransitionTurn {
    Running(String),
    Failed(String),
    Settled,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolAction {
    pub action_id: String,
    pub turn_id: String,
    pub tool_name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompletionDelta {
    pub action_id: String,
    pub turn_id: String,
    pub text: String,
    pub reasoning: String,
    pub restart: bool,
}
