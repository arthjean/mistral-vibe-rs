use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::{
    CompactionFuture, PersistenceFuture, ProviderFuture, ProviderStreamFuture, SessionStats,
    ToolFuture, ToolStreamSink,
};
use crate::compaction::CompactionFailure;
use crate::events::{
    EventEnvelope, ModelMessage, ProjectionSnapshot, RemoteToolOrigin, SessionHandoffCause,
};
use crate::llm::retry::{RetryObserver, RetryReason};
use crate::provider::{
    AssistantMessage, ModelCallDescriptor, ProviderChunk, ProviderInput, ProviderStream,
};
use crate::storage::{SessionMetadata, SessionStore};
use crate::sync;

pub trait CompletionProvider: Send + Sync {
    fn complete<'a>(&'a self, input: &'a ProviderInput) -> ProviderFuture<'a>;

    fn model(&self) -> Option<&str> {
        None
    }

    fn call_descriptor(&self) -> Option<ModelCallDescriptor> {
        None
    }

    fn traces_model_calls(&self) -> bool {
        true
    }

    fn stream_observed<'a>(
        &'a self,
        input: &'a ProviderInput,
        _retries: &'a (dyn RetryObserver + 'a),
    ) -> ProviderStreamFuture<'a> {
        self.stream(input)
    }

    fn stream<'a>(&'a self, input: &'a ProviderInput) -> ProviderStreamFuture<'a> {
        Box::pin(async move { Ok(chunks_of(self.complete(input).await?)) })
    }
}

#[must_use]
pub fn chunks_of(message: AssistantMessage) -> ProviderStream<'static> {
    let mut chunks = Vec::new();
    if let Some(reasoning) = message.reasoning {
        chunks.push(ProviderChunk::Reasoning { text: reasoning });
    }
    chunks.extend(
        message
            .reasoning_payloads
            .into_iter()
            .map(|payload| ProviderChunk::ReasoningPayload { payload }),
    );
    chunks.push(ProviderChunk::Text { text: message.text });
    chunks.extend(
        message
            .tool_calls
            .into_iter()
            .map(|call| ProviderChunk::ToolCall {
                id: call.id,
                name: call.name,
                arguments: call.arguments,
            }),
    );
    chunks.push(ProviderChunk::Usage {
        input_tokens: message.usage.input_tokens,
        output_tokens: message.usage.output_tokens,
        cached_tokens: message.usage.cached_tokens,
    });
    if let Some(message) = message.refusal {
        chunks.push(ProviderChunk::Refusal { message });
    }
    chunks.push(ProviderChunk::Stop {
        reason: message.stop_reason,
    });
    ProviderStream {
        correlation_id: message.correlation_id,
        chunks: Box::pin(futures_util::stream::iter(chunks.into_iter().map(Ok))),
    }
}

impl<P> CompletionProvider for Arc<P>
where
    P: CompletionProvider + ?Sized,
{
    fn complete<'a>(&'a self, input: &'a ProviderInput) -> ProviderFuture<'a> {
        (**self).complete(input)
    }

    fn stream<'a>(&'a self, input: &'a ProviderInput) -> ProviderStreamFuture<'a> {
        (**self).stream(input)
    }

    fn stream_observed<'a>(
        &'a self,
        input: &'a ProviderInput,
        retries: &'a (dyn RetryObserver + 'a),
    ) -> ProviderStreamFuture<'a> {
        (**self).stream_observed(input, retries)
    }

    fn model(&self) -> Option<&str> {
        (**self).model()
    }

    fn call_descriptor(&self) -> Option<ModelCallDescriptor> {
        (**self).call_descriptor()
    }

    fn traces_model_calls(&self) -> bool {
        (**self).traces_model_calls()
    }
}

pub(super) struct ChannelRetrySink {
    pub(super) reasons: mpsc::UnboundedSender<RetryReason>,
}

impl RetryObserver for ChannelRetrySink {
    fn retrying(&self, reason: &RetryReason) {
        let _ = self.reasons.send(reason.clone());
    }
}

pub trait ToolExecutor: Send + Sync {
    fn remote_origin(&self, _name: &str) -> Option<RemoteToolOrigin> {
        None
    }

    fn publishes(&self, _name: &str) -> bool {
        true
    }

    fn prepare_arguments(&self, _name: &str, arguments: &str) -> Result<serde_json::Value, String> {
        serde_json::from_str(arguments).map_err(|error| format!("invalid tool arguments: {error}"))
    }

    fn execute<'a>(&'a self, name: &'a str, arguments: &'a str) -> ToolFuture<'a>;

    fn execute_stream<'a>(
        &'a self,
        name: &'a str,
        arguments: &'a str,
        _output: ToolStreamSink,
    ) -> ToolFuture<'a> {
        self.execute(name, arguments)
    }

    fn execute_call<'a>(
        &'a self,
        _call_id: &'a str,
        name: &'a str,
        arguments: &'a str,
        output: ToolStreamSink,
    ) -> ToolFuture<'a> {
        self.execute_stream(name, arguments, output)
    }
}

pub trait Compactor: Send + Sync {
    fn compact<'a>(
        &'a self,
        current_session_id: &'a str,
        messages: &'a [ModelMessage],
    ) -> CompactionFuture<'a>;

    fn compact_reporting<'a>(
        &'a self,
        current_session_id: &'a str,
        messages: &'a [ModelMessage],
        requests: crate::compaction::manager::SummaryRequests,
    ) -> CompactionFuture<'a> {
        drop(requests);
        self.compact(current_session_id, messages)
    }

    fn cleared_session_id(&self, current_session_id: &str) -> Result<String, String>;
}

pub trait TranscriptSink: Send + Sync {
    fn persist<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        snapshot: &'a ProjectionSnapshot,
    ) -> PersistenceFuture<'a>;

    fn persist_stats<'a>(&'a self, _stats: &'a SessionStats) -> PersistenceFuture<'a> {
        Box::pin(async { Ok(()) })
    }

    fn record_agent(&self, _profile: &serde_json::Value) {}
}

pub trait EventObserver: Send + Sync {
    fn observe(&self, event: &EventEnvelope) -> Result<(), String>;
}

pub struct CompositeEventObserver {
    primary: Arc<dyn EventObserver>,
    secondary: Arc<dyn EventObserver>,
}

impl CompositeEventObserver {
    #[must_use]
    pub fn new(primary: Arc<dyn EventObserver>, secondary: Arc<dyn EventObserver>) -> Self {
        Self { primary, secondary }
    }
}

impl EventObserver for CompositeEventObserver {
    fn observe(&self, event: &EventEnvelope) -> Result<(), String> {
        self.primary.observe(event)?;
        self.secondary.observe(event)
    }
}

#[derive(Debug, Clone, Default)]
pub struct NoopEventObserver;

impl EventObserver for NoopEventObserver {
    fn observe(&self, _event: &EventEnvelope) -> Result<(), String> {
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub struct NoTools;

impl ToolExecutor for NoTools {
    fn execute<'a>(&'a self, name: &'a str, _arguments: &'a str) -> ToolFuture<'a> {
        Box::pin(async move { Err(format!("tool `{name}` is unavailable")) })
    }
}

#[derive(Debug, Clone, Default)]
pub struct RejectCompaction;

impl Compactor for RejectCompaction {
    fn compact<'a>(
        &'a self,
        _current_session_id: &'a str,
        _messages: &'a [ModelMessage],
    ) -> CompactionFuture<'a> {
        Box::pin(async { Err(CompactionFailure::from("compaction is unavailable")) })
    }

    fn cleared_session_id(&self, _current_session_id: &str) -> Result<String, String> {
        Err("context clearing is unavailable".to_owned())
    }
}

#[derive(Debug, Clone, Default)]
pub struct NoopTranscriptSink;

impl TranscriptSink for NoopTranscriptSink {
    fn persist<'a>(
        &'a self,
        _messages: &'a [ModelMessage],
        _snapshot: &'a ProjectionSnapshot,
    ) -> PersistenceFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

impl<S: TranscriptSink> TranscriptSink for Option<S> {
    fn persist<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        snapshot: &'a ProjectionSnapshot,
    ) -> PersistenceFuture<'a> {
        match self {
            Some(sink) => sink.persist(messages, snapshot),
            None => Box::pin(async { Ok(()) }),
        }
    }

    fn persist_stats<'a>(&'a self, stats: &'a SessionStats) -> PersistenceFuture<'a> {
        match self {
            Some(sink) => sink.persist_stats(stats),
            None => Box::pin(async { Ok(()) }),
        }
    }

    fn record_agent(&self, profile: &serde_json::Value) {
        if let Some(sink) = self {
            sink.record_agent(profile);
        }
    }
}

pub struct SessionTranscriptSink {
    store: SessionStore,
    metadata: Mutex<SessionMetadata>,
    pricing: (f64, f64, Option<f64>),
}

impl SessionTranscriptSink {
    #[must_use]
    pub fn new(store: SessionStore, metadata: SessionMetadata) -> Self {
        Self {
            store,
            metadata: Mutex::new(metadata),
            pricing: (0.0, 0.0, None),
        }
    }

    #[must_use]
    pub const fn with_pricing(mut self, pricing: (f64, f64, Option<f64>)) -> Self {
        self.pricing = pricing;
        self
    }
}

#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn session_token_cost(
    prompt_tokens: u64,
    completion_tokens: u64,
    cached_tokens: u64,
    (input_price, output_price, cached_price): (f64, f64, Option<f64>),
) -> f64 {
    let cached = cached_tokens.min(prompt_tokens);
    let input_cost = (prompt_tokens - cached) as f64 * input_price
        + cached as f64 * cached_price.unwrap_or(input_price);
    (input_cost + completion_tokens as f64 * output_price) / 1_000_000.0
}

#[allow(clippy::cast_precision_loss)]
fn stats_record(
    stats: &SessionStats,
    (input_price, output_price, cached_price): (f64, f64, Option<f64>),
) -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::json;
    let call = stats.last_call.clone().unwrap_or_default();
    let seconds = call.duration_ms as f64 / 1_000.0;
    let tokens_per_second = if seconds > 0.0 && call.completion_tokens > 0 {
        call.completion_tokens as f64 / seconds
    } else {
        0.0
    };
    let usage = &stats.usage;
    let cost = session_token_cost(
        usage.input_tokens,
        usage.output_tokens,
        usage.cached_tokens,
        (input_price, output_price, cached_price),
    );
    let tools = stats.tool_calls;
    vec![
        ("steps", json!(stats.steps)),
        ("session_prompt_tokens", json!(usage.input_tokens)),
        ("session_completion_tokens", json!(usage.output_tokens)),
        ("session_cached_tokens", json!(usage.cached_tokens)),
        ("tool_calls_agreed", json!(tools.agreed)),
        ("tool_calls_rejected", json!(tools.rejected)),
        ("tool_calls_hook_denied", json!(tools.hook_denied)),
        ("tool_calls_failed", json!(tools.failed)),
        ("tool_calls_succeeded", json!(tools.succeeded)),
        ("context_tokens", json!(stats.context_tokens)),
        ("last_turn_prompt_tokens", json!(call.prompt_tokens)),
        ("last_turn_completion_tokens", json!(call.completion_tokens)),
        ("last_turn_cached_tokens", json!(call.cached_tokens)),
        ("last_turn_duration", json!(seconds)),
        ("tokens_per_second", json!(tokens_per_second)),
        ("input_price_per_million", json!(input_price)),
        ("output_price_per_million", json!(output_price)),
        ("cached_input_price_per_million", json!(cached_price)),
        (
            "session_total_llm_tokens",
            json!(usage.input_tokens.saturating_add(usage.output_tokens)),
        ),
        (
            "last_turn_total_tokens",
            json!(call.prompt_tokens.saturating_add(call.completion_tokens)),
        ),
        ("session_cost", json!(cost)),
    ]
}

impl TranscriptSink for SessionTranscriptSink {
    fn record_agent(&self, profile: &serde_json::Value) {
        let mut metadata = sync::lock(&self.metadata);
        metadata.agent_profile = Some(profile.clone());
        let _ = self.store.update_metadata(&metadata);
    }

    fn persist<'a>(
        &'a self,
        messages: &'a [ModelMessage],
        snapshot: &'a ProjectionSnapshot,
    ) -> PersistenceFuture<'a> {
        Box::pin(async move {
            let persisted_at = crate::clock::now_millis();
            let mut metadata = sync::lock(&self.metadata);
            if snapshot.session_id != metadata.id {
                let handoff = self
                    .store
                    .handoff_messages(
                        &metadata,
                        &snapshot.session_id,
                        messages,
                        persisted_at,
                        !matches!(
                            snapshot.handoff_cause,
                            Some(SessionHandoffCause::ContextCleared { .. })
                        ),
                    )
                    .map_err(|error| error.to_string())?;
                *metadata = handoff;
                return Ok(());
            }
            let non_system: Vec<&ModelMessage> = messages
                .iter()
                .filter(|message| !matches!(message, ModelMessage::System { .. }))
                .collect();
            if !SessionStore::extends_persisted_log(&metadata, &non_system)
                .map_err(|error| error.to_string())?
            {
                return self
                    .store
                    .replace_messages(&mut metadata, messages, persisted_at)
                    .map_err(|error| error.to_string());
            }
            let persisted = usize::try_from(metadata.message_count).unwrap_or(usize::MAX);
            let pending: Vec<ModelMessage> = messages
                .iter()
                .find(|message| matches!(message, ModelMessage::System { .. }))
                .into_iter()
                .chain(non_system.into_iter().skip(persisted))
                .cloned()
                .collect();
            self.store
                .append_messages(&mut metadata, &pending, persisted_at)
                .map_err(|error| error.to_string())
        })
    }

    fn persist_stats<'a>(&'a self, stats: &'a SessionStats) -> PersistenceFuture<'a> {
        Box::pin(async move {
            let mut metadata = sync::lock(&self.metadata);
            for (key, value) in stats_record(stats, self.pricing) {
                metadata.statistics.insert(key.to_owned(), value);
            }
            self.store
                .update_metadata(&metadata)
                .map_err(|error| error.to_string())
        })
    }
}
