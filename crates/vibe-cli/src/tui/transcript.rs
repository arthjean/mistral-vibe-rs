use vibe_app_server::client::{
    EffectDetail, EffectResultDisplay, HookNotice, HookScope, HookSeverity, NoticeDetail,
    PublicEffectState, PublicHistoryEntry, PublicNoticeLevel, ToolEffectKind,
};

use super::state::{EntrySource, EntryStatus, TranscriptEntry, TranscriptKind};
use bodies::{detail_lines, effect_body, text_lines};

mod bodies;

pub type EffectKind = ToolEffectKind;

pub trait EffectLayout {
    fn collapses(&self) -> bool;
}

impl EffectLayout for EffectKind {
    fn collapses(&self) -> bool {
        !matches!(self, Self::FileEdit | Self::FileWrite | Self::UserQuestion)
    }
}

pub const MANUAL_SHELL_TOOL_NAME: &str = "shell";

fn published_effect(entry: &TranscriptEntry) -> Option<(&EffectDetail, &PublicEffectState)> {
    match entry.source.server()? {
        PublicHistoryEntry::Effect { detail, state, .. } => Some((detail, state)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Indicator {
    Running,
    Success,
    Error,
    Muted,
}

impl Indicator {
    #[must_use]
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Running => "⠋",
            Self::Success => "✓",
            Self::Error => "✕",
            Self::Muted => "□",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyStyle {
    Plain,
    Added,
    Removed,
    Warning,
    Error,
    Muted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyLine {
    pub text: String,
    pub style: BodyStyle,
    pub link: Option<String>,
}

impl BodyLine {
    fn plain(text: impl Into<String>) -> Self {
        Self::styled(text, BodyStyle::Plain)
    }

    fn styled(text: impl Into<String>, style: BodyStyle) -> Self {
        Self {
            text: text.into(),
            style,
            link: None,
        }
    }
}

pub type NoticeLevel = PublicNoticeLevel;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectRegion {
    pub kind: EffectKind,
    pub status: EntryStatus,
    pub indicator: Indicator,
    pub verb: String,
    pub message: String,
    pub suffix: String,
    pub collapsed_by_default: bool,
    pub body: Vec<BodyLine>,
    pub printed: Vec<BodyLine>,
    pub failed: bool,
}

impl EffectRegion {
    #[must_use]
    pub fn header_text(&self) -> String {
        let head = if self.verb.is_empty() {
            self.message.clone()
        } else {
            format!("{} {}", self.verb, self.message).trim().to_owned()
        };
        if self.suffix.is_empty() {
            head
        } else {
            format!("{head} {}", self.suffix)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Region {
    UserMessage,
    AssistantMessage,
    Reasoning,
    Effect(Box<EffectRegion>),
    Callback { title: String, detail: String },
    Compaction { message: String },
    Checkpoint { message: String },
    Hook { icon: &'static str, line: String },
    Command { message: String },
    Document { message: String },
    SlashCommand { message: String },
    Notice { level: NoticeLevel, message: String },
    Plan,
}

#[must_use]
pub fn region(entry: &TranscriptEntry) -> Region {
    match entry.kind {
        TranscriptKind::UserMessage => Region::UserMessage,
        TranscriptKind::AssistantMessage => Region::AssistantMessage,
        TranscriptKind::Reasoning => Region::Reasoning,
        TranscriptKind::Plan => Region::Plan,
        TranscriptKind::Effect => Region::Effect(Box::new(effect_region(entry))),
        TranscriptKind::Callback => {
            let (title, detail) = entry.text.split_once('\n').unwrap_or((&entry.text, ""));
            Region::Callback {
                title: title.to_owned(),
                detail: detail.to_owned(),
            }
        }
        TranscriptKind::Checkpoint => {
            let message = entry.text.clone();
            if checkpoint_kind(entry) == Some(COMPACTION_CHECKPOINT) {
                Region::Compaction { message }
            } else {
                Region::Checkpoint { message }
            }
        }
        TranscriptKind::Notice => notice_region(entry),
        TranscriptKind::Document => Region::Document {
            message: entry.text.clone(),
        },
        TranscriptKind::Command => Region::SlashCommand {
            message: entry.text.clone(),
        },
    }
}

#[must_use]
pub fn activity_status(entries: &[TranscriptEntry]) -> String {
    for entry in entries.iter().rev() {
        match notice_detail(entry) {
            Some(NoticeDetail::HookStarted(hook)) => {
                return format!("Running hook {}", hook.hook_name.as_deref().unwrap_or(""))
                    .trim_end()
                    .to_owned();
            }
            Some(NoticeDetail::HookCompleted(_)) => break,
            _ => {}
        }
        if entry.status.is_terminal() {
            continue;
        }
        match region(entry) {
            Region::Effect(effect) => return effect.kind.status_text().to_owned(),
            Region::Reasoning => return "Thinking".to_owned(),
            _ => {}
        }
    }
    super::diagnostics::DEFAULT_ACTIVITY_STATUS.to_owned()
}

#[must_use]
pub fn is_drawn(entry: &TranscriptEntry) -> bool {
    match notice_detail(entry) {
        Some(NoticeDetail::HookCompleted(hook)) => {
            hook.hook_name.is_some() && hook.content.as_deref().is_some_and(|text| !text.is_empty())
        }
        Some(detail) => !is_hook(detail),
        None => true,
    }
}

fn hook_anchor(entry: &TranscriptEntry) -> Option<(HookScope, &str)> {
    match notice_detail(entry)? {
        NoticeDetail::HookCompleted(hook) if hook.scope != HookScope::PostAgent => {
            Some((hook.scope, hook.tool_call_id.as_deref()?))
        }
        _ => None,
    }
}

fn effect_call_id(entry: &TranscriptEntry) -> Option<&str> {
    if entry.kind != TranscriptKind::Effect {
        return None;
    }
    match entry.source.server() {
        Some(PublicHistoryEntry::Effect { tool_call_id, .. }) if !tool_call_id.is_empty() => {
            Some(tool_call_id)
        }
        _ => Some(&entry.id),
    }
}

#[must_use]
pub fn place_hook_lines(entries: Vec<&TranscriptEntry>) -> Vec<&TranscriptEntry> {
    let mut placed: Vec<&TranscriptEntry> = Vec::with_capacity(entries.len());
    for entry in entries {
        let Some((scope, call_id)) = hook_anchor(entry) else {
            placed.push(entry);
            continue;
        };
        let Some(call) = placed
            .iter()
            .position(|other| effect_call_id(other) == Some(call_id))
        else {
            placed.push(entry);
            continue;
        };
        let at = if scope == HookScope::PreTool {
            call
        } else {
            let mut after = call + 1;
            while placed
                .get(after)
                .is_some_and(|other| hook_anchor(other) == Some((scope, call_id)))
            {
                after += 1;
            }
            after
        };
        placed.insert(at, entry);
    }
    placed
}

#[must_use]
pub fn keeps_tool_group(entry: &TranscriptEntry) -> bool {
    match entry.kind {
        TranscriptKind::Reasoning => true,
        TranscriptKind::Effect => published_effect(entry)
            .is_none_or(|(detail, _)| detail.tool_name != MANUAL_SHELL_TOOL_NAME),
        TranscriptKind::Notice => matches!(notice_detail(entry), Some(detail) if is_hook(detail)),
        _ => false,
    }
}

fn checkpoint_kind(entry: &TranscriptEntry) -> Option<&str> {
    match entry.source.server()? {
        PublicHistoryEntry::Checkpoint { kind, .. } => Some(kind),
        _ => None,
    }
}

const COMPACTION_CHECKPOINT: &str = "compaction";

fn notice_detail(entry: &TranscriptEntry) -> Option<&NoticeDetail> {
    match entry.source.server()? {
        PublicHistoryEntry::Notice { detail, .. } => Some(detail),
        _ => None,
    }
}

const fn hook_notice(detail: &NoticeDetail) -> Option<&HookNotice> {
    match detail {
        NoticeDetail::HookRunStarted(hook)
        | NoticeDetail::HookRunCompleted(hook)
        | NoticeDetail::HookStarted(hook)
        | NoticeDetail::HookCompleted(hook) => Some(hook),
        _ => None,
    }
}

const fn is_hook(detail: &NoticeDetail) -> bool {
    hook_notice(detail).is_some()
}

fn notice_region(entry: &TranscriptEntry) -> Region {
    match notice_detail(entry) {
        Some(NoticeDetail::ScheduledLoopFired { .. }) => Region::Command {
            message: entry.text.clone(),
        },
        Some(detail) => match hook_notice(detail) {
            Some(hook) => Region::Hook {
                icon: hook_icon(hook.status),
                line: format!(
                    "[{}] {}",
                    hook.hook_name.as_deref().unwrap_or("hook"),
                    hook.content.as_deref().unwrap_or(entry.text.as_str())
                ),
            },
            None => plain_notice(entry),
        },
        None => plain_notice(entry),
    }
}

fn plain_notice(entry: &TranscriptEntry) -> Region {
    let level = match &entry.source {
        EntrySource::Server(published) => match published.as_ref() {
            PublicHistoryEntry::Notice { level, .. } => *level,
            _ => NoticeLevel::Info,
        },
        EntrySource::Notice { level, .. } => *level,
        EntrySource::Restored => NoticeLevel::Info,
    };
    Region::Notice {
        level,
        message: entry.text.clone(),
    }
}

fn restored_effect_region(entry: &TranscriptEntry) -> EffectRegion {
    let (title, output) = entry.text.split_once('\n').unwrap_or((&entry.text, ""));
    EffectRegion {
        kind: EffectKind::Tool,
        status: entry.status,
        indicator: match entry.status {
            EntryStatus::Failed => Indicator::Error,
            EntryStatus::Cancelled | EntryStatus::Skipped => Indicator::Muted,
            EntryStatus::Completed => Indicator::Success,
            EntryStatus::Pending | EntryStatus::Streaming | EntryStatus::Blocked => {
                Indicator::Running
            }
        },
        verb: String::new(),
        message: title.to_owned(),
        suffix: String::new(),
        collapsed_by_default: EffectKind::Tool.collapses(),
        body: text_lines(output),
        printed: Vec::new(),
        failed: false,
    }
}

const fn hook_icon(severity: Option<HookSeverity>) -> &'static str {
    match severity {
        Some(HookSeverity::Ok) => "✓",
        Some(HookSeverity::Error) => "✗",
        Some(HookSeverity::Warning) | None => "⚠",
    }
}

fn effect_region(entry: &TranscriptEntry) -> EffectRegion {
    let Some((detail, state)) = published_effect(entry) else {
        return restored_effect_region(entry);
    };
    let status = EntryStatus::of_effect(state);
    let settled = settled_display(state);
    let failed_header = match (state, detail.display.settled_message.as_ref()) {
        (PublicEffectState::Failed { .. }, Some(settled_message)) => Some((
            detail.display.settled_verb.clone(),
            settled_message.clone(),
            detail.display.suffix.clone(),
        )),
        _ => None,
    };
    let (verb, message, suffix) = failed_header.unwrap_or_else(|| {
        settled.map_or_else(
            || {
                (
                    detail.display.verb.clone(),
                    detail.display.subject().to_owned(),
                    detail.display.suffix.clone(),
                )
            },
            |display| {
                (
                    display.verb.clone(),
                    display.message.clone(),
                    display.suffix.clone(),
                )
            },
        )
    });
    EffectRegion {
        kind: detail.kind,
        status,
        indicator: indicator(status, settled),
        verb,
        message,
        suffix,
        collapsed_by_default: detail.kind.collapses() && detail.tool_name != MANUAL_SHELL_TOOL_NAME,
        body: effect_body(detail.kind, state, settled),
        printed: match state {
            PublicEffectState::Failed { output_text, .. }
            | PublicEffectState::Cancelled { output_text, .. }
                if detail.tool_name == MANUAL_SHELL_TOOL_NAME =>
            {
                detail_lines(output_text)
            }
            _ => Vec::new(),
        },
        failed: matches!(state, PublicEffectState::Failed { .. }),
    }
}

const fn settled_display(state: &PublicEffectState) -> Option<&EffectResultDisplay> {
    match state {
        PublicEffectState::Completed { display, .. }
        | PublicEffectState::Failed { display, .. }
        | PublicEffectState::Skipped { display, .. } => Some(display),
        PublicEffectState::Cancelled { display, .. } => display.as_ref(),
        PublicEffectState::Pending
        | PublicEffectState::Running { .. }
        | PublicEffectState::Blocked { .. } => None,
    }
}

#[must_use]
pub fn running_output(entry: &TranscriptEntry) -> Option<&str> {
    match published_effect(entry)?.1 {
        PublicEffectState::Running { output_text }
        | PublicEffectState::Blocked { output_text, .. } => Some(output_text),
        _ => None,
    }
}

fn indicator(status: EntryStatus, settled: Option<&EffectResultDisplay>) -> Indicator {
    match status {
        EntryStatus::Pending | EntryStatus::Streaming | EntryStatus::Blocked => Indicator::Running,
        EntryStatus::Cancelled | EntryStatus::Skipped => Indicator::Muted,
        EntryStatus::Failed => Indicator::Error,
        EntryStatus::Completed => {
            if settled.is_some_and(|display| display.success) {
                Indicator::Success
            } else {
                Indicator::Error
            }
        }
    }
}

#[cfg(test)]
#[path = "transcript/transcript_tests.rs"]
mod transcript_tests;
