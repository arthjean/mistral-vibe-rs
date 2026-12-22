use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};

use crate::engine::{EngineLimits, SessionStats, TurnStopReason};
use crate::events::ModelMessage;
use crate::pycompat;
use crate::sync;
use crate::workspace::WARNING_TAG;

#[cfg(test)]
mod middleware_tests;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MiddlewareAction {
    #[default]
    Continue,
    Stop,
    Compact,
    InjectMessage,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ResetReason {
    #[default]
    Stop,
    Compact,
}

pub const DEFAULT_COMPACTION_PROMPT_ID: &str = "compact";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CompactionSettings {
    pub auto_compact_threshold: u64,
    pub compaction_model: Option<String>,
    pub compaction_model_alias: Option<String>,
    pub compaction_prompt_id: String,
    pub context_warnings: bool,
    pub raise_on_compaction_failure: bool,
}

impl Default for CompactionSettings {
    fn default() -> Self {
        Self {
            auto_compact_threshold: 0,
            compaction_model: None,
            compaction_model_alias: None,
            compaction_prompt_id: DEFAULT_COMPACTION_PROMPT_ID.to_owned(),
            context_warnings: false,
            raise_on_compaction_failure: false,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ConversationContext<'a> {
    pub messages: &'a [ModelMessage],
    pub stats: &'a SessionStats,
    pub price_micros: u64,
    pub compaction: &'a CompactionSettings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MiddlewareResult {
    pub action: MiddlewareAction,
    pub message: Option<String>,
    pub reason: Option<String>,
    pub stop_reason: Option<TurnStopReason>,
}

impl MiddlewareResult {
    #[must_use]
    pub fn proceed() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn stop(reason: impl Into<String>, stop_reason: TurnStopReason) -> Self {
        Self {
            action: MiddlewareAction::Stop,
            message: None,
            reason: Some(reason.into()),
            stop_reason: Some(stop_reason),
        }
    }

    #[must_use]
    pub fn compact() -> Self {
        Self {
            action: MiddlewareAction::Compact,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn inject(message: impl Into<String>) -> Self {
        Self {
            action: MiddlewareAction::InjectMessage,
            message: Some(message.into()),
            reason: None,
            stop_reason: None,
        }
    }
}

pub trait ConversationMiddleware: Send + Sync {
    fn before_turn(&self, context: &ConversationContext<'_>) -> MiddlewareResult;

    fn reset(&self, _reset_reason: ResetReason) {}
}

#[derive(Debug, Clone, Copy)]
pub struct TurnLimitMiddleware {
    max_turns: i64,
}

impl TurnLimitMiddleware {
    #[must_use]
    pub fn new(max_turns: i64) -> Self {
        Self { max_turns }
    }
}

impl ConversationMiddleware for TurnLimitMiddleware {
    fn before_turn(&self, context: &ConversationContext<'_>) -> MiddlewareResult {
        if i64::from(context.stats.steps) > self.max_turns {
            return MiddlewareResult::stop(
                format!("Turn limit of {} reached", self.max_turns),
                TurnStopReason::MaxSteps,
            );
        }
        MiddlewareResult::proceed()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PriceLimitMiddleware {
    max_price_micros: i64,
}

impl PriceLimitMiddleware {
    #[must_use]
    pub fn new(max_price_micros: i64) -> Self {
        Self { max_price_micros }
    }
}

impl ConversationMiddleware for PriceLimitMiddleware {
    fn before_turn(&self, context: &ConversationContext<'_>) -> MiddlewareResult {
        if i128::from(context.price_micros) > i128::from(self.max_price_micros) {
            return MiddlewareResult::stop(
                format!(
                    "Price limit exceeded: ${} > ${}",
                    dollars(i128::from(context.price_micros), 4),
                    dollars(i128::from(self.max_price_micros), 2)
                ),
                TurnStopReason::PriceLimit,
            );
        }
        MiddlewareResult::proceed()
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TokenLimitMiddleware {
    max_total_tokens: i64,
}

impl TokenLimitMiddleware {
    #[must_use]
    pub fn new(max_total_tokens: i64) -> Self {
        Self { max_total_tokens }
    }
}

impl ConversationMiddleware for TokenLimitMiddleware {
    fn before_turn(&self, context: &ConversationContext<'_>) -> MiddlewareResult {
        let spent = context
            .stats
            .usage
            .input_tokens
            .saturating_add(context.stats.usage.output_tokens);
        if i128::from(spent) > i128::from(self.max_total_tokens) {
            return MiddlewareResult::stop(
                format!(
                    "Token limit exceeded: {} > {}",
                    pycompat::thousands(spent),
                    pycompat::thousands(self.max_total_tokens)
                ),
                TurnStopReason::TokenLimit,
            );
        }
        MiddlewareResult::proceed()
    }
}

fn dollars(micros: i128, precision: usize) -> String {
    #[allow(clippy::cast_precision_loss)]
    let value = micros as f64 / 1_000_000.0;
    format!("{value:.precision$}")
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AutoCompactMiddleware;

impl ConversationMiddleware for AutoCompactMiddleware {
    fn before_turn(&self, context: &ConversationContext<'_>) -> MiddlewareResult {
        let threshold = context.compaction.auto_compact_threshold;
        if threshold > 0 && context.stats.context_tokens >= threshold {
            return MiddlewareResult::compact();
        }
        MiddlewareResult::proceed()
    }
}

pub const CONTEXT_WARNING_FRACTION: f64 = 0.5;

pub struct ContextWarningMiddleware {
    fraction: f64,
    warned: AtomicBool,
}

impl std::fmt::Debug for ContextWarningMiddleware {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ContextWarningMiddleware")
            .field("fraction", &self.fraction)
            .field("warned", &self.warned.load(Ordering::SeqCst))
            .finish()
    }
}

impl Default for ContextWarningMiddleware {
    fn default() -> Self {
        Self::new(CONTEXT_WARNING_FRACTION)
    }
}

impl ContextWarningMiddleware {
    #[must_use]
    pub fn new(fraction: f64) -> Self {
        Self {
            fraction,
            warned: AtomicBool::new(false),
        }
    }
}

impl ConversationMiddleware for ContextWarningMiddleware {
    fn before_turn(&self, context: &ConversationContext<'_>) -> MiddlewareResult {
        if self.warned.load(Ordering::SeqCst) {
            return MiddlewareResult::proceed();
        }
        let window = context.compaction.auto_compact_threshold;
        if window == 0 {
            return MiddlewareResult::proceed();
        }
        let used = context.stats.context_tokens;
        #[expect(
            clippy::cast_precision_loss,
            reason = "the comparison the reference makes is the same float product"
        )]
        let trigger = window as f64 * self.fraction;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a token count large enough to lose precision is far past any window"
        )]
        let used_exactly = used as f64;
        if used_exactly < trigger {
            return MiddlewareResult::proceed();
        }
        self.warned.store(true, Ordering::SeqCst);
        #[expect(
            clippy::cast_precision_loss,
            reason = "the percentage the reference reports is the same float ratio"
        )]
        let window_exactly = window as f64;
        let percentage = used_exactly / window_exactly * 100.0;
        MiddlewareResult::inject(format!(
            "<{WARNING_TAG}>This conversation has consumed {percentage:.0}% of its context \
             window: {used} tokens of {window}. It is compacted once the window is full, so \
             record anything that has to survive that.</{WARNING_TAG}>"
        ))
    }

    fn reset(&self, reset_reason: ResetReason) {
        if matches!(reset_reason, ResetReason::Compact) {
            self.warned.store(false, Ordering::SeqCst);
        }
    }
}

#[derive(Debug, Default)]
pub struct PlanAgentMiddleware {
    active: AtomicBool,
    was_active: AtomicBool,
    reminder: std::sync::Mutex<String>,
}

impl PlanAgentMiddleware {
    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::SeqCst);
    }

    pub fn set_reminder(&self, reminder: String) {
        *sync::lock(&self.reminder) = reminder;
    }
}

#[must_use]
pub fn plan_agent_reminder(
    plan_file: &str,
    has_ask_user_question: bool,
    has_exit_plan_mode: bool,
) -> String {
    let mut steps =
        vec!["Investigate the request with read-only tools only (grep, read_file and the like)."];
    if has_ask_user_question {
        steps.push(
            "Where a requirement or the approach is unclear, settle it with ask_user_question \
             before the plan is final.",
        );
    }
    steps.push("Record the plan in the plan file named above.");
    steps.push(if has_exit_plan_mode {
        "Once the plan is final, call exit_plan_mode so the user can approve it and implementation \
         can begin."
    } else {
        "Once the plan is final, show it to the user and ask them to change modes if they approve \
         it."
    });
    let numbered = steps
        .iter()
        .enumerate()
        .map(|(index, step)| format!("{}. {step}", index + 1))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "<{WARNING_TAG}>You are in plan mode. Change nothing: no edits other than to the plan \
         file below or inside your scratchpad, no tool that is not read-only, no configuration \
         change and no commit. This overrides every other instruction.\n\n## The plan file\n\
         Write the plan to {plan_file} with write_file and edit, growing it step by step as your \
         thinking moves. No other file may be edited, so create it early and keep it current.\n\n\
         ## Steps\n{numbered}</{WARNING_TAG}>"
    )
}

#[must_use]
pub fn plan_agent_exit() -> String {
    format!(
        "<{WARNING_TAG}>Plan mode is over. Carry out the plan if one is ready; either way, the \
         editing tools are available again.</{WARNING_TAG}>"
    )
}

impl ConversationMiddleware for PlanAgentMiddleware {
    fn before_turn(&self, _context: &ConversationContext<'_>) -> MiddlewareResult {
        let active = self.active.load(Ordering::SeqCst);
        let was_active = self.was_active.swap(active, Ordering::SeqCst);
        match (was_active, active) {
            (true, false) => MiddlewareResult::inject(plan_agent_exit()),
            (false, true) => MiddlewareResult::inject(sync::lock(&self.reminder).clone()),
            _ => MiddlewareResult::proceed(),
        }
    }

    fn reset(&self, reset_reason: ResetReason) {
        if matches!(reset_reason, ResetReason::Compact) {
            self.was_active.store(false, Ordering::SeqCst);
        }
    }
}

#[derive(Clone, Default)]
pub struct MiddlewarePipeline {
    middlewares: Vec<Arc<dyn ConversationMiddleware>>,
}

impl std::fmt::Debug for MiddlewarePipeline {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MiddlewarePipeline")
            .field("middlewares", &self.middlewares.len())
            .finish()
    }
}

impl MiddlewarePipeline {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn from_limits(limits: &EngineLimits) -> Self {
        let mut pipeline = Self::new();
        if limits.max_steps != i64::MAX {
            pipeline.add(Arc::new(TurnLimitMiddleware::new(limits.max_steps)));
        }
        if limits.max_price_micros != i64::MAX {
            pipeline.add(Arc::new(PriceLimitMiddleware::new(limits.max_price_micros)));
        }
        if limits.max_total_tokens != i64::MAX {
            pipeline.add(Arc::new(TokenLimitMiddleware::new(limits.max_total_tokens)));
        }
        pipeline
    }

    pub fn add(&mut self, middleware: Arc<dyn ConversationMiddleware>) -> &mut Self {
        self.middlewares.push(middleware);
        self
    }

    pub fn clear(&mut self) {
        self.middlewares.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.middlewares.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.middlewares.is_empty()
    }

    pub fn reset(&self, reset_reason: ResetReason) {
        for middleware in &self.middlewares {
            middleware.reset(reset_reason);
        }
    }

    #[must_use]
    pub fn before_turn(&self, context: &ConversationContext<'_>) -> MiddlewareResult {
        let mut injected: Vec<String> = Vec::new();
        for middleware in &self.middlewares {
            let result = middleware.before_turn(context);
            match result.action {
                MiddlewareAction::InjectMessage => {
                    if let Some(message) = result.message.filter(|message| !message.is_empty()) {
                        injected.push(message);
                    }
                }
                MiddlewareAction::Stop | MiddlewareAction::Compact => return result,
                MiddlewareAction::Continue => {}
            }
        }
        if injected.is_empty() {
            return MiddlewareResult::proceed();
        }
        MiddlewareResult::inject(injected.join("\n\n"))
    }
}
