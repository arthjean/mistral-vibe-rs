use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use vibe_app_server::client::PublishedField;
use vibe_core::events::{
    PublicHistoryEntry, PublicMessageRole, PublicMessageSource, PublicNoticeLevel, ToolEffectKind,
};

use super::state::{EntrySource, EntryStatus, TranscriptEntry, TranscriptKind};

const CACHED_TRANSCRIPTS: usize = 5;
const HISTORY_TAIL: usize = 20;
const HISTORY_PAGE: usize = 500;
pub(super) const MAX_LIST_HEIGHT: usize = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChildStatus {
    Idle,
    Running,
    Blocked,
    Failed,
    Archived,
    Unknown,
}

impl ChildStatus {
    fn parse(status: &Value) -> Self {
        match status.get("type").and_then(Value::as_str) {
            Some("idle") => Self::Idle,
            Some("running") => Self::Running,
            Some("blocked") => Self::Blocked,
            Some("failed") => Self::Failed,
            Some("archived") => Self::Archived,
            _ => Self::Unknown,
        }
    }

    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Blocked => "blocked",
            Self::Failed => "failed",
            Self::Archived => "stopped",
            Self::Idle => "ready",
            Self::Unknown => "unknown",
        }
    }

    const fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Blocked)
    }

    pub(super) const fn loading_status(self) -> Option<&'static str> {
        match self {
            Self::Running => Some("Running"),
            Self::Blocked => Some("Waiting for input"),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChildSession {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) agent_type: String,
    pub(super) status: ChildStatus,
    pub(super) context_tokens: u64,
    created_at: i64,
    raw: Value,
}

impl ChildSession {
    fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            id: value.get("id")?.as_str()?.to_owned(),
            name: value.get("name")?.as_str()?.to_owned(),
            agent_type: value.get("agentType")?.as_str()?.to_owned(),
            status: ChildStatus::parse(value.get("status")?),
            context_tokens: value
                .pointer("/contextUsage/totalTokens")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            created_at: value.get("createdAt").and_then(Value::as_i64).unwrap_or(0),
            raw: value.clone(),
        })
    }
}

pub(super) fn children_of(state: &Value) -> Vec<ChildSession> {
    let mut children = state
        .get("childSessions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(ChildSession::parse)
        .collect::<Vec<_>>();
    children.sort_by(|left, right| (left.created_at, &left.id).cmp(&(right.created_at, &right.id)));
    children
}

pub(super) fn display_name(value: &str) -> String {
    if value.contains(' ') {
        return value.to_owned();
    }
    let characters = value.chars().collect::<Vec<_>>();
    let mut words = Vec::<String>::new();
    let mut word = String::new();
    for (index, &character) in characters.iter().enumerate() {
        if character == '-' || character == '_' {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            continue;
        }
        let previous = index.checked_sub(1).map(|at| characters[at]);
        let next = characters.get(index + 1).copied();
        let boundary = character.is_ascii_uppercase()
            && previous.is_some_and(|previous| {
                previous.is_ascii_lowercase()
                    || previous.is_ascii_digit()
                    || (previous.is_ascii_uppercase()
                        && next.is_some_and(|next| next.is_ascii_lowercase()))
            });
        if boundary && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        word.push(character);
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
        .into_iter()
        .map(|word| {
            if word.chars().all(|character| !character.is_uppercase()) {
                let mut characters = word.chars();
                characters.next().map_or_else(String::new, |first| {
                    first.to_uppercase().chain(characters).collect()
                })
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ChildTranscript {
    history: Option<Vec<TranscriptEntry>>,
    complete: bool,
    local: Vec<TranscriptEntry>,
    closed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ListKey {
    Ignored,
    Handled,
    FocusInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::tui) struct Subagents {
    pub(super) enabled: bool,
    all: Vec<ChildSession>,
    shown: Vec<ChildSession>,
    known: BTreeSet<String>,
    batch: BTreeSet<String>,
    viewed: Option<String>,
    focused: bool,
    highlighted: usize,
    transcripts: Vec<(String, ChildTranscript)>,
    parent_instructions: BTreeMap<String, TranscriptEntry>,
    active: BTreeSet<String>,
    refresh: bool,
    scrolls: BTreeMap<Option<String>, usize>,
    painted_view: Option<String>,
}

impl Default for Subagents {
    fn default() -> Self {
        Self {
            enabled: true,
            all: Vec::new(),
            shown: Vec::new(),
            known: BTreeSet::new(),
            batch: BTreeSet::new(),
            viewed: None,
            focused: false,
            highlighted: 0,
            transcripts: Vec::new(),
            parent_instructions: BTreeMap::new(),
            active: BTreeSet::new(),
            refresh: false,
            scrolls: BTreeMap::new(),
            painted_view: None,
        }
    }
}

impl Subagents {
    pub(super) fn shown(&self) -> &[ChildSession] {
        &self.shown
    }

    pub(super) fn visible(&self) -> bool {
        !self.shown.is_empty()
    }

    pub(super) const fn focused(&self) -> bool {
        self.focused
    }

    pub(super) const fn highlighted(&self) -> usize {
        self.highlighted
    }

    pub(super) fn viewed(&self) -> Option<&ChildSession> {
        let id = self.viewed.as_deref()?;
        self.all.iter().find(|child| child.id == id)
    }

    pub(super) const fn is_viewing(&self) -> bool {
        self.viewed.is_some()
    }

    pub(super) fn sync(&mut self, children: Vec<ChildSession>) {
        for child in &children {
            let changed = self
                .all
                .iter()
                .find(|known| known.id == child.id)
                .is_none_or(|known| known.raw != child.raw);
            if !changed {
                continue;
            }
            self.announce_ready_transition(child);
            if self.viewed.as_deref() == Some(child.id.as_str()) {
                self.refresh = true;
            }
        }
        self.all = children;
        self.refresh_list();
    }

    fn refresh_list(&mut self) {
        if !self.enabled {
            if self.viewed.is_some() {
                self.show_main(true);
                return;
            }
            self.update_sessions(&[], None);
            return;
        }
        if let Some(viewed) = &self.viewed
            && self.all.iter().all(|child| &child.id != viewed)
        {
            self.show_main(true);
            return;
        }
        let all = self.all.clone();
        let viewed = self.viewed.clone();
        self.update_sessions(&all, viewed.as_deref());
    }

    fn update_sessions(&mut self, sessions: &[ChildSession], selected: Option<&str>) {
        let previous_selected = self.viewed_row_id();
        let highlighted_id = self.row_id(self.highlighted);
        self.shown = self.active_batch(sessions, selected);
        if self.shown.is_empty() {
            self.focused = false;
            self.highlighted = 0;
            return;
        }
        let rows = std::iter::once(None)
            .chain(self.shown.iter().map(|child| Some(child.id.clone())))
            .collect::<Vec<_>>();
        let selected_row = selected.map(ToOwned::to_owned);
        let preferred = if previous_selected == selected_row && rows.contains(&highlighted_id) {
            highlighted_id
        } else {
            selected_row
        };
        self.highlighted = rows.iter().position(|row| *row == preferred).unwrap_or(0);
    }

    fn active_batch(
        &mut self,
        sessions: &[ChildSession],
        selected: Option<&str>,
    ) -> Vec<ChildSession> {
        let current = sessions
            .iter()
            .map(|child| child.id.clone())
            .collect::<BTreeSet<_>>();
        let new = current.difference(&self.known).cloned().collect::<Vec<_>>();
        self.known.clone_from(&current);
        self.batch.retain(|id| current.contains(id));
        let active = sessions
            .iter()
            .filter(|child| child.status.is_active())
            .map(|child| child.id.clone())
            .collect::<Vec<_>>();
        if !active.is_empty() {
            self.batch.extend(active);
            self.batch.extend(new);
        } else if selected.is_none_or(|selected| !self.batch.contains(selected)) {
            self.batch.clear();
        }
        sessions
            .iter()
            .filter(|child| self.batch.contains(&child.id) || child.status == ChildStatus::Idle)
            .cloned()
            .collect()
    }

    fn row_id(&self, row: usize) -> Option<String> {
        row.checked_sub(1)
            .and_then(|index| self.shown.get(index))
            .map(|child| child.id.clone())
    }

    fn viewed_row_id(&self) -> Option<String> {
        self.viewed.clone()
    }

    pub(super) fn focus_first(&mut self) -> bool {
        if !self.visible() {
            return false;
        }
        self.highlighted = 0;
        self.focused = true;
        true
    }

    pub(super) fn handle_key(&mut self, key: crossterm::event::KeyEvent) -> ListKey {
        use crossterm::event::{KeyCode, KeyModifiers};
        if !self.focused {
            return ListKey::Ignored;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return ListKey::Ignored;
        }
        match key.code {
            KeyCode::Up => {
                if self.highlighted == 0 {
                    if self.viewed.is_none() {
                        self.focused = false;
                        return ListKey::FocusInput;
                    }
                } else {
                    self.highlighted -= 1;
                }
                ListKey::Handled
            }
            KeyCode::Down => {
                if self.highlighted < self.shown.len() {
                    self.highlighted += 1;
                }
                ListKey::Handled
            }
            KeyCode::Enter => {
                self.select_row(self.highlighted);
                if self.focused {
                    ListKey::Handled
                } else {
                    ListKey::FocusInput
                }
            }
            KeyCode::Esc => ListKey::Ignored,
            _ => ListKey::Handled,
        }
    }

    pub(super) fn select_row(&mut self, row: usize) {
        let target = self.row_id(row);
        self.highlighted = row.min(self.shown.len());
        if target == self.viewed {
            return;
        }
        match target {
            None => self.show_main(false),
            Some(id) if self.all.iter().any(|child| child.id == id) => self.show_child(id),
            Some(_) => self.show_main(true),
        }
    }

    pub(super) fn show_main(&mut self, focus_input: bool) {
        if let Some(previous) = self.viewed.take()
            && let Some(transcript) = self.transcript_mut(&previous)
        {
            transcript.complete = false;
        }
        if focus_input {
            self.focused = false;
        }
        let shown = if self.enabled {
            self.all.clone()
        } else {
            Vec::new()
        };
        self.update_sessions(&shown, None);
    }

    fn show_child(&mut self, id: String) {
        if !self.enabled {
            return;
        }
        if let Some(previous) = self.viewed.replace(id.clone())
            && previous != id
            && let Some(transcript) = self.transcript_mut(&previous)
        {
            transcript.complete = false;
        }
        self.focused = true;
        self.prepare(&id);
        self.refresh = true;
        let all = self.all.clone();
        self.update_sessions(&all, Some(&id));
    }

    pub(super) fn settle_scroll(&mut self, scroll: usize) -> usize {
        if self.painted_view == self.viewed {
            return scroll;
        }
        let leaving = std::mem::replace(&mut self.painted_view, self.viewed.clone());
        self.scrolls.insert(leaving, scroll);
        self.scrolls.get(&self.viewed).copied().unwrap_or(0)
    }

    pub(super) fn take_refresh(&mut self) -> Option<String> {
        if !std::mem::take(&mut self.refresh) {
            return None;
        }
        self.viewed.clone()
    }

    fn prepare(&mut self, id: &str) {
        if let Some(index) = self.transcripts.iter().position(|(known, _)| known == id) {
            let entry = self.transcripts.remove(index);
            self.transcripts.push(entry);
            return;
        }
        self.transcripts
            .push((id.to_owned(), ChildTranscript::default()));
        while self.transcripts.len() > CACHED_TRANSCRIPTS {
            let Some(index) = self
                .transcripts
                .iter()
                .position(|(known, _)| self.viewed.as_deref() != Some(known.as_str()))
            else {
                break;
            };
            self.transcripts.remove(index);
        }
    }

    fn transcript(&self, id: &str) -> Option<&ChildTranscript> {
        self.transcripts
            .iter()
            .find(|(known, _)| known == id)
            .map(|(_, transcript)| transcript)
    }

    fn transcript_mut(&mut self, id: &str) -> Option<&mut ChildTranscript> {
        self.transcripts
            .iter_mut()
            .find(|(known, _)| known == id)
            .map(|(_, transcript)| transcript)
    }

    fn needs_complete_history(&self, id: &str, latest: &[TranscriptEntry]) -> bool {
        let Some(transcript) = self.transcript(id).filter(|transcript| transcript.complete) else {
            return true;
        };
        let Some(history) = transcript.history.as_ref().filter(|_| !latest.is_empty()) else {
            return false;
        };
        let known = history
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<BTreeSet<_>>();
        !latest.iter().any(|entry| known.contains(entry.id.as_str()))
    }

    fn replace_history(&mut self, id: &str, latest: Vec<TranscriptEntry>, complete: bool) {
        self.prepare(id);
        if let Some(instruction) = latest.iter().find(|entry| is_turn_start(entry)) {
            self.parent_instructions
                .insert(id.to_owned(), instruction.clone());
        }
        let instruction = self.parent_instructions.get(id).cloned();
        let Some(transcript) = self.transcript_mut(id) else {
            return;
        };
        let mut rendered = match transcript.history.as_ref() {
            Some(history) if transcript.complete && !complete => merge_tail(history, latest),
            _ => latest,
        };
        if let Some(instruction) = instruction
            && rendered.iter().all(|entry| entry.id != instruction.id)
        {
            rendered.insert(0, instruction);
        }
        transcript.complete = complete || transcript.complete;
        transcript.history = Some(rendered);
        transcript.closed = false;
    }

    fn show_error(&mut self, id: &str) {
        self.prepare(id);
        if let Some(transcript) = self.transcript_mut(id)
            && transcript.history.is_none()
        {
            transcript.closed = true;
        }
    }

    pub(super) fn remember_parent_instruction(&mut self, entry: &TranscriptEntry) {
        let Some(PublicHistoryEntry::Effect { detail, .. }) = entry.source.server() else {
            return;
        };
        if detail.kind != ToolEffectKind::Subagent || detail.tool_name != "subagent.spawn" {
            return;
        }
        let Some(child) = detail.child_session_id.as_deref() else {
            return;
        };
        let Some(task) = detail.input.get("task").and_then(Value::as_str) else {
            return;
        };
        self.parent_instructions
            .entry(child.to_owned())
            .or_insert_with(|| TranscriptEntry {
                id: format!("parent-instruction:{child}"),
                revision: 1,
                kind: TranscriptKind::UserMessage,
                text: task.to_owned(),
                status: EntryStatus::Completed,
                source: EntrySource::Restored,
            });
    }

    fn announce_ready_transition(&mut self, child: &ChildSession) {
        if child.status.is_active() {
            self.active.insert(child.id.clone());
            return;
        }
        if child.status != ChildStatus::Idle {
            self.active.remove(&child.id);
            return;
        }
        if self.active.remove(&child.id) {
            self.append_local(&child.id, READY_MESSAGE, PublicNoticeLevel::Info);
        }
    }

    pub(super) fn refuse_input(&mut self) {
        if let Some(id) = self.viewed.clone() {
            self.append_local(&id, READ_ONLY_MESSAGE, PublicNoticeLevel::Error);
        }
    }

    fn append_local(&mut self, id: &str, text: &str, level: PublicNoticeLevel) {
        self.prepare(id);
        if let Some(transcript) = self.transcript_mut(id) {
            let index = transcript.local.len();
            transcript.local.push(TranscriptEntry {
                id: format!("subagent-local:{id}:{index}"),
                revision: 1,
                kind: TranscriptKind::Notice,
                text: text.to_owned(),
                status: EntryStatus::Completed,
                source: EntrySource::notice(level),
            });
        }
    }

    pub(super) fn view_entries(&self) -> Option<Vec<TranscriptEntry>> {
        let id = self.viewed.as_deref()?;
        let line = |text: &str| TranscriptEntry {
            id: format!("subagent-placeholder:{id}"),
            revision: 1,
            kind: TranscriptKind::Notice,
            text: text.to_owned(),
            status: EntryStatus::Completed,
            source: EntrySource::notice(PublicNoticeLevel::Info),
        };
        let Some(transcript) = self.transcript(id) else {
            return Some(vec![line(LOADING_MESSAGE)]);
        };
        if transcript.closed {
            return Some(vec![line(CLOSED_MESSAGE)]);
        }
        let Some(history) = transcript.history.as_ref() else {
            let mut entries = vec![line(LOADING_MESSAGE)];
            entries.extend(transcript.local.iter().cloned());
            return Some(entries);
        };
        let mut entries = history.clone();
        entries.extend(transcript.local.iter().cloned());
        if entries.is_empty() {
            entries.push(line(EMPTY_MESSAGE));
        }
        Some(entries)
    }
}

pub(super) fn poll(
    runtime: &mut super::runtime::InteractiveRuntime,
    state: &mut super::state::TuiState,
) {
    let children = runtime
        .service
        .published_state(&runtime.session_id, PublishedField::ChildSessions)
        .map(|children| children_of(&json!({"childSessions": children})))
        .unwrap_or_default();
    state.subagents.sync(children);
    if let Some(id) = state.subagents.take_refresh() {
        let service = &mut runtime.service;
        refresh_transcript(&mut state.subagents, &id, &mut |method, params| {
            service
                .public_call(method, params)
                .map(super::map_value)
                .map_err(|error| error.to_string())
        });
    }
}

pub(super) fn refresh_transcript(
    subagents: &mut Subagents,
    id: &str,
    read: &mut dyn FnMut(&str, Value) -> Result<Value, String>,
) {
    let tail = read(
        "session/read",
        json!({"sessionId": id, "history": {"limit": HISTORY_TAIL}}),
    )
    .and_then(|result| entries_at(&result, "/state/history"));
    let mut history = match tail {
        Ok(history) => history,
        Err(_) => {
            if subagents.viewed.as_deref() == Some(id) {
                subagents.show_error(id);
            }
            return;
        }
    };
    let mut complete = history.len() < HISTORY_TAIL;
    if !complete && subagents.needs_complete_history(id, &history) {
        let mut cursor = history.first().map(|entry| entry.id.clone());
        while let Some(before) = cursor {
            let page = read(
                "session/history/list",
                json!({"sessionId": id, "page": {"cursor": before, "limit": HISTORY_PAGE}}),
            );
            let Ok(page) = page else {
                if subagents.viewed.as_deref() == Some(id) {
                    subagents.show_error(id);
                }
                return;
            };
            let Ok(mut older) = entries_at(&page, "/items") else {
                return;
            };
            older.append(&mut history);
            history = older;
            cursor = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
        }
        complete = true;
    }
    if subagents.viewed.as_deref() != Some(id) {
        return;
    }
    subagents.replace_history(id, history, complete);
}

fn entries_at(result: &Value, pointer: &str) -> Result<Vec<TranscriptEntry>, String> {
    let items = result
        .pointer(pointer)
        .cloned()
        .unwrap_or_else(|| json!([]));
    serde_json::from_value::<Vec<PublicHistoryEntry>>(items)
        .map(|entries| {
            entries
                .into_iter()
                .map(super::hydration::history_entry)
                .collect()
        })
        .map_err(|error| error.to_string())
}

fn is_turn_start(entry: &TranscriptEntry) -> bool {
    matches!(
        entry.source.server(),
        Some(PublicHistoryEntry::Message {
            role: PublicMessageRole::User,
            source: Some(PublicMessageSource::TurnStart),
            ..
        })
    )
}

fn merge_tail(history: &[TranscriptEntry], latest: Vec<TranscriptEntry>) -> Vec<TranscriptEntry> {
    if latest.is_empty() {
        return Vec::new();
    }
    let overlap = latest
        .iter()
        .find_map(|entry| history.iter().position(|known| known.id == entry.id))
        .unwrap_or(history.len());
    history[..overlap].iter().cloned().chain(latest).collect()
}

const READ_ONLY_MESSAGE: &str = "Only the main agent can direct a subagent. Return to Main \
     conversation and have the main agent stop it.";
const READY_MESSAGE: &str = "This subagent is done and idle. Return to Main conversation and \
     have the main agent hand it a new goal or stop it.";
const LOADING_MESSAGE: &str = "Reading the subagent's transcript…";
const EMPTY_MESSAGE: &str = "Nothing has been written to this transcript yet.";
const CLOSED_MESSAGE: &str = "This subagent has closed, and its transcript can no longer be read.";

#[cfg(test)]
#[path = "subagents_tests.rs"]
mod subagents_tests;
