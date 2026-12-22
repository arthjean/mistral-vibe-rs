use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::events::detail::HookScope;
pub use crate::events::detail::HookSeverity;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookType {
    PostAgent,
    PreTool,
    PostTool,
}

impl HookType {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PostAgent => "post_agent",
            Self::PreTool => "pre_tool",
            Self::PostTool => "post_tool",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "post_agent" => Some(Self::PostAgent),
            "pre_tool" => Some(Self::PreTool),
            "post_tool" => Some(Self::PostTool),
            _ => None,
        }
    }
}

impl From<HookType> for HookScope {
    fn from(value: HookType) -> Self {
        match value {
            HookType::PostAgent => Self::PostAgent,
            HookType::PreTool => Self::PreTool,
            HookType::PostTool => Self::PostTool,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookProtocol {
    Vibe,
    ClaudeCode,
    KimiCode,
}

impl HookProtocol {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Vibe => "vibe",
            Self::ClaudeCode => "claude_code",
            Self::KimiCode => "kimi_code",
        }
    }
}

pub const DEFAULT_HOOK_TIMEOUT: f64 = 60.0;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct HookConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub hook_type: HookType,
    pub command: String,
    #[serde(rename = "match")]
    pub matcher: Option<String>,
    pub timeout: f64,
    pub strict: bool,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookConfigIssue {
    pub file: PathBuf,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HookConfigResult {
    pub hooks: Vec<HookConfig>,
    pub issues: Vec<HookConfigIssue>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookSessionContext {
    pub session_id: String,
    pub transcript_path: String,
    pub cwd: String,
    pub parent_session_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Success,
    Failure,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub enum HookInvocation {
    PostAgent {
        context: HookSessionContext,
    },
    PreTool {
        context: HookSessionContext,
        tool_name: String,
        tool_call_id: String,
        tool_input: Value,
    },
    PostTool {
        context: HookSessionContext,
        tool_name: String,
        tool_call_id: String,
        tool_input: Value,
        tool_status: ToolStatus,
        tool_output: Option<Value>,
        tool_output_text: String,
        tool_error: Option<String>,
        duration_ms: f64,
    },
}

impl HookInvocation {
    #[must_use]
    pub const fn hook_type(&self) -> HookType {
        match self {
            Self::PostAgent { .. } => HookType::PostAgent,
            Self::PreTool { .. } => HookType::PreTool,
            Self::PostTool { .. } => HookType::PostTool,
        }
    }

    #[must_use]
    pub fn tool_name(&self) -> Option<&str> {
        match self {
            Self::PostAgent { .. } => None,
            Self::PreTool { tool_name, .. } | Self::PostTool { tool_name, .. } => Some(tool_name),
        }
    }

    #[must_use]
    pub fn tool_call_id(&self) -> Option<&str> {
        match self {
            Self::PostAgent { .. } => None,
            Self::PreTool { tool_call_id, .. } | Self::PostTool { tool_call_id, .. } => {
                Some(tool_call_id)
            }
        }
    }

    pub fn to_json(&self) -> serde_json::Result<Vec<u8>> {
        match self {
            Self::PostAgent { context } => serde_json::to_vec(&PostAgentWire {
                session_id: &context.session_id,
                transcript_path: &context.transcript_path,
                cwd: &context.cwd,
                parent_session_id: context.parent_session_id.as_deref(),
                hook_event_name: HookType::PostAgent.label(),
            }),
            Self::PreTool {
                context,
                tool_name,
                tool_call_id,
                tool_input,
            } => serde_json::to_vec(&PreToolWire {
                session_id: &context.session_id,
                transcript_path: &context.transcript_path,
                cwd: &context.cwd,
                parent_session_id: context.parent_session_id.as_deref(),
                hook_event_name: HookType::PreTool.label(),
                tool_name,
                tool_call_id,
                tool_input,
            }),
            Self::PostTool {
                context,
                tool_name,
                tool_call_id,
                tool_input,
                tool_status,
                tool_output,
                tool_output_text,
                tool_error,
                duration_ms,
            } => serde_json::to_vec(&PostToolWire {
                session_id: &context.session_id,
                transcript_path: &context.transcript_path,
                cwd: &context.cwd,
                parent_session_id: context.parent_session_id.as_deref(),
                hook_event_name: HookType::PostTool.label(),
                tool_name,
                tool_call_id,
                tool_input,
                tool_status: *tool_status,
                tool_output: tool_output.as_ref(),
                tool_output_text,
                tool_error: tool_error.as_deref(),
                duration_ms: *duration_ms,
            }),
        }
    }
}

#[derive(Serialize)]
struct PostAgentWire<'a> {
    session_id: &'a str,
    transcript_path: &'a str,
    cwd: &'a str,
    parent_session_id: Option<&'a str>,
    hook_event_name: &'static str,
}

#[derive(Serialize)]
struct PreToolWire<'a> {
    session_id: &'a str,
    transcript_path: &'a str,
    cwd: &'a str,
    parent_session_id: Option<&'a str>,
    hook_event_name: &'static str,
    tool_name: &'a str,
    tool_call_id: &'a str,
    tool_input: &'a Value,
}

#[derive(Serialize)]
struct PostToolWire<'a> {
    session_id: &'a str,
    transcript_path: &'a str,
    cwd: &'a str,
    parent_session_id: Option<&'a str>,
    hook_event_name: &'static str,
    tool_name: &'a str,
    tool_call_id: &'a str,
    tool_input: &'a Value,
    tool_status: ToolStatus,
    tool_output: Option<&'a Value>,
    tool_output_text: &'a str,
    tool_error: Option<&'a str>,
    duration_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookExecutionResult {
    pub hook_name: String,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub timed_out: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum HookEvent {
    RunStarted {
        scope: HookType,
        tool_name: Option<String>,
        tool_call_id: Option<String>,
    },
    RunCompleted {
        scope: HookType,
        tool_call_id: Option<String>,
    },
    Started {
        hook_name: String,
        scope: HookType,
        tool_call_id: Option<String>,
    },
    Completed {
        hook_name: String,
        status: HookSeverity,
        content: Option<String>,
        scope: HookType,
        tool_call_id: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum HookYield {
    Event(HookEvent),
    UserMessage(String),
    ToolDenial {
        hook_name: String,
        content: String,
    },
    ToolInputRewrite {
        hook_name: String,
        tool_input: Value,
    },
    TextReplacement(String),
}
