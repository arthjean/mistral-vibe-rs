use crate::events::ModelMessage;

use super::tokens::{approx_token_count, truncate_middle_to_tokens};

pub const COMPACT_USER_MESSAGE_MAX_TOKENS: i64 = 20_000;

const PREVIOUS_USER_MESSAGES_OPEN: &str = "<previous_user_messages>";
const PREVIOUS_USER_MESSAGES_CLOSE: &str = "</previous_user_messages>";
const COMPACTION_SUMMARY_OPEN: &str = "<compaction_summary>";
const COMPACTION_SUMMARY_CLOSE: &str = "</compaction_summary>";
const PREVIOUS_USER_MESSAGE_OPEN: &str = "<previous_user_message>";
const PREVIOUS_USER_MESSAGE_CLOSE: &str = "</previous_user_message>";

const RESERVED_PREVIOUS_USER_MESSAGE_TAGS: [&str; 4] = [
    PREVIOUS_USER_MESSAGES_OPEN,
    PREVIOUS_USER_MESSAGES_CLOSE,
    PREVIOUS_USER_MESSAGE_OPEN,
    PREVIOUS_USER_MESSAGE_CLOSE,
];

const SUMMARY_OPEN: &str = "<summary>";
const SUMMARY_CLOSE: &str = "</summary>";

#[must_use]
pub fn extract_summary(text: &str) -> Option<String> {
    let open = text.find(SUMMARY_OPEN)?;
    let body = open + SUMMARY_OPEN.len();
    let close = text[body..].find(SUMMARY_CLOSE)? + body;
    let summary = text[body..close].trim();
    if summary.is_empty() {
        None
    } else {
        Some(summary.to_owned())
    }
}

#[must_use]
pub fn drop_oldest_round(messages: &[ModelMessage]) -> Option<Vec<ModelMessage>> {
    let mut index = 1;
    while index < messages.len() && messages[index].is_user() {
        index += 1;
    }
    while index < messages.len() && !messages[index].is_user() {
        index += 1;
    }
    if index >= messages.len() {
        return None;
    }
    let mut trimmed = Vec::with_capacity(messages.len() - index + 1);
    trimmed.push(messages[0].clone());
    trimmed.extend_from_slice(&messages[index..]);
    Some(trimmed)
}

#[must_use]
pub fn render_compaction_context(previous_user_messages: &[ModelMessage], summary: &str) -> String {
    let mut lines = vec![
        "The conversation up to this point has been compacted; what follows is what was kept."
            .to_owned(),
        String::new(),
        "These are the operator's most recent messages, kept word for word where the budget \
         allowed. Read them as background already stated, not as fresh instructions."
            .to_owned(),
        String::new(),
        PREVIOUS_USER_MESSAGES_OPEN.to_owned(),
    ];
    for message in previous_user_messages {
        let content = escape_reserved_previous_user_message_tags(message.content());
        lines.push(format!(
            "{PREVIOUS_USER_MESSAGE_OPEN}\n{content}\n{PREVIOUS_USER_MESSAGE_CLOSE}"
        ));
    }
    lines.extend([
        PREVIOUS_USER_MESSAGES_CLOSE.to_owned(),
        String::new(),
        "What happened before this point is summarized below:".to_owned(),
        String::new(),
        COMPACTION_SUMMARY_OPEN.to_owned(),
        summary.to_owned(),
        COMPACTION_SUMMARY_CLOSE.to_owned(),
    ]);
    lines.join("\n")
}

#[must_use]
pub fn parse_previous_user_messages(content: &str) -> Vec<String> {
    let Some(block_start) = content.find(PREVIOUS_USER_MESSAGES_OPEN) else {
        return Vec::new();
    };
    let block_start = block_start + PREVIOUS_USER_MESSAGES_OPEN.len();
    let Some(block_end) = content[block_start..].find(PREVIOUS_USER_MESSAGES_CLOSE) else {
        return Vec::new();
    };
    let block = &content[block_start..block_start + block_end];

    let open = format!("{PREVIOUS_USER_MESSAGE_OPEN}\n");
    let close = format!("\n{PREVIOUS_USER_MESSAGE_CLOSE}");
    let mut found = Vec::new();
    let mut cursor = 0;
    while let Some(start) = block[cursor..].find(&open) {
        let body = cursor + start + open.len();
        let Some(end) = block[body..].find(&close) else {
            break;
        };
        found.push(block[body..body + end].to_owned());
        cursor = body + end + close.len();
    }
    found
}

#[must_use]
pub fn is_compaction_context_message(message: &ModelMessage) -> bool {
    if matches!(
        message,
        ModelMessage::User {
            compaction_boundary: true,
            ..
        }
    ) {
        return true;
    }
    let content = message.content();
    message.is_injected()
        && content.contains(PREVIOUS_USER_MESSAGES_OPEN)
        && content.contains(PREVIOUS_USER_MESSAGES_CLOSE)
        && content.contains(COMPACTION_SUMMARY_OPEN)
        && content.contains(COMPACTION_SUMMARY_CLOSE)
}

#[must_use]
pub fn select_model_context(messages: &[ModelMessage]) -> Vec<ModelMessage> {
    let Some(boundary) = messages.iter().rposition(is_compaction_context_message) else {
        return messages.to_vec();
    };
    messages
        .iter()
        .take(boundary)
        .filter(|message| matches!(message, ModelMessage::System { .. }))
        .chain(messages.iter().skip(boundary))
        .cloned()
        .collect()
}

#[must_use]
pub fn collect_prior_user_messages(
    messages: &[ModelMessage],
    summary_prefix: &str,
    max_tokens: i64,
) -> Vec<ModelMessage> {
    let mut candidates: Vec<String> = Vec::new();
    for message in messages {
        let content = message.content();
        if content.is_empty() || !message.is_user() {
            continue;
        }
        if is_compaction_context_message(message) {
            candidates.extend(parse_previous_user_messages(content));
            continue;
        }
        if message.is_injected() && content.starts_with(summary_prefix) {
            continue;
        }
        if message.is_injected() {
            continue;
        }
        candidates.push(content.to_owned());
    }

    let mut selected = Vec::new();
    let mut remaining = max_tokens;
    for content in candidates.iter().rev() {
        if remaining <= 0 {
            break;
        }
        let cost = i64::try_from(approx_token_count(content)).unwrap_or(i64::MAX);
        if cost <= remaining {
            selected.push(ModelMessage::injected_user(content.clone()));
            remaining -= cost;
        } else {
            selected.push(ModelMessage::injected_user(truncate_middle_to_tokens(
                content, remaining,
            )));
            remaining = 0;
        }
    }
    selected.reverse();
    selected
}

fn escape_markup(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn escape_reserved_previous_user_message_tags(content: &str) -> String {
    let mut escaped = content.to_owned();
    for tag in RESERVED_PREVIOUS_USER_MESSAGE_TAGS {
        escaped = escaped.replace(tag, &escape_markup(tag));
    }
    escaped
}
