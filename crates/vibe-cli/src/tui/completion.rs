use std::collections::BTreeMap;
#[cfg(test)]
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};

use serde::{Deserialize, Serialize};

use super::commands::{CommandContext, command_aliases_in, command_description};
use super::input::{InputError, PromptEditor, grapheme_byte, grapheme_count};
use super::job_slot::LatestJobSlot;

mod fuzzy;
mod inline_skill;
mod path;

pub(super) use fuzzy::fuzzy_match_score;
use inline_skill::InlineSkillGhost;
pub(crate) use path::PathIndex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompletionKind {
    SlashCommand,
    Path,
    Agent,
    Skill,
    Mention,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionCandidate {
    pub id: String,
    pub kind: CompletionKind,
    pub label: String,
    pub insertion: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionResult {
    pub generation: u64,
    pub candidates: Vec<CompletionCandidate>,
}

#[derive(Debug, Default)]
pub struct CompletionEngine {
    generation: u64,
    active: Option<ActiveCompletion>,
    worker: Option<CompletionWorker>,
    user_skills: Vec<CompletionCandidate>,
    command_context: CommandContext,
    path_index: PathIndex,
    carried: Option<(Vec<CompletionCandidate>, usize)>,
    pending: Option<u64>,
    inline: Option<InlineSkillGhost>,
}

#[derive(Debug, Clone)]
struct ActiveCompletion {
    token_range: Range<usize>,
    result: CompletionResult,
    selected: usize,
}

#[derive(Debug)]
struct CompletionWorker {
    slot: Arc<LatestJobSlot<CompletionJob>>,
    results: Receiver<CompletionResolution>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionRequest {
    pub generation: u64,
    pub range: [usize; 2],
    pub query: String,
}

impl CompletionRequest {
    #[must_use]
    pub fn new(generation: u64, token_range: Range<usize>, query: String) -> Self {
        Self {
            generation,
            range: [token_range.start, token_range.end],
            query,
        }
    }

    fn token_range(&self) -> Range<usize> {
        self.range[0]..self.range[1]
    }
}

#[derive(Debug)]
struct CompletionJob {
    request: CompletionRequest,
    workspace: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum CompletionResolution {
    Results {
        request: CompletionRequest,
        candidates: Vec<CompletionCandidate>,
    },
    Failed {
        request: CompletionRequest,
        reason: String,
    },
}

impl CompletionResolution {
    #[must_use]
    pub fn failed(request: CompletionRequest, error: &InputError) -> Self {
        Self::Failed {
            request,
            reason: error.to_string(),
        }
    }

    fn request(&self) -> &CompletionRequest {
        match self {
            Self::Results { request, .. } | Self::Failed { request, .. } => request,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionApplyOutcome {
    Applied,
    Failed,
    Stale,
}

impl CompletionWorker {
    fn spawn(index: PathIndex) -> Result<Self, InputError> {
        let slot = Arc::new(LatestJobSlot::new());
        let thread_slot = Arc::clone(&slot);
        let (results_tx, results) = mpsc::channel();
        std::thread::Builder::new()
            .name("vibe-path-completion".to_owned())
            .spawn(move || completion_worker_loop(&thread_slot, &results_tx, &index))
            .map_err(|error| InputError::CompletionWorker(error.to_string()))?;
        Ok(Self { slot, results })
    }

    fn submit(&self, request: CompletionJob) {
        self.slot.submit(request);
    }

    fn cancel_pending(&self) {
        self.slot.cancel();
    }
}

impl Drop for CompletionWorker {
    fn drop(&mut self) {
        self.slot.shutdown();
    }
}

fn completion_worker_loop(
    slot: &LatestJobSlot<CompletionJob>,
    results: &mpsc::Sender<CompletionResolution>,
    index: &PathIndex,
) {
    while let Some(job) = slot.wait() {
        let request = job.request;
        let resolution = match request.query.strip_prefix('@') {
            Some(query) => match index.completer_candidates(&job.workspace, query) {
                Ok(candidates) => CompletionResolution::Results {
                    request,
                    candidates,
                },
                Err(error) => CompletionResolution::failed(request, &error),
            },
            None => CompletionResolution::Results {
                request,
                candidates: Vec::new(),
            },
        };
        if results.send(resolution).is_err() {
            return;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionAction {
    Applied,
    Submit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKey {
    Escape,
    Up,
    Down,
    Tab,
    Enter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKeyOutcome {
    Consumed,
    Submit,
    Refresh,
    Ignored,
}

#[derive(Debug, Clone, Copy)]
pub struct CompletionView<'a> {
    pub candidates: &'a [CompletionCandidate],
    pub selected: usize,
}

impl CompletionEngine {
    #[must_use]
    pub fn command_context(&self) -> &CommandContext {
        &self.command_context
    }

    pub fn set_command_context(&mut self, context: CommandContext) {
        if self.command_context != context {
            self.command_context = context;
            self.cancel();
        }
    }

    pub(crate) fn update_inline_skill(&mut self, editor: &PromptEditor, default_mode: bool) {
        self.inline = if editor.has_path_syntax() && !self.user_skills.is_empty() {
            inline_skill::ghost_for(
                editor.text(),
                editor.cursor_byte(),
                default_mode,
                self.user_skills.iter().map(|skill| skill.label.as_str()),
            )
        } else {
            None
        };
    }

    #[must_use]
    pub fn inline_skill_suffix(&self) -> Option<String> {
        self.inline.as_ref().map(InlineSkillGhost::suffix)
    }

    pub(crate) fn accept_inline_skill(
        &mut self,
        editor: &mut PromptEditor,
        default_mode: bool,
    ) -> bool {
        let Some(ghost) = self.inline.take() else {
            return false;
        };
        let text = editor.text();
        if !inline_skill::still_applies(&ghost, text, editor.cursor_byte(), default_mode) {
            return false;
        }
        let start = grapheme_count(&text[..ghost.start]);
        let end = grapheme_count(&text[..ghost.end]);
        let separator = insertion_separator(&ghost.alias, &text[ghost.end..]);
        editor.select(start..end);
        editor.insert(&ghost.alias);
        if !separator.is_empty() {
            editor.insert(separator);
        }
        true
    }

    pub fn set_user_skills<'a>(&mut self, skills: impl IntoIterator<Item = (&'a str, &'a str)>) {
        self.user_skills = skills
            .into_iter()
            .map(|(name, description)| {
                let name = name.trim_start_matches('/');
                let command = format!("/{name}");
                CompletionCandidate {
                    id: format!("skill:{name}"),
                    kind: CompletionKind::Skill,
                    label: command.clone(),
                    insertion: command,
                    description: description.to_owned(),
                }
            })
            .collect();
        self.cancel();
    }

    pub fn complete(
        &mut self,
        query: &str,
        candidates: impl IntoIterator<Item = CompletionCandidate>,
    ) -> CompletionResult {
        self.generation = self.generation.saturating_add(1);
        self.active = None;
        ranked_completion(self.generation, query, candidates)
    }

    pub fn complete_prompt(
        &mut self,
        editor: &mut PromptEditor,
        workspace: &Path,
    ) -> Result<bool, InputError> {
        let Some((token_range, query)) = active_token(editor) else {
            self.cancel();
            return Ok(false);
        };
        let candidates = self.prompt_candidates(workspace, &query)?;
        let result = self.complete(&query, candidates);
        if result.candidates.is_empty() {
            return Ok(false);
        }
        editor.select(token_range);
        self.apply(editor, &result, 0)?;
        Ok(true)
    }

    pub fn refresh(&mut self, editor: &PromptEditor, workspace: &Path) -> Result<(), InputError> {
        let Some((token_range, query)) = active_token(editor) else {
            self.cancel();
            return Ok(());
        };
        self.requery();
        let request = CompletionRequest::new(self.generation, token_range, query);
        if let Some(resolution) = self.dispatch_request(request, workspace)? {
            let _ = self.apply_resolution(editor, resolution);
        }
        Ok(())
    }

    pub(crate) fn dispatch_request(
        &mut self,
        request: CompletionRequest,
        workspace: &Path,
    ) -> Result<Option<CompletionResolution>, InputError> {
        if request.generation != self.generation {
            return Err(InputError::StaleCompletion);
        }
        if request.query.starts_with('/') {
            return Ok(Some(self.resolve_request(request, workspace)));
        }
        let worker = match self.worker.as_ref() {
            Some(worker) => worker,
            None => {
                self.worker = Some(CompletionWorker::spawn(self.path_index.clone())?);
                self.worker.as_ref().ok_or_else(|| {
                    InputError::CompletionWorker("worker is unavailable".to_owned())
                })?
            }
        };
        let generation = request.generation;
        worker.submit(CompletionJob {
            request,
            workspace: workspace.to_path_buf(),
        });
        self.pending = Some(generation);
        Ok(None)
    }

    #[must_use]
    pub fn resolve_request(
        &self,
        request: CompletionRequest,
        workspace: &Path,
    ) -> CompletionResolution {
        match self.prompt_candidates(workspace, &request.query) {
            Ok(candidates) => CompletionResolution::Results {
                request,
                candidates,
            },
            Err(error) => CompletionResolution::failed(request, &error),
        }
    }

    fn prompt_candidates(
        &self,
        workspace: &Path,
        query: &str,
    ) -> Result<Vec<CompletionCandidate>, InputError> {
        let mut candidates =
            prompt_candidates_in(&self.path_index, workspace, query, &self.command_context)?;
        if query.starts_with('/') {
            candidates.extend(self.user_skills.iter().cloned());
        }
        Ok(candidates)
    }

    pub fn set_file_watcher_enabled(&self, enabled: bool) {
        self.path_index.set_watch_enabled(enabled);
    }

    pub fn take_index_notice(&self) -> Option<String> {
        self.path_index.take_notice()
    }

    pub fn poll(&self) -> Vec<CompletionResolution> {
        let mut resolutions = Vec::new();
        if let Some(worker) = &self.worker {
            while let Ok(resolution) = worker.results.try_recv() {
                resolutions.push(resolution);
            }
        }
        resolutions
    }

    pub fn apply_resolution(
        &mut self,
        editor: &PromptEditor,
        resolution: CompletionResolution,
    ) -> CompletionApplyOutcome {
        let request = resolution.request();
        if self.pending == Some(request.generation) {
            self.pending = None;
        }
        if request.generation != self.generation
            || !active_token(editor).is_some_and(|(range, query)| {
                range == request.token_range() && query == request.query
            })
        {
            return CompletionApplyOutcome::Stale;
        }
        match resolution {
            CompletionResolution::Results {
                request,
                candidates,
            } => {
                self.install(
                    request.generation,
                    request.token_range(),
                    &request.query,
                    candidates,
                );
                CompletionApplyOutcome::Applied
            }
            CompletionResolution::Failed { .. } => {
                self.cancel();
                CompletionApplyOutcome::Failed
            }
        }
    }

    #[must_use]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn install(
        &mut self,
        generation: u64,
        token_range: Range<usize>,
        query: &str,
        candidates: Vec<CompletionCandidate>,
    ) {
        self.active = None;
        let carried = self.carried.take();
        let result = ranked_completion(generation, query, candidates);
        if !result.candidates.is_empty() {
            let selected = carried
                .filter(|(previous, _)| *previous == result.candidates)
                .map_or(0, |(_, selected)| selected);
            self.active = Some(ActiveCompletion {
                token_range,
                result,
                selected,
            });
        }
    }

    #[must_use]
    pub fn view(&self) -> Option<CompletionView<'_>> {
        self.active.as_ref().map(|active| CompletionView {
            candidates: &active.result.candidates,
            selected: active.selected,
        })
    }

    pub fn move_selection(&mut self, delta: isize) -> bool {
        let Some(active) = self.active.as_mut() else {
            return false;
        };
        let count = active.result.candidates.len();
        if count == 0 {
            return false;
        }
        let distance = delta.unsigned_abs() % count;
        active.selected = if delta.is_negative() {
            active
                .selected
                .saturating_add(count)
                .saturating_sub(distance)
                % count
        } else {
            active.selected.saturating_add(distance) % count
        };
        true
    }

    pub fn handle_key(
        &mut self,
        key: CompletionKey,
        editor: &mut PromptEditor,
    ) -> Result<CompletionKeyOutcome, InputError> {
        if self.pending.is_some() && matches!(key, CompletionKey::Tab | CompletionKey::Enter) {
            return Ok(CompletionKeyOutcome::Consumed);
        }
        if self.active.is_none() {
            return Ok(CompletionKeyOutcome::Ignored);
        }
        match key {
            CompletionKey::Escape => Ok(CompletionKeyOutcome::Consumed),
            CompletionKey::Up => {
                self.move_selection(-1);
                Ok(CompletionKeyOutcome::Consumed)
            }
            CompletionKey::Down => {
                self.move_selection(1);
                Ok(CompletionKeyOutcome::Consumed)
            }
            CompletionKey::Tab => match self.accept(editor)? {
                CompletionAction::Applied => Ok(CompletionKeyOutcome::Refresh),
                CompletionAction::Submit => Ok(CompletionKeyOutcome::Consumed),
            },
            CompletionKey::Enter => match self.accept(editor)? {
                CompletionAction::Applied => Ok(CompletionKeyOutcome::Refresh),
                CompletionAction::Submit => Ok(CompletionKeyOutcome::Submit),
            },
        }
    }

    pub fn accept(&mut self, editor: &mut PromptEditor) -> Result<CompletionAction, InputError> {
        let active = self.active.take().ok_or(InputError::MissingCompletion)?;
        if active.result.generation != self.generation {
            return Err(InputError::StaleCompletion);
        }
        let candidate = active
            .result
            .candidates
            .get(active.selected)
            .ok_or(InputError::MissingCompletion)?
            .clone();
        let separator = insertion_separator(
            &candidate.insertion,
            &editor.text()[grapheme_byte(editor.text(), active.token_range.end)..],
        );
        editor.select(active.token_range);
        editor.insert(&candidate.insertion);
        if !separator.is_empty() {
            editor.insert(separator);
        }
        self.generation = self.generation.saturating_add(1);
        Ok(
            if matches!(
                candidate.kind,
                CompletionKind::SlashCommand | CompletionKind::Skill
            ) {
                CompletionAction::Submit
            } else {
                CompletionAction::Applied
            },
        )
    }

    pub fn apply(
        &self,
        editor: &mut PromptEditor,
        result: &CompletionResult,
        selected: usize,
    ) -> Result<(), InputError> {
        if result.generation != self.generation {
            return Err(InputError::StaleCompletion);
        }
        let candidate = result
            .candidates
            .get(selected)
            .ok_or(InputError::MissingCompletion)?;
        editor.insert(&candidate.insertion);
        Ok(())
    }

    pub fn cancel(&mut self) {
        self.carried = None;
        self.inline = None;
        self.retire();
    }

    pub fn requery(&mut self) {
        self.inline = None;
        self.carried = self
            .active
            .take()
            .map(|active| (active.result.candidates, active.selected));
        self.retire();
    }

    fn retire(&mut self) {
        self.generation = self.generation.saturating_add(1);
        self.active = None;
        self.pending = None;
        if let Some(worker) = &self.worker {
            worker.cancel_pending();
        }
    }

    #[cfg(test)]
    fn wait_for_pending(&mut self, editor: &PromptEditor) -> Result<(), InputError> {
        let resolution = self
            .worker
            .as_ref()
            .ok_or_else(|| InputError::CompletionWorker("worker is unavailable".to_owned()))?
            .results
            .recv_timeout(std::time::Duration::from_secs(2))
            .map_err(|error| InputError::CompletionWorker(error.to_string()))?;
        if let CompletionResolution::Failed { reason, .. } = &resolution {
            return Err(InputError::CompletionWorker(reason.clone()));
        }
        if self.apply_resolution(editor, resolution) == CompletionApplyOutcome::Stale {
            return Err(InputError::StaleCompletion);
        }
        Ok(())
    }
}

fn insertion_separator(insertion: &str, suffix: &str) -> &'static str {
    let tail_opens_with_space = suffix.starts_with(char::is_whitespace);
    if insertion.starts_with('@') {
        if insertion.ends_with('/') {
            return "";
        }
        return if tail_opens_with_space { "" } else { " " };
    }
    if suffix.is_empty() || tail_opens_with_space {
        ""
    } else {
        " "
    }
}

fn ranked_completion(
    generation: u64,
    query: &str,
    candidates: impl IntoIterator<Item = CompletionCandidate>,
) -> CompletionResult {
    let candidates = if query.starts_with('/') {
        ranked_slash_candidates(query, candidates)
    } else {
        deduplicate_candidates(candidates)
    };
    CompletionResult {
        generation,
        candidates,
    }
}

fn ranked_slash_candidates(
    query: &str,
    candidates: impl IntoIterator<Item = CompletionCandidate>,
) -> Vec<CompletionCandidate> {
    let query = query.strip_prefix('/').unwrap_or(query).to_lowercase();
    let mut candidates = candidates.into_iter().collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.label
            .cmp(&right.label)
            .then_with(|| left.description.cmp(&right.description))
    });
    let mut indexes = BTreeMap::<String, usize>::new();
    let mut unique = Vec::new();
    for candidate in candidates {
        if let Some(index) = indexes.get(&candidate.label).copied() {
            unique[index] = candidate;
        } else {
            indexes.insert(candidate.label.clone(), unique.len());
            unique.push(candidate);
        }
    }
    unique.retain(|candidate| slash_completion_score(candidate, &query).is_some());
    unique.sort_by(|left, right| {
        slash_completion_score(right, &query).cmp(&slash_completion_score(left, &query))
    });
    unique
}

fn deduplicate_candidates(
    candidates: impl IntoIterator<Item = CompletionCandidate>,
) -> Vec<CompletionCandidate> {
    let mut seen = BTreeMap::<String, ()>::new();
    candidates
        .into_iter()
        .filter(|candidate| seen.insert(candidate.label.clone(), ()).is_none())
        .collect()
}

fn slash_completion_score(candidate: &CompletionCandidate, query: &str) -> Option<i64> {
    let label = candidate.label.trim_start_matches('/');
    let boost = match candidate.label.as_str() {
        "/help" => 200,
        "/config" => 100,
        _ => 0,
    };
    fuzzy_match_score(query, label).map(|score| score.saturating_add(boost))
}

fn slash_token(text: &str, cursor_byte: usize) -> Option<(Range<usize>, String)> {
    if !text.starts_with('/') || cursor_byte > text.len() || !text.is_char_boundary(cursor_byte) {
        return None;
    }
    let end_byte = text.find(' ').unwrap_or(text.len());
    let query_end = cursor_byte.min(end_byte);
    let head_word = &text[1..query_end.max(1)];
    let word_end = text.find(char::is_whitespace).unwrap_or(text.len());
    Some((
        0..grapheme_count(&text[..word_end]),
        format!("/{head_word}"),
    ))
}

pub(crate) fn active_token(editor: &PromptEditor) -> Option<(Range<usize>, String)> {
    let text = editor.text();
    let cursor_byte = editor.cursor_byte();
    if text.starts_with('/') {
        return slash_token(text, cursor_byte);
    }
    if !editor.has_mention_syntax() {
        return None;
    }
    let before_cursor = &text[..cursor_byte];
    let start_byte = before_cursor.rfind('@')?;
    let query = &text[start_byte..cursor_byte];
    if query.contains(' ') {
        return None;
    }
    Some((
        grapheme_count(&text[..start_byte])..grapheme_count(&text[..cursor_byte]),
        query.to_owned(),
    ))
}

pub(crate) fn prompt_candidates_in(
    index: &PathIndex,
    workspace: &Path,
    query: &str,
    command_context: &CommandContext,
) -> Result<Vec<CompletionCandidate>, InputError> {
    if query.starts_with('/') {
        return Ok(command_aliases_in(command_context)
            .map(|command| CompletionCandidate {
                id: format!("command:{command}"),
                kind: CompletionKind::SlashCommand,
                label: command.to_owned(),
                insertion: command.to_owned(),
                description: command_description(command, command_context).to_owned(),
            })
            .collect());
    }

    let Some(raw_query) = query.strip_prefix('@') else {
        return Ok(Vec::new());
    };
    index.completer_candidates(workspace, raw_query)
}

#[cfg(test)]
mod completion_tests;
