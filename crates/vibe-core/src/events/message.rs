use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::PublicContentBlock;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualShellRecord {
    pub operation_id: String,
    pub command: String,
    pub cwd: String,
    #[serde(default)]
    pub stdout: String,
    #[serde(default)]
    pub stderr: String,
    #[serde(default)]
    pub output_text: String,
    pub exit_code: i64,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default = "zero_duration")]
    pub duration_ms: serde_json::Number,
    pub created_at: u64,
}

fn zero_duration() -> serde_json::Number {
    serde_json::Number::from(0)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "snake_case")]
pub enum ModelMessage {
    System {
        content: String,
    },
    User {
        content: String,
        #[serde(default)]
        injected: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<PublicContentBlock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_display_content: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_text: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        manual_shell: Option<Box<ManualShellRecord>>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        compaction_boundary: bool,
    },
    Assistant {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reasoning_message_id: Option<String>,
        content: String,
        #[serde(default)]
        reasoning: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        reasoning_payloads: Vec<serde_json::Map<String, Value>>,
        #[serde(default)]
        tool_calls: Vec<ModelToolCall>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        keeps_empty_content: bool,
    },
    Tool {
        call_id: String,
        content: String,
        is_error: bool,
        #[serde(default)]
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Box<PersistedToolResult>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedToolResult {
    pub output: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<serde_json::Number>,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<Value>,
}

impl ModelMessage {
    #[must_use]
    pub fn user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
            injected: false,
            message_id: None,
            attachments: Vec::new(),
            manual_shell: None,
            compaction_boundary: false,
            input_text: None,
            user_display_content: None,
        }
    }

    #[must_use]
    pub fn injected_user(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
            injected: true,
            message_id: None,
            attachments: Vec::new(),
            manual_shell: None,
            compaction_boundary: false,
            input_text: None,
            user_display_content: None,
        }
    }

    #[must_use]
    pub fn compaction_envelope(content: impl Into<String>) -> Self {
        Self::User {
            content: content.into(),
            injected: true,
            message_id: None,
            attachments: Vec::new(),
            manual_shell: None,
            compaction_boundary: true,
            input_text: None,
            user_display_content: None,
        }
    }

    #[must_use]
    pub fn tool(
        call_id: impl Into<String>,
        name: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::Tool {
            call_id: call_id.into(),
            content: content.into(),
            is_error,
            name: name.into(),
            result: None,
        }
    }

    pub fn ensure_identity(&mut self) {
        match self {
            Self::User { message_id, .. } | Self::Assistant { message_id, .. }
                if message_id.is_none() =>
            {
                *message_id = Some(crate::session_id::uuid_v4());
            }
            _ => {}
        }
    }

    #[must_use]
    pub fn content(&self) -> &str {
        match self {
            Self::System { content }
            | Self::User { content, .. }
            | Self::Assistant { content, .. }
            | Self::Tool { content, .. } => content,
        }
    }

    #[must_use]
    pub fn is_user(&self) -> bool {
        matches!(self, Self::User { .. })
    }

    #[must_use]
    pub fn is_injected(&self) -> bool {
        matches!(self, Self::User { injected: true, .. })
    }
}

pub const NO_RESPONSE_TOOL_RESULT: &str =
    "<user_cancellation>The tool call was interrupted before it answered</user_cancellation>";

pub fn fill_missing_tool_responses(messages: &mut Vec<ModelMessage>) {
    if messages.len() < 2 {
        return;
    }
    let mut index = 0;
    while index < messages.len() {
        let calls = match &messages[index] {
            ModelMessage::Assistant { tool_calls, .. } if !tool_calls.is_empty() => {
                tool_calls.clone()
            }
            _ => {
                index += 1;
                continue;
            }
        };
        let mut answered = std::collections::BTreeSet::new();
        let mut next = index + 1;
        while let Some(ModelMessage::Tool { call_id, .. }) = messages.get(next) {
            answered.insert(call_id.clone());
            next += 1;
        }
        if answered.len() < calls.len() {
            let missing = calls.iter().filter(|call| !answered.contains(&call.id));
            for (insertion, call) in (next..).zip(missing) {
                messages.insert(
                    insertion,
                    ModelMessage::tool(&call.id, &call.name, NO_RESPONSE_TOOL_RESULT, true),
                );
            }
        }
        index += 1 + calls.len();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<Value>,
}

impl ModelToolCall {
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        arguments: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            arguments: arguments.into(),
            presentation: None,
        }
    }
}
