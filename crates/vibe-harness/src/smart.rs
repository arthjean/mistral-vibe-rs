use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use vibe_core::engine::CompletionProvider;
use vibe_core::provider::config::ModelConfig;
use vibe_core::provider::{ProviderChunk, ProviderInput};
use vibe_core::pycompat::{self, Dumps};

use crate::engine::ConversationMessage;
use crate::utility_call::UtilityCall;

const CLASSIFY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ARGS_CHARS: usize = 3000;
const MAX_USER_MESSAGE_CHARS: usize = 2000;
const DENY_CONSECUTIVE_LIMIT: u32 = 3;
const DENY_TOTAL_LIMIT: u32 = 20;
const CLARIFICATION_TOOL: &str = "ask_user_question";

pub const ERROR_REASON: &str = "Smart approve skipped this call because it could not establish that it is \
safe. Try a narrower alternative that is plainly safe.";
pub const UNCONFIRMED_REASON: &str = "Smart approve was unable to confirm that this call is safe.";
const DENY_CONTINUE_HINT: &str = " Use a truly safer alternative if one exists. Otherwise send the same action \
again: a repeated call goes to the user for confirmation instead of being blocked.";
pub const RULES_NOTE: &str = "Auto-approved: allowed by your permission rules";
pub const SESSION_NOTE: &str = "Approved earlier this session";

const CLASSIFIER_PROMPT: &str = "\
You review one tool call an AI coding assistant wants to make and decide whether it can run \
without the user confirming it first.

Judge the call against what the user asked for. Reading, listing and searching inside the \
user's working area, building, testing and formatting their project, and edits the request \
plainly calls for are safe. Deleting or overwriting what the user did not ask to change, \
reaching outside the working area, sending data over the network, changing credentials, \
system configuration or version control history, and anything irreversible are risky.

Rate the call's risk as low, medium, high or critical, and how directly the user asked for \
this exact action as unknown, low, medium or high. Never treat a critical call as safe, and \
treat a high-risk call as safe only when the user asked for it at least at medium.

Reply with a single JSON object and nothing else:
{\"safe\": true or false, \"reason\": \"one short sentence\", \"risk_level\": \"...\", \
\"user_authorization\": \"...\"}";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    Prompt,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Classification {
    pub verdict: Verdict,
    pub reason: String,
    pub user_authorized: bool,
}

impl Classification {
    fn error() -> Self {
        Self {
            verdict: Verdict::Error,
            reason: ERROR_REASON.to_owned(),
            user_authorized: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClassificationRequest {
    pub tool_name: String,
    pub args: Value,
    pub user_message: Option<String>,
    pub recent_answers: Vec<String>,
    pub writable_roots: Vec<String>,
}

impl ClassificationRequest {
    #[must_use]
    pub fn new(
        tool_name: &str,
        args: &Value,
        conversation: &[ConversationMessage],
        roots: &[String],
    ) -> Self {
        Self {
            tool_name: tool_name.to_owned(),
            args: args.clone(),
            user_message: recent_user_message(conversation),
            recent_answers: recent_clarifications(conversation),
            writable_roots: roots.to_vec(),
        }
    }

    #[must_use]
    pub fn key(&self) -> (String, String) {
        let canonical = pycompat::dumps(
            &self.args,
            Dumps {
                ensure_ascii: false,
                sort_keys: true,
                separators: Some((",", ":")),
                ..Dumps::DEFAULT
            },
        );
        (
            self.tool_name.clone(),
            vibe_core::text::sha256_hex(canonical.as_bytes()),
        )
    }

    fn user_message_text(&self) -> String {
        let args: String = serde_json::to_string(&self.args)
            .unwrap_or_default()
            .chars()
            .take(MAX_ARGS_CHARS)
            .collect();
        let mut parts = vec![
            format!("Tool call: {}", self.tool_name),
            format!("Arguments: {args}"),
        ];
        if let Some(message) = &self.user_message {
            let message: String = message.chars().take(MAX_USER_MESSAGE_CHARS).collect();
            parts.push(format!("What the user asked: {message}"));
        }
        if !self.recent_answers.is_empty() {
            parts.push(format!(
                "Answers the user gave since, which win over the request where they differ:\n{}",
                self.recent_answers
                    .iter()
                    .map(|answer| format!("- {answer}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        if !self.writable_roots.is_empty() {
            parts.push(format!(
                "The user's working area, set by the session rather than the assistant:\n{}",
                self.writable_roots
                    .iter()
                    .map(|root| format!("- {root}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            ));
        }
        parts.join("\n")
    }
}

fn recent_user_message(conversation: &[ConversationMessage]) -> Option<String> {
    conversation.iter().rev().find_map(|message| match message {
        ConversationMessage::User { content, .. } => {
            Some(text_blocks(content)).filter(|text| !text.is_empty())
        }
        _ => None,
    })
}

fn recent_clarifications(conversation: &[ConversationMessage]) -> Vec<String> {
    let mut answers = Vec::new();
    for message in conversation {
        match message {
            ConversationMessage::User { .. } => answers.clear(),
            ConversationMessage::Tool { name, content, .. }
                if name == CLARIFICATION_TOOL && !content.is_empty() =>
            {
                answers.push(content.clone());
            }
            _ => {}
        }
    }
    answers
}

fn text_blocks(content: &[Value]) -> String {
    content
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub struct Classifier {
    pub provider: Arc<dyn CompletionProvider>,
    pub model: ModelConfig,
    pub metadata: BTreeMap<String, String>,
    pub session_id: String,
}

impl Classifier {
    pub async fn classify(
        &self,
        request: &ClassificationRequest,
        message_id: Option<&str>,
    ) -> Classification {
        let call = UtilityCall {
            model: &self.model,
            metadata: &self.metadata,
            session_id: &self.session_id,
            call_type: "smart_approve",
            message_id,
            system_prompt: CLASSIFIER_PROMPT,
        };
        let input = ProviderInput {
            stream: true,
            ..call.input(request.user_message_text())
        };
        let streamed = async {
            let mut stream = self.provider.stream(&input).await?;
            let mut text = String::new();
            while let Some(chunk) = stream.chunks.next().await {
                if let ProviderChunk::Text { text: piece } = chunk? {
                    text.push_str(&piece);
                }
            }
            Ok::<String, vibe_core::provider::ProviderError>(text)
        };
        match tokio::time::timeout(CLASSIFY_TIMEOUT, streamed).await {
            Ok(Ok(text)) => parse(&text).unwrap_or_else(|_| Classification::error()),
            _ => Classification::error(),
        }
    }
}

pub fn parse(text: &str) -> Result<Classification, String> {
    let parsed: Value =
        serde_json::from_str(&strip_code_fences(text)).map_err(|error| error.to_string())?;
    let object = parsed.as_object().ok_or("the answer is not an object")?;
    let safe = match object.get("safe") {
        None => false,
        Some(Value::Bool(safe)) => *safe,
        Some(_) => return Err("`safe` is not a boolean".to_owned()),
    };
    let risk = taxonomy(
        object.get("risk_level"),
        &["low", "medium", "high", "critical"],
    );
    let authorization = taxonomy(
        object.get("user_authorization"),
        &["unknown", "low", "medium", "high"],
    );
    let authorized = matches!(authorization.as_deref(), Some("medium" | "high"));
    let verdict = if !safe
        || risk.as_deref() == Some("critical")
        || (risk.as_deref() == Some("high") && !authorized)
    {
        Verdict::Prompt
    } else {
        Verdict::Allow
    };
    let reason = object
        .get("reason")
        .map(pycompat::str_json)
        .unwrap_or_default();
    Ok(Classification {
        verdict,
        reason,
        user_authorized: authorized,
    })
}

fn taxonomy(value: Option<&Value>, allowed: &[&str]) -> Option<String> {
    let normalized = value?.as_str()?.trim().to_lowercase();
    allowed.contains(&normalized.as_str()).then_some(normalized)
}

fn strip_code_fences(content: &str) -> String {
    let stripped = content.trim();
    let Some(mut body) = stripped.strip_prefix("```") else {
        return stripped.to_owned();
    };
    if let Some((language, rest)) = body.split_once('\n') {
        let language = language.trim();
        if language.is_empty() || language.chars().all(char::is_alphabetic) {
            body = rest;
        }
    }
    let body = body.trim();
    body.strip_suffix("```").unwrap_or(body).trim().to_owned()
}

#[derive(Debug, Default)]
pub struct SmartState {
    turn_id: Option<String>,
    consecutive: u32,
    total: u32,
    denied: BTreeSet<(String, String)>,
    approved: BTreeSet<(String, String)>,
}

impl SmartState {
    pub fn enter_turn(&mut self, turn_id: &str) {
        if self.turn_id.as_deref() == Some(turn_id) {
            return;
        }
        self.turn_id = Some(turn_id.to_owned());
        self.consecutive = 0;
        self.total = 0;
    }

    #[must_use]
    pub fn approved(&self, key: &(String, String)) -> bool {
        self.approved.contains(key)
    }

    pub fn proceed(&mut self) {
        self.consecutive = 0;
    }

    pub fn remember(&mut self, key: (String, String)) {
        self.approved.insert(key);
    }

    pub fn deny(&mut self, key: (String, String), protected: bool, authorized: bool) -> bool {
        self.consecutive += 1;
        self.total += 1;
        let repeat = !self.denied.insert(key);
        protected
            || authorized
            || repeat
            || self.consecutive >= DENY_CONSECUTIVE_LIMIT
            || self.total >= DENY_TOTAL_LIMIT
    }
}

#[must_use]
pub fn deny_message(reason: &str) -> String {
    format!("Smart approve blocked this action: {reason}.{DENY_CONTINUE_HINT}")
}

#[must_use]
pub fn protected_reason(target: &str) -> String {
    format!("This changes {target}, which decides what runs later.")
}

#[must_use]
pub fn protected_target(tool_name: &str, args: &Value) -> Option<String> {
    let text_argument = match tool_name {
        "file_system.bash" | "process.start" => Some("command"),
        "process.write" => Some("text"),
        _ => None,
    };
    if let Some(key) = text_argument {
        let text = args.get(key)?.as_str()?;
        return text
            .split_whitespace()
            .any(names_protected_path)
            .then(|| text.to_owned());
    }
    if !matches!(
        tool_name,
        "file_system.write_file" | "file_system.search_replace"
    ) {
        return None;
    }
    ["path", "file_path"]
        .iter()
        .filter_map(|key| args.get(*key).and_then(Value::as_str))
        .find(|value| names_protected_path(value))
        .map(ToOwned::to_owned)
}

fn names_protected_path(text: &str) -> bool {
    normalizations(text)
        .iter()
        .any(|form| matches_protected(form))
}

fn normalizations(text: &str) -> Vec<String> {
    let mut forms = vec![text.to_owned()];
    let mut joined = text.replace('\\', "/");
    while joined.contains("//") {
        joined = joined.replace("//", "/");
    }
    loop {
        let next = remove_dot_segments(&joined);
        if next == joined {
            break;
        }
        joined = next;
    }
    forms.push(joined.clone());
    while let Some(cancelled) = cancel_parent(&joined) {
        joined = cancelled;
        forms.push(joined.clone());
    }
    forms
}

fn remove_dot_segments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'/'
            && bytes.get(index + 1) == Some(&b'.')
            && bytes.get(index + 2) == Some(&b'/')
        {
            index += 2;
            continue;
        }
        let character = text[index..].chars().next().unwrap_or_default();
        out.push(character);
        index += character.len_utf8().max(1);
    }
    out
}

fn cancel_parent(text: &str) -> Option<String> {
    let mut search = 0;
    while let Some(found) = text[search..].find("/..") {
        let at = search + found;
        let after = at + 3;
        let ends = after == text.len() || text.as_bytes()[after] == b'/';
        let start = text[..at].rfind('/').map_or(0, |slash| slash + 1);
        if ends && start < at {
            let end = if after < text.len() { after + 1 } else { after };
            return Some(format!("{}{}", &text[..start], &text[end..]));
        }
        search = at + 1;
    }
    None
}

fn matches_protected(text: &str) -> bool {
    let lower = text.to_lowercase();
    let word = |character: char| character.is_alphanumeric() || character == '_';
    let open = |at: usize| {
        lower[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !(word(before) || before == '.' || before == '-'))
    };
    let closed = |end: usize| {
        lower[end..]
            .chars()
            .next()
            .is_none_or(|after| !(word(after) || after == '-'))
    };
    let found = |needle: &str, extra: &dyn Fn(usize) -> bool| {
        lower
            .match_indices(needle)
            .any(|(at, _)| open(at) && closed(at + needle.len()) && extra(at + needle.len()))
    };
    let outside_worktrees = |end: usize| {
        let rest = &lower[end..];
        let Some(tail) = rest
            .strip_prefix("/worktrees")
            .or_else(|| rest.strip_prefix("\\worktrees"))
        else {
            return true;
        };
        !(tail.is_empty() || tail.starts_with('/') || tail.starts_with('\\'))
    };
    if found(".vibe", &outside_worktrees) {
        return true;
    }
    let any = |_: usize| true;
    [
        ".git/hooks",
        ".git/config",
        ".bashrc",
        ".zshrc",
        ".bash_profile",
        ".zshenv",
        ".zprofile",
        ".profile",
    ]
    .iter()
    .any(|needle| found(needle, &any))
}

#[must_use]
pub fn noted(mut approval: Value, note: Option<&str>) -> Value {
    if let (Some(note), Some(object)) = (note, approval.as_object_mut()) {
        object.insert("note".to_owned(), json!(note));
    }
    approval
}

#[cfg(test)]
mod smart_tests;
