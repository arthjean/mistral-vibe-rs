use std::path::PathBuf;

use crate::events::{
    EngineEvent, EventEnvelope, LifecycleState, ModelMessage, ProjectionReducer, ProjectionSnapshot,
};
use crate::provider::Usage;

use super::{
    EngineError, EngineLimits, EventObserver, ModelCallStats, SessionStats, ToolCallTally,
    TranscriptSink, TurnStopReason,
};

pub(super) struct TurnLedger {
    pub(super) usage: Usage,
    pub(super) context_tokens: u64,
    pub(super) price_micros: u64,
    pub(super) steps: u32,
    pub(super) last_call: Option<ModelCallStats>,
    tool_calls: ToolCallTally,
}

impl TurnLedger {
    pub(super) fn new(baseline: &SessionStats, limits: &EngineLimits) -> Self {
        Self {
            price_micros: total_price_micros(&baseline.usage, limits),
            usage: baseline.usage.clone(),
            context_tokens: baseline.context_tokens,
            steps: baseline.steps,
            last_call: baseline.last_call.clone(),
            tool_calls: baseline.tool_calls,
        }
    }

    pub(super) fn session_stats(&self, turn_calls: ToolCallTally) -> SessionStats {
        SessionStats {
            usage: self.usage.clone(),
            context_tokens: self.context_tokens,
            steps: self.steps,
            last_call: self.last_call.clone(),
            tool_calls: self.tool_calls.plus(turn_calls),
        }
    }

    pub(super) fn count_user_message(&mut self) {
        self.steps = self.steps.saturating_add(1);
    }

    pub(super) fn count_step(&mut self) {
        self.steps = self.steps.saturating_add(1);
    }

    pub(super) fn record_completion(&mut self, usage: &Usage, limits: &EngineLimits) {
        self.context_tokens = usage.input_tokens.saturating_add(usage.output_tokens);
        self.usage.input_tokens = self.usage.input_tokens.saturating_add(usage.input_tokens);
        self.usage.output_tokens = self.usage.output_tokens.saturating_add(usage.output_tokens);
        self.usage.cached_tokens = self.usage.cached_tokens.saturating_add(usage.cached_tokens);
        self.price_micros = total_price_micros(&self.usage, limits);
    }

    pub(super) fn record_compaction(
        &mut self,
        usage: &Usage,
        limits: &EngineLimits,
        replaced: bool,
    ) {
        self.usage.input_tokens = self.usage.input_tokens.saturating_add(usage.input_tokens);
        self.usage.output_tokens = self.usage.output_tokens.saturating_add(usage.output_tokens);
        self.usage.cached_tokens = self.usage.cached_tokens.saturating_add(usage.cached_tokens);
        self.price_micros = total_price_micros(&self.usage, limits);
        if replaced {
            self.context_tokens = 0;
        }
    }
}

pub(super) struct TurnRecorder<'a> {
    observer: &'a dyn EventObserver,
    reducer: ProjectionReducer,
    events: Vec<EventEnvelope>,
    next_event_id: u64,
    working_directory: Option<PathBuf>,
    model_call_ids: (String, String),
    tool_calls: ToolCallTally,
}

impl<'a> TurnRecorder<'a> {
    pub(super) fn new(
        observer: &'a dyn EventObserver,
        session_id: impl Into<String>,
        turn_id: Option<&str>,
        working_directory: Option<PathBuf>,
    ) -> Self {
        let session_id = session_id.into();
        Self {
            observer,
            reducer: turn_id.map_or_else(
                || ProjectionReducer::new(&session_id),
                |turn_id| ProjectionReducer::for_turn(&session_id, turn_id),
            ),
            events: Vec::new(),
            next_event_id: 1,
            working_directory,
            model_call_ids: (String::new(), String::new()),
            tool_calls: ToolCallTally::default(),
        }
    }

    pub(super) fn open_model_call(&mut self) -> (String, String) {
        self.model_call_ids = (crate::session_id::uuid_v4(), crate::session_id::uuid_v4());
        self.model_call_ids.clone()
    }

    pub(super) fn model_call_entries(&self) -> (Option<String>, Option<String>) {
        let published = |id: &str| {
            (!id.is_empty()
                && self
                    .state()
                    .history
                    .iter()
                    .any(|entry| entry.metadata().id == id))
            .then(|| id.to_owned())
        };
        (
            published(&self.model_call_ids.0),
            published(&self.model_call_ids.1),
        )
    }

    pub(super) fn last_history_entry_id(&self) -> Option<String> {
        self.state()
            .history
            .last()
            .map(|entry| entry.metadata().id.clone())
    }

    pub(super) fn state(&self) -> &ProjectionSnapshot {
        self.reducer.state()
    }

    pub(super) fn last_entry_id(&self) -> Option<String> {
        let event_id = self.next_event_id.checked_sub(1)?;
        Some(self.state().turn_id.as_ref().map_or_else(
            || format!("entry-{event_id}"),
            |turn_id| format!("entry-{turn_id}-{event_id}"),
        ))
    }

    pub(super) fn has_callback(&self, callback_id: &str) -> bool {
        self.state().history.iter().any(|entry| {
            matches!(
                entry,
                crate::events::PublicHistoryEntry::Callback {
                    callback_id: projected,
                    ..
                } if projected == callback_id
            )
        })
    }

    pub(super) fn emit(&mut self, event: EngineEvent) -> Result<(), EngineError> {
        let envelope = EventEnvelope {
            session_id: self.state().session_id.clone(),
            turn_id: self.state().turn_id.clone(),
            emitted_at: crate::clock::now_millis(),
            working_directory: self.working_directory.clone(),
            event_id: self.next_event_id,
            event,
        };
        self.reducer.apply(&envelope)?;
        self.tool_calls.observe(&envelope.event);
        self.observer
            .observe(&envelope)
            .map_err(EngineError::Observation)?;
        self.events.push(envelope);
        self.next_event_id = self.next_event_id.saturating_add(1);
        Ok(())
    }

    pub(super) const fn tool_calls(&self) -> ToolCallTally {
        self.tool_calls
    }

    pub(super) fn finish(self) -> (Vec<EventEnvelope>, ProjectionSnapshot) {
        (self.events, self.reducer.into_state())
    }
}

pub(super) async fn persist(
    sink: &impl TranscriptSink,
    messages: &mut [ModelMessage],
    snapshot: &ProjectionSnapshot,
) -> Result<(), EngineError> {
    for message in messages.iter_mut() {
        message.ensure_identity();
    }
    sink.persist(messages, snapshot)
        .await
        .map_err(EngineError::Persistence)
}

pub(super) async fn persist_stats(
    sink: &impl TranscriptSink,
    stats: &SessionStats,
) -> Result<(), EngineError> {
    sink.persist_stats(stats)
        .await
        .map_err(EngineError::Persistence)
}

pub(super) fn total_price_micros(usage: &Usage, limits: &EngineLimits) -> u64 {
    priced_tokens(usage.input_tokens, limits.input_price_per_million_micros).saturating_add(
        priced_tokens(usage.output_tokens, limits.output_price_per_million_micros),
    )
}

pub(super) const fn lifecycle_for(reason: &TurnStopReason) -> LifecycleState {
    match reason {
        TurnStopReason::Complete
        | TurnStopReason::MaxSteps
        | TurnStopReason::TokenLimit
        | TurnStopReason::PriceLimit => LifecycleState::Completed,
        TurnStopReason::Cancelled => LifecycleState::Cancelled,
        TurnStopReason::Failed | TurnStopReason::Refusal | TurnStopReason::ResponseLength => {
            LifecycleState::Failed
        }
    }
}

pub(super) fn priced_tokens(tokens: u64, price_per_million_micros: u64) -> u64 {
    const MILLION: u128 = 1_000_000;
    u64::try_from(u128::from(tokens).saturating_mul(u128::from(price_per_million_micros)) / MILLION)
        .unwrap_or(u64::MAX)
}

pub(super) fn new_compaction_id() -> String {
    format!("compaction-{}", crate::session_id::random_hex::<16>())
}

pub(super) fn stop_message(reason: &TurnStopReason) -> &'static str {
    match reason {
        TurnStopReason::Complete => "Turn completed",
        TurnStopReason::MaxSteps => "Maximum turn steps reached",
        TurnStopReason::TokenLimit => "Token limit reached",
        TurnStopReason::PriceLimit => "Price limit reached",
        TurnStopReason::Refusal => "Provider refused the request",
        TurnStopReason::ResponseLength => {
            "The model's response exceeded the maximum output token limit."
        }
        TurnStopReason::Cancelled => "Turn cancelled",
        TurnStopReason::Failed => "Turn failed",
    }
}
