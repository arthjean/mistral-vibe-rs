use std::fmt;
use std::path::Path;

use serde::de::{IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

mod call;
mod callback;
mod notice;
mod output;
mod readers;
mod remote;
mod result;

use call::{call_display, generic_call_summary, project_input};
pub use callback::{
    ApprovalDecision, CallbackDetail, CallbackOutput, QuestionChoice, UserAnswer, UserQuestion,
    UserQuestionRequest, UserQuestionResult,
};
pub use notice::{HookNotice, NoticeDetail};
pub use output::{has_output_model, project_output, shell_transcript};
pub use readers::tagged_text;
use readers::{enum_argument, string_argument};
pub use remote::{RemoteSettlement, RemoteToolKind, RemoteToolOrigin};
pub use result::persisted_effect_state;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolEffectKind {
    Tool,
    Shell,
    FileEdit,
    FileSearch,
    FileRead,
    Todo,
    FileWrite,
    UserQuestion,
    WebSearch,
    WebFetch,
    Skill,
    Subagent,
    Worktree,
    Process,
    Scratchpad,
}

impl ToolEffectKind {
    pub const ALL: [Self; 15] = [
        Self::Tool,
        Self::Shell,
        Self::FileEdit,
        Self::FileSearch,
        Self::FileRead,
        Self::Todo,
        Self::FileWrite,
        Self::UserQuestion,
        Self::WebSearch,
        Self::WebFetch,
        Self::Skill,
        Self::Subagent,
        Self::Worktree,
        Self::Process,
        Self::Scratchpad,
    ];

    #[must_use]
    pub fn from_tool_name(name: &str) -> Self {
        match name {
            "shell" | "bash" | "windows_shell" | "experimental_bash" | "git_bash"
            | "powershell" => Self::Shell,
            "edit" | "patch" => Self::FileEdit,
            "search" | "grep" => Self::FileSearch,
            "read" | "read_file" => Self::FileRead,
            "todo" => Self::Todo,
            "write" | "write_file" => Self::FileWrite,
            "ask_user_question" => Self::UserQuestion,
            "web_search" => Self::WebSearch,
            "web_fetch" => Self::WebFetch,
            "skill" => Self::Skill,
            "task" => Self::Subagent,
            _ => Self::Tool,
        }
    }

    #[must_use]
    pub fn status_text(self) -> &'static str {
        match self {
            Self::Tool => "Running tool",
            Self::Shell => "Running command",
            Self::FileEdit => "Editing files",
            Self::FileSearch => "Searching files",
            Self::FileRead => "Reading file",
            Self::Todo => "Managing todos",
            Self::FileWrite => "Writing file",
            Self::UserQuestion => "Waiting for user input",
            Self::WebSearch => "Searching the web",
            Self::WebFetch => "Fetching page",
            Self::Skill => "Loading skill",
            Self::Subagent => "Running subagent",
            Self::Worktree => "Creating worktree",
            Self::Process => "Running process",
            Self::Scratchpad => "Using the scratchpad",
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Shell => "shell",
            Self::FileEdit => "file_edit",
            Self::FileSearch => "file_search",
            Self::FileRead => "file_read",
            Self::Todo => "todo",
            Self::FileWrite => "file_write",
            Self::UserQuestion => "user_question",
            Self::WebSearch => "web_search",
            Self::WebFetch => "web_fetch",
            Self::Skill => "skill",
            Self::Subagent => "subagent",
            Self::Worktree => "worktree",
            Self::Process => "process",
            Self::Scratchpad => "scratchpad",
        }
    }

    fn verbs(self) -> (&'static str, &'static str) {
        match self {
            Self::Shell | Self::Subagent => ("Running", "Ran"),
            Self::FileRead => ("Reading", "Read"),
            Self::FileWrite => ("Creating", "Created"),
            Self::FileEdit => ("Editing", "Edited"),
            Self::FileSearch | Self::WebSearch => ("Searching", "Searched"),
            Self::UserQuestion => ("Asking", "Asked"),
            Self::WebFetch => ("Fetching", "Fetched"),
            Self::Skill => ("Loading", "Loaded"),
            Self::Worktree => ("Creating", "Created"),
            Self::Tool | Self::Todo | Self::Process | Self::Scratchpad => ("Running", "Ran"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoEffectStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Cancelled,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TodoEffectPriority {
    Low,
    #[default]
    Medium,
    High,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TodoEffectItem {
    pub id: String,
    pub content: String,
    #[serde(default)]
    pub status: TodoEffectStatus,
    #[serde(default)]
    pub priority: TodoEffectPriority,
}

impl TodoEffectItem {
    fn from_argument(value: &Value) -> Self {
        Self {
            id: string_argument(value, &["id"]),
            content: string_argument(value, &["content"]),
            status: enum_argument(value, "status"),
            priority: enum_argument(value, "priority"),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookScope {
    #[default]
    PostAgent,
    PreTool,
    PostTool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HookSeverity {
    Ok,
    Warning,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecisionType {
    Approve,
    ApproveForSession,
    ApprovePermanently,
    Deny,
    CancelTurn,
}

impl ApprovalDecisionType {
    pub const ALL: [Self; 5] = [
        Self::Approve,
        Self::ApproveForSession,
        Self::ApprovePermanently,
        Self::Deny,
        Self::CancelTurn,
    ];
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectCallDisplay {
    pub summary: String,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub suffix: String,
    #[serde(default)]
    pub verb: String,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub settled_verb: String,
    #[serde(default)]
    pub settled_message: Option<String>,
    pub status_text: String,
}

impl EffectCallDisplay {
    fn fill_defaults(&mut self) {
        if self.message.is_none() {
            self.message = Some(self.summary.clone());
        }
        if self.verb.is_empty() {
            self.verb = "Running".to_owned();
        }
        if self.settled_message.is_none() {
            self.settled_message = Some(self.summary.clone());
        }
        if self.settled_verb.is_empty() {
            self.settled_verb = "Ran".to_owned();
        }
    }

    #[must_use]
    pub fn subject(&self) -> &str {
        self.message
            .as_deref()
            .filter(|message| !message.is_empty())
            .unwrap_or(&self.summary)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectResultDisplay {
    pub success: bool,
    #[serde(default)]
    pub verb: String,
    pub message: String,
    #[serde(default)]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub approval_note: Option<String>,
    #[serde(default)]
    pub suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EffectDetail {
    pub tool_name: String,
    pub display: EffectCallDisplay,
    pub kind: ToolEffectKind,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub child_session_id: Option<String>,
    #[serde(skip)]
    pub remote: Option<RemoteToolOrigin>,
}

fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(_, item)| !item.is_null())
                .collect(),
        ),
        other => other,
    }
}

impl EffectDetail {
    #[must_use]
    pub fn presentation(&self) -> Value {
        json!({
            "kind": self.kind,
            "display": without_nulls(serde_json::to_value(&self.display).unwrap_or(Value::Null)),
        })
    }

    #[must_use]
    pub fn completed_display(
        &self,
        answered: &Value,
        emitted: &Value,
        working_directory: Option<&Path>,
    ) -> EffectResultDisplay {
        match &self.remote {
            Some(remote) => EffectResultDisplay::for_remote(
                remote,
                &self.display,
                &RemoteSettlement::answered(answered),
            ),
            None => EffectResultDisplay::completed_at(
                self.kind,
                &self.display,
                answered,
                emitted,
                working_directory,
            ),
        }
    }
}

#[must_use]
pub fn result_presentation(
    kind: ToolEffectKind,
    display: &EffectResultDisplay,
    projected: &Value,
) -> Value {
    let mut presentation = json!({
        "kind": kind,
        "display": without_nulls(serde_json::to_value(display).unwrap_or(Value::Null)),
    });
    if !projected.is_null()
        && let Some(object) = presentation.as_object_mut()
    {
        object.insert("projectedOutput".to_owned(), projected.clone());
    }
    presentation
}

impl Serialize for EffectDetail {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("toolName", &self.tool_name)?;
        map.serialize_entry("display", &self.display)?;
        map.serialize_entry("kind", &self.kind)?;
        map.serialize_entry("input", &self.input)?;
        if self.kind == ToolEffectKind::Subagent || self.child_session_id.is_some() {
            map.serialize_entry("childSessionId", &self.child_session_id)?;
        }
        if self.kind == ToolEffectKind::Subagent {
            map.serialize_entry("agentName", &None::<String>)?;
        }
        map.end()
    }
}

const EXIT_PLAN_MODE: &str = "exit_plan_mode";

const PLAN_REVIEW_STATUS: &str = "Awaiting the user's verdict";

fn plan_review_header(display: &mut EffectCallDisplay) {
    const REQUEST: &str = "leave plan mode";
    "The plan is ready for review".clone_into(&mut display.summary);
    "Requesting".clone_into(&mut display.verb);
    display.message = Some(REQUEST.to_owned());
    "Requested".clone_into(&mut display.settled_verb);
    display.settled_message = Some(REQUEST.to_owned());
    PLAN_REVIEW_STATUS.clone_into(&mut display.status_text);
}

impl EffectDetail {
    #[must_use]
    pub fn for_call(tool_name: &str, arguments: &Value) -> Self {
        Self::for_call_at(tool_name, arguments, None)
    }

    #[must_use]
    pub fn for_call_at(
        tool_name: &str,
        arguments: &Value,
        working_directory: Option<&Path>,
    ) -> Self {
        Self::for_decoded_call(tool_name, arguments, &[], None, working_directory)
            .reviewing_plan(arguments.is_object())
    }

    #[must_use]
    pub fn for_gated_call(
        tool_name: &str,
        arguments: &Value,
        remote: Option<&RemoteToolOrigin>,
        working_directory: Option<&Path>,
    ) -> Self {
        match remote {
            Some(remote) => {
                Self::for_decoded_call(tool_name, arguments, &[], Some(remote), working_directory)
            }
            None => Self::for_call_at(tool_name, arguments, working_directory),
        }
    }

    fn for_decoded_call(
        tool_name: &str,
        arguments: &Value,
        wire_order: &[String],
        remote: Option<&RemoteToolOrigin>,
        working_directory: Option<&Path>,
    ) -> Self {
        let kind = if remote.is_some() {
            ToolEffectKind::Tool
        } else {
            ToolEffectKind::from_tool_name(tool_name)
        };
        let display = call_display(
            kind,
            tool_name,
            arguments,
            remote,
            wire_order,
            working_directory,
        );
        Self {
            kind,
            tool_name: tool_name.to_owned(),
            display,
            input: project_input(kind, arguments),
            child_session_id: None,
            remote: remote.cloned(),
        }
    }

    #[must_use]
    pub fn announced(tool_name: &str, remote: Option<&RemoteToolOrigin>) -> Self {
        let kind = if remote.is_some() {
            ToolEffectKind::Tool
        } else {
            ToolEffectKind::from_tool_name(tool_name)
        };
        let mut display = EffectCallDisplay {
            summary: tool_name.to_owned(),
            status_text: remote.map_or_else(
                || kind.status_text().to_owned(),
                |remote| remote.status_text(tool_name),
            ),
            ..EffectCallDisplay::default()
        };
        if kind == ToolEffectKind::Subagent && remote.is_none() {
            display.summary = kind.status_text().to_owned();
            display.verb = "Running".to_owned();
            display.message = Some(kind.label().to_owned());
            display.settled_verb = "Ran".to_owned();
            display.settled_message = Some(kind.label().to_owned());
        }
        if remote.is_none() && tool_name == EXIT_PLAN_MODE {
            PLAN_REVIEW_STATUS.clone_into(&mut display.status_text);
        }
        display.fill_defaults();
        Self {
            kind,
            tool_name: tool_name.to_owned(),
            display,
            input: Value::Null,
            child_session_id: None,
            remote: remote.cloned(),
        }
    }

    #[must_use]
    pub fn unresolved(tool_name: &str) -> Self {
        Self {
            kind: ToolEffectKind::Tool,
            tool_name: tool_name.to_owned(),
            display: EffectCallDisplay {
                summary: tool_name.to_owned(),
                verb: "Running".to_owned(),
                message: Some(tool_name.to_owned()),
                settled_verb: "Ran".to_owned(),
                settled_message: Some(tool_name.to_owned()),
                status_text: format!("Running {tool_name}"),
                ..EffectCallDisplay::default()
            },
            input: Value::Null,
            child_session_id: None,
            remote: None,
        }
    }

    #[must_use]
    pub fn for_proxied_call(tool_name: &str, arguments: &str, remote: &RemoteToolOrigin) -> Self {
        Self::for_decoded_call(
            tool_name,
            &decode_arguments(arguments),
            &[],
            Some(remote),
            None,
        )
    }

    #[must_use]
    pub fn for_encoded_call(tool_name: &str, arguments: &str) -> Self {
        Self::for_encoded_call_at(tool_name, arguments, None)
    }

    #[must_use]
    pub fn for_encoded_call_at(
        tool_name: &str,
        arguments: &str,
        working_directory: Option<&Path>,
    ) -> Self {
        Self::for_decoded_call(
            tool_name,
            &decode_arguments(arguments),
            &wire_key_order(arguments),
            None,
            working_directory,
        )
        .reviewing_plan(
            serde_json::from_str::<Value>(arguments).is_ok_and(|value| value.is_object()),
        )
    }

    fn reviewing_plan(mut self, valid_arguments: bool) -> Self {
        if valid_arguments && self.remote.is_none() && self.tool_name == EXIT_PLAN_MODE {
            plan_review_header(&mut self.display);
        }
        self
    }
}

fn decode_arguments(arguments: &str) -> Value {
    serde_json::from_str(arguments).unwrap_or_else(|_| json!({}))
}

fn wire_key_order(arguments: &str) -> Vec<String> {
    serde_json::from_str::<KeyOrder>(arguments).map_or_else(|_| Vec::new(), |order| order.0)
}

struct KeyOrder(Vec<String>);

impl<'de> Deserialize<'de> for KeyOrder {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Keys;

        impl<'de> Visitor<'de> for Keys {
            type Value = Vec<String>;

            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A>(self, mut entries: A) -> Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut keys = Vec::new();
                while let Some(key) = entries.next_key::<String>()? {
                    entries.next_value::<IgnoredAny>()?;
                    keys.push(key);
                }
                Ok(keys)
            }
        }

        deserializer.deserialize_map(Keys).map(Self)
    }
}

impl EffectDetail {
    #[must_use]
    pub fn generic(tool_name: &str, arguments: Option<&str>) -> Self {
        let input = arguments.map_or(Value::Null, |raw| {
            serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_owned()))
        });
        let summary = if input.is_object() {
            generic_call_summary(
                tool_name,
                &input,
                &arguments.map(wire_key_order).unwrap_or_default(),
            )
        } else {
            tool_name.to_owned()
        };
        Self {
            kind: ToolEffectKind::Tool,
            tool_name: tool_name.to_owned(),
            display: EffectCallDisplay {
                summary: summary.clone(),
                verb: "Running".to_owned(),
                message: Some(summary.clone()),
                settled_verb: "Ran".to_owned(),
                settled_message: Some(summary),
                status_text: format!("Running {tool_name}"),
                ..EffectCallDisplay::default()
            },
            input,
            child_session_id: None,
            remote: None,
        }
    }
}

#[cfg(test)]
mod detail_tests;
