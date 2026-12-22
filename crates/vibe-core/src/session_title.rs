use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;

use crate::events::ModelMessage;
use crate::llm::BackendContext;
use crate::llm::utility::{self, Attribution, UtilityRequest, UtilitySelection};
use crate::observability::{self, LogLevel};
use crate::prompt::library::UtilityPrompt;
use crate::provider::config::UtilityFeature;
use crate::pycompat;

pub const REFRESH_EVERY_STEPS: u64 = 6;
pub const CAPPED_MAX_GENERATIONS: u64 = 2;
pub const INITIAL_MAX_STEPS: u64 = 3;
const MAX_TRANSCRIPT_CHARS: usize = 6_000;
const HEAD_TRANSCRIPT_CHARS: usize = 1_500;
const MAX_MESSAGE_CHARS: usize = 2_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(6);
const RETRY_BUDGET: Duration = Duration::from_secs(10);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_TOKENS: u64 = 96;
const MAX_TITLE_CHARS: usize = 72;
const GENERIC_TITLES: [&str; 3] = ["new session", "untitled session", "untitled"];
const ELISION: &str = "\n\n[…]\n\n";
const WRAPPING_QUOTES: &[char] = &['"', '\'', '`', '“', '”', '‘', '’'];

pub const DISABLE_ENVIRONMENT: &str = "VIBE_TEST_DISABLE_AUTO_TITLE";

static WHITESPACE: LazyLock<Regex> = LazyLock::new(|| {
    #[allow(clippy::expect_used)]
    Regex::new(r"\s+").expect("the whitespace pattern compiles")
});

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TitleCadence {
    step_index: u64,
    last_generation_index: u64,
    compacted_since_generation: bool,
    generations: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TitleTicket {
    previous_index: u64,
    due_to_compaction: bool,
}

impl TitleCadence {
    pub fn mark_compaction(&mut self) {
        self.compacted_since_generation = true;
    }

    pub fn begin_if_due(&mut self, periodic: bool, turn_completing: bool) -> Option<TitleTicket> {
        self.step_index += 1;
        if !periodic && self.generations >= CAPPED_MAX_GENERATIONS {
            return None;
        }
        let initial_pending = self.last_generation_index == 0;
        let initial_due =
            initial_pending && (turn_completing || self.step_index >= INITIAL_MAX_STEPS);
        let due = initial_due
            || self.compacted_since_generation
            || (periodic
                && !initial_pending
                && self.step_index - self.last_generation_index >= REFRESH_EVERY_STEPS);
        if !due {
            return None;
        }
        let ticket = TitleTicket {
            previous_index: self.last_generation_index,
            due_to_compaction: self.compacted_since_generation,
        };
        self.last_generation_index = self.step_index;
        self.compacted_since_generation = false;
        self.generations += 1;
        Some(ticket)
    }

    pub fn restore(&mut self, ticket: TitleTicket) {
        self.last_generation_index = ticket.previous_index;
        if ticket.due_to_compaction {
            self.compacted_since_generation = true;
        }
    }
}

#[must_use]
pub fn build_title_transcript(messages: &[ModelMessage]) -> String {
    let blocks: Vec<String> = messages
        .iter()
        .filter_map(|message| {
            let (role, content) = match message {
                ModelMessage::System { .. } => return None,
                ModelMessage::User { content, .. } => ("user", content),
                ModelMessage::Assistant { content, .. } => ("assistant", content),
                ModelMessage::Tool { content, .. } => ("tool", content),
            };
            let text = content.trim();
            if text.is_empty() {
                return None;
            }
            let text: String = text.chars().take(MAX_MESSAGE_CHARS).collect();
            Some(format!("{role}: {text}"))
        })
        .collect();
    elide_transcript(blocks.join("\n\n").trim())
}

#[must_use]
pub fn elide_transcript(transcript: &str) -> String {
    let length = transcript.chars().count();
    if length <= MAX_TRANSCRIPT_CHARS {
        return transcript.to_owned();
    }
    let head: String = transcript.chars().take(HEAD_TRANSCRIPT_CHARS).collect();
    let tail: String = transcript
        .chars()
        .skip(length - (MAX_TRANSCRIPT_CHARS - HEAD_TRANSCRIPT_CHARS))
        .collect();
    format!(
        "{}{ELISION}{}",
        head.trim_end_matches(pycompat::isspace),
        tail.trim_start_matches(pycompat::isspace)
    )
}

fn user_prompt(transcript: &str, previous_title: Option<&str>) -> String {
    match previous_title.filter(|title| !title.is_empty()) {
        Some(title) => format!("Previous title: {title}\n\nConversation:\n{transcript}"),
        None => transcript.to_owned(),
    }
}

#[must_use]
pub fn clean_title(content: Option<&str>) -> Option<String> {
    let first_line = pycompat::splitlines(pycompat::strip(content?), false)
        .into_iter()
        .next()
        .unwrap_or_default();
    let printable: String = first_line
        .chars()
        .filter(|character| !matches!(u32::from(*character), 0x00..=0x1f | 0x7f..=0x9f))
        .collect();
    let collapsed = WHITESPACE.replace_all(&printable, " ");
    let collapsed = pycompat::strip(pycompat::strip(&collapsed).trim_matches(WRAPPING_QUOTES));
    if collapsed.is_empty() || GENERIC_TITLES.contains(&collapsed.to_lowercase().as_str()) {
        return None;
    }
    Some(pycompat::clip(collapsed, MAX_TITLE_CHARS))
}

pub async fn generate_session_title(
    messages: &[ModelMessage],
    previous_title: Option<&str>,
    selection: &UtilitySelection,
    context: &BackendContext,
    attribution: Attribution<'_>,
) -> Option<String> {
    let transcript = build_title_transcript(messages);
    if transcript.is_empty() {
        return None;
    }
    let user_content = user_prompt(&transcript, previous_title);
    let request = UtilityRequest {
        system_prompt: UtilityPrompt::SessionTitle.text(),
        user_content: &user_content,
        max_tokens: MAX_TOKENS,
        request_timeout: REQUEST_TIMEOUT,
        retry_budget: RETRY_BUDGET,
        skip_if_no_key: false,
        call_type: utility::feature_call_type(UtilityFeature::Title),
        attribution,
    };
    match tokio::time::timeout(
        TOTAL_TIMEOUT,
        utility::complete(selection, context, &request),
    )
    .await
    {
        Ok(Ok(content)) => clean_title(content.as_deref()),
        Ok(Err(error)) => {
            observability::log(
                LogLevel::Warning,
                &format!("Session title generation failed: {error}"),
            );
            None
        }
        Err(_) => {
            observability::log(LogLevel::Warning, "Session title generation timed out");
            None
        }
    }
}

#[cfg(test)]
mod session_title_tests;
