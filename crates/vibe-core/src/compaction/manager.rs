use std::path::PathBuf;
use std::sync::Arc;

use crate::events::{ModelMessage, ModelToolCall};
use crate::prompt::library::{UtilityPrompt, load_prompt};
use crate::provider::{
    AssistantMessage, ProviderInput, RequestLimits, ToolChoice, ToolDefinition, Usage,
};

use super::context::{
    COMPACT_USER_MESSAGE_MAX_TOKENS, collect_prior_user_messages, drop_oldest_round,
    extract_summary, render_compaction_context, select_model_context,
};
use super::{CompactionFailure, CompactionFailureReason};

pub const COMPACTION_OVERFLOW_RETRIES: u32 = 3;

pub const PLACEHOLDER_SUMMARY: &str = "(no summary was produced)";

const EXTRA_INSTRUCTIONS_HEADING: &str = "## Additional Instructions";
const TRANSCRIPT_HEADING: &str = "## Conversation Transcript";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionPrompts {
    pub request: String,
    pub fallback_system: String,
    pub summary_prefix: String,
}

impl CompactionPrompts {
    #[must_use]
    pub fn builtin() -> Self {
        Self {
            request: UtilityPrompt::Compact.text().to_owned(),
            fallback_system: UtilityPrompt::CompactSystem.text().to_owned(),
            summary_prefix: UtilityPrompt::CompactSummaryPrefix.text().to_owned(),
        }
    }
}

impl Default for CompactionPrompts {
    fn default() -> Self {
        Self::builtin()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompactionPromptResolution {
    Resolved(CompactionPrompts),
    Failed(String),
}

impl Default for CompactionPromptResolution {
    fn default() -> Self {
        Self::Resolved(CompactionPrompts::builtin())
    }
}

impl CompactionPromptResolution {
    pub const SETTING: &'static str = "compaction_prompt_id";

    #[must_use]
    pub fn resolve(prompt_id: &str, directories: &[PathBuf]) -> Self {
        match load_prompt(
            prompt_id,
            Self::SETTING,
            directories,
            &[UtilityPrompt::Compact],
        ) {
            Ok(request) => Self::Resolved(CompactionPrompts {
                request,
                ..CompactionPrompts::builtin()
            }),
            Err(error) => Self::Failed(error.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompactionPlan {
    pub prompts: CompactionPromptResolution,
    pub model: Option<String>,
    pub thinking: bool,
    pub tools: Vec<ToolDefinition>,
    pub tool_choice: Option<ToolChoice>,
    pub strict: bool,
    pub limits: RequestLimits,
    pub max_preserved_tokens: i64,
    pub session_id: Option<String>,
    pub requests: Option<SummaryRequests>,
}

pub trait SummaryRequestHook: Send + Sync {
    fn before_request(&self, input: &mut ProviderInput);
}

#[derive(Clone)]
pub struct SummaryRequests(pub Arc<dyn SummaryRequestHook>);

impl std::fmt::Debug for SummaryRequests {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("SummaryRequests")
    }
}

impl Default for CompactionPlan {
    fn default() -> Self {
        Self {
            prompts: CompactionPromptResolution::default(),
            model: None,
            thinking: false,
            tools: Vec::new(),
            tool_choice: None,
            strict: false,
            limits: RequestLimits::default(),
            max_preserved_tokens: COMPACT_USER_MESSAGE_MAX_TOKENS,
            session_id: None,
            requests: None,
        }
    }
}

impl CompactionPlan {
    pub fn prompts(&self) -> Result<&CompactionPrompts, CompactionFailure> {
        match &self.prompts {
            CompactionPromptResolution::Resolved(prompts) => Ok(prompts),
            CompactionPromptResolution::Failed(message) => {
                Err(CompactionFailure::from(message.clone()))
            }
        }
    }

    #[must_use]
    pub fn request_with(prompts: &CompactionPrompts, extra_instructions: &str) -> String {
        if extra_instructions.is_empty() {
            return prompts.request.clone();
        }
        format!(
            "{}\n\n{EXTRA_INSTRUCTIONS_HEADING}\n{extra_instructions}",
            prompts.request
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SummarizedCompaction {
    pub summary: String,
    pub messages: Vec<ModelMessage>,
    pub usage: Usage,
    pub failure: Option<CompactionFailureReason>,
}

pub async fn compact(
    provider: &dyn crate::engine::CompletionProvider,
    plan: &CompactionPlan,
    messages: &[ModelMessage],
    extra_instructions: &str,
) -> Result<SummarizedCompaction, CompactionFailure> {
    let prompts = plan.prompts()?;
    let mut cleaned = messages.to_vec();
    crate::events::fill_missing_tool_responses(&mut cleaned);
    let messages = cleaned.as_slice();
    let snapshot = select_model_context(messages);
    let preserved = collect_prior_user_messages(
        &snapshot,
        &prompts.summary_prefix,
        plan.max_preserved_tokens,
    );
    let request = CompactionPlan::request_with(prompts, extra_instructions);
    let mut usage = Usage::default();

    let summarized = summarize(provider, plan, prompts, &snapshot, &request, &mut usage).await;
    let (summary, failure) = match summarized {
        Ok(outcome) => outcome,
        Err(mut failure) => {
            failure.usage = usage;
            return Err(failure);
        }
    };

    let mut compacted = messages.to_vec();
    compacted.push(ModelMessage::compaction_envelope(
        render_compaction_context(&preserved, &summary),
    ));
    Ok(SummarizedCompaction {
        summary,
        messages: compacted,
        usage,
        failure,
    })
}

async fn summarize(
    provider: &dyn crate::engine::CompletionProvider,
    plan: &CompactionPlan,
    prompts: &CompactionPrompts,
    messages: &[ModelMessage],
    request: &str,
    usage: &mut Usage,
) -> Result<(String, Option<CompactionFailureReason>), CompactionFailure> {
    let (summary, working, reason) = primary(provider, plan, messages, request, usage).await?;
    if let Some(summary) = summary {
        return Ok((summary, None));
    }
    let reason = reason.unwrap_or(CompactionFailureReason::EmptySummary);

    if !plan.strict
        && let Some(recovered) = fallback(provider, plan, prompts, &working, request, usage).await?
    {
        return Ok((recovered, None));
    }
    if plan.strict {
        return Err(CompactionFailure::classified(
            reason,
            format!(
                "compaction did not produce a summary (reason={})",
                reason.label()
            ),
        ));
    }
    Ok((PLACEHOLDER_SUMMARY.to_owned(), Some(reason)))
}

async fn primary(
    provider: &dyn crate::engine::CompletionProvider,
    plan: &CompactionPlan,
    messages: &[ModelMessage],
    request: &str,
    usage: &mut Usage,
) -> Result<
    (
        Option<String>,
        Vec<ModelMessage>,
        Option<CompactionFailureReason>,
    ),
    CompactionFailure,
> {
    let (answer, working) = summarize_call(
        provider,
        plan,
        messages.to_vec(),
        &CallShape::Primary,
        request,
        usage,
    )
    .await?;
    if !answer.tool_calls.is_empty() {
        return Ok((None, working, Some(CompactionFailureReason::ToolCall)));
    }
    match extract_summary(&answer.text) {
        Some(summary) => Ok((Some(summary), working, None)),
        None => Ok((None, working, Some(CompactionFailureReason::EmptySummary))),
    }
}

async fn fallback(
    provider: &dyn crate::engine::CompletionProvider,
    plan: &CompactionPlan,
    prompts: &CompactionPrompts,
    history: &[ModelMessage],
    request: &str,
    usage: &mut Usage,
) -> Result<Option<String>, CompactionFailure> {
    let (answer, _) = summarize_call(
        provider,
        plan,
        history.to_vec(),
        &CallShape::Fallback {
            system: &prompts.fallback_system,
        },
        request,
        usage,
    )
    .await?;
    Ok(extract_summary(&answer.text))
}

enum CallShape<'a> {
    Primary,
    Fallback { system: &'a str },
}

async fn summarize_call(
    provider: &dyn crate::engine::CompletionProvider,
    plan: &CompactionPlan,
    mut working: Vec<ModelMessage>,
    shape: &CallShape<'_>,
    request: &str,
    usage: &mut Usage,
) -> Result<(AssistantMessage, Vec<ModelMessage>), CompactionFailure> {
    let mut tries_left = COMPACTION_OVERFLOW_RETRIES;
    loop {
        let mut input = build_input(plan, shape, &working, request);
        if let Some(SummaryRequests(hook)) = &plan.requests {
            hook.before_request(&mut input);
        }
        match provider.complete(&input).await {
            Ok(answer) => {
                usage.input_tokens = usage.input_tokens.saturating_add(answer.usage.input_tokens);
                usage.output_tokens = usage
                    .output_tokens
                    .saturating_add(answer.usage.output_tokens);
                return Ok((answer, working));
            }
            Err(error) if error.is_context_overflow() => match drop_oldest_round(&working) {
                Some(trimmed) if tries_left > 0 => {
                    working = trimmed;
                    tries_left -= 1;
                }
                _ => {
                    return Err(CompactionFailure::from(error.to_string()));
                }
            },
            Err(error) => return Err(CompactionFailure::from(error.to_string())),
        }
    }
}

fn build_input(
    plan: &CompactionPlan,
    shape: &CallShape<'_>,
    working: &[ModelMessage],
    request: &str,
) -> ProviderInput {
    let (messages, tools, tool_choice, thinking) = match shape {
        CallShape::Primary => {
            let mut messages = working.to_vec();
            messages.push(ModelMessage::user(request.to_owned()));
            (
                messages,
                plan.tools.clone(),
                plan.tool_choice.clone(),
                plan.thinking,
            )
        }
        CallShape::Fallback { system } => (
            vec![
                ModelMessage::System {
                    content: (*system).to_owned(),
                },
                ModelMessage::user(format!(
                    "{request}\n\n{TRANSCRIPT_HEADING}\n{}",
                    render_transcript(working)
                )),
            ],
            Vec::new(),
            None,
            false,
        ),
    };
    ProviderInput {
        dialect: Default::default(),
        turn_id: None,
        session_id: plan.session_id.clone(),
        model_override: plan.model.clone(),
        model: None,
        messages,
        stream: false,
        images: Vec::new(),
        tools,
        tool_choice,
        thinking,
        reasoning_effort: None,
        headers: std::collections::BTreeMap::new(),
        limits: plan.limits.clone(),
        metadata: std::collections::BTreeMap::from([(
            "operation".to_owned(),
            "session_compaction".to_owned(),
        )]),
    }
}

#[must_use]
pub fn render_transcript(messages: &[ModelMessage]) -> String {
    let mut blocks: Vec<String> = Vec::new();
    for message in messages {
        if matches!(message, ModelMessage::System { .. }) {
            continue;
        }
        let mut parts: Vec<String> = Vec::new();
        let text = message.content().trim();
        if !text.is_empty() {
            parts.push(text.to_owned());
        }
        for call in tool_calls_of(message) {
            parts.push(format!("[calls {}({})]", call.name, call.arguments));
        }
        if parts.is_empty() {
            continue;
        }
        blocks.push(format!("### {}\n{}", role_label(message), parts.join("\n")));
    }
    blocks.join("\n\n")
}

fn tool_calls_of(message: &ModelMessage) -> &[ModelToolCall] {
    match message {
        ModelMessage::Assistant { tool_calls, .. } => tool_calls,
        _ => &[],
    }
}

const fn role_label(message: &ModelMessage) -> &'static str {
    match message {
        ModelMessage::System { .. } => "system",
        ModelMessage::User { .. } => "user",
        ModelMessage::Assistant { .. } => "assistant",
        ModelMessage::Tool { .. } => "tool",
    }
}
