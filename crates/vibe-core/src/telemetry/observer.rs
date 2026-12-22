use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use super::*;
use crate::compaction::CompactionStatus;
use crate::engine::EventObserver;
use crate::events::{EngineEvent, EventEnvelope};
use crate::sync::lock;

pub type TelemetryConfigGetter = Arc<dyn Fn() -> TelemetryConfig + Send + Sync>;

pub struct TelemetryClient<T> {
    config: TelemetryConfigGetter,
    pub(super) transport: T,
}

impl<T: TelemetryTransport> TelemetryClient<T> {
    #[must_use]
    pub fn new(config: TelemetryConfigGetter, transport: T) -> Self {
        Self { config, transport }
    }

    #[must_use]
    pub fn disabled(transport: T) -> Self {
        Self::new(Arc::new(TelemetryConfig::disabled), transport)
    }

    pub async fn record(
        &self,
        envelope: &TelemetryEnvelope,
    ) -> Result<TelemetryOutcome, TelemetryError> {
        let config = (self.config)();
        if !config.enabled {
            return Ok(TelemetryOutcome::Disabled);
        }
        let (Some(target), Some(credential)) = (config.target.as_ref(), config.credential.as_ref())
        else {
            return Ok(TelemetryOutcome::NoEligibleCredential);
        };
        self.transport
            .send(&target.endpoint, &target.user_agent, credential, envelope)
            .await?;
        Ok(TelemetryOutcome::Sent)
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        (self.config)().is_active()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelemetryOutcome {
    Disabled,
    NoEligibleCredential,
    Sent,
}

#[derive(Debug, Default)]
struct TurnContext {
    model: String,
    agent_profile: String,
    message_id: Option<String>,
    last_correlation_id: Option<String>,
    calls: BTreeMap<String, PendingToolCall>,
}

fn known(value: &str) -> String {
    if value.is_empty() {
        return "unknown".to_owned();
    }
    value.to_owned()
}

#[derive(Debug)]
struct PendingToolCall {
    name: String,
    arguments: Value,
}

pub trait ClientTelemetry: Send + Sync {
    fn record_client_event(
        &self,
        name: &str,
        properties: Map<String, Value>,
        session_id: Option<&str>,
        correlate_last_request: bool,
    );

    fn is_active(&self) -> bool {
        false
    }

    fn record(&self, _record: &TelemetryRecord, _session_id: Option<&str>) {}
}

pub struct NoClientTelemetry;

impl ClientTelemetry for NoClientTelemetry {
    fn record_client_event(
        &self,
        _name: &str,
        _properties: Map<String, Value>,
        _session_id: Option<&str>,
        _correlate_last_request: bool,
    ) {
    }
}

pub struct TelemetryEventObserver<T> {
    pub(super) client: Arc<TelemetryClient<T>>,
    context: TelemetryContext,
    pending: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    turn: Mutex<TurnContext>,
}

impl<T> TelemetryEventObserver<T>
where
    T: TelemetryTransport + 'static,
{
    #[must_use]
    pub fn new(client: TelemetryClient<T>, context: TelemetryContext) -> Self {
        Self {
            client: Arc::new(client),
            context,
            pending: Mutex::new(Vec::new()),
            turn: Mutex::new(TurnContext::default()),
        }
    }

    #[must_use]
    pub fn context(&self) -> &TelemetryContext {
        &self.context
    }

    pub fn record(
        &self,
        record: &TelemetryRecord,
        session_id: Option<&str>,
    ) -> Result<(), TelemetryError> {
        let correlation_id = self.correlation(record.correlates_last_request());
        self.queue(record, session_id, correlation_id)
    }

    pub(super) fn queue(
        &self,
        record: &TelemetryRecord,
        session_id: Option<&str>,
        correlation_id: Option<String>,
    ) -> Result<(), TelemetryError> {
        if let Some(correlation_id) = correlation_id.as_deref() {
            validate_safe_identifier(correlation_id)?;
        }
        let census = match record.call_type() {
            Some(call_type) => self
                .context
                .request_metadata(session_id, call_type, None)
                .properties(),
            None => self.context.base_metadata(session_id).properties(),
        };
        let attributes = record.attributes(self.context.resolved_launch().as_ref())?;
        let envelope = TelemetryEnvelope::new(
            record.event().event_name(),
            merge_properties(census, attributes.into_properties()),
            correlation_id,
        );
        self.deliver(envelope);
        Ok(())
    }

    fn deliver(&self, envelope: TelemetryEnvelope) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let client = Arc::clone(&self.client);
        let task = runtime.spawn(async move {
            let _ = client.record(&envelope).await;
        });
        let mut pending = lock(&self.pending);
        pending.retain(|task| !task.is_finished());
        pending.push(task);
    }

    pub async fn flush(&self) {
        let pending = std::mem::take(&mut *lock(&self.pending));
        for task in pending {
            let _ = task.await;
        }
    }

    fn correlation(&self, correlate_last_request: bool) -> Option<String> {
        if !correlate_last_request {
            return None;
        }
        lock(&self.turn).last_correlation_id.clone()
    }

    pub(super) fn project(&self, event: &EventEnvelope) -> Vec<TelemetryRecord> {
        let mut turn = lock(&self.turn);
        match &event.event {
            EngineEvent::RequestSent {
                model,
                agent_profile,
                nb_context_chars,
                nb_context_messages,
                nb_prompt_chars,
                nb_images,
                supports_images,
                message_id,
                call_type,
            } => {
                turn.model.clone_from(model);
                turn.agent_profile.clone_from(agent_profile);
                turn.message_id.clone_from(message_id);
                if event.turn_id.is_some() {
                    turn.last_correlation_id.clone_from(&event.turn_id);
                }
                vec![TelemetryRecord::RequestSent(records::RequestSent {
                    model: model.clone(),
                    nb_context_chars: *nb_context_chars,
                    nb_context_messages: *nb_context_messages,
                    nb_prompt_chars: *nb_prompt_chars,
                    call_type: *call_type,
                    message_id: message_id.clone(),
                    attachment_counts: attachment_counts(*nb_images as usize, *supports_images),
                })]
            }
            EngineEvent::TurnOpened {
                model,
                agent_profile,
                message_id,
            } => {
                turn.model.clone_from(model);
                turn.agent_profile.clone_from(agent_profile);
                turn.message_id.clone_from(message_id);
                Vec::new()
            }
            EngineEvent::ToolCall {
                call_id,
                name,
                arguments,
                ..
            } => {
                turn.calls.insert(
                    call_id.clone(),
                    PendingToolCall {
                        name: name.clone(),
                        arguments: serde_json::from_str(arguments).unwrap_or(Value::Null),
                    },
                );
                Vec::new()
            }
            EngineEvent::ToolResult {
                call_id,
                content,
                typed_result,
                is_error,
                skipped,
                approval,
                ..
            } => {
                let Some(call) = turn.calls.remove(call_id) else {
                    return Vec::new();
                };
                let declined =
                    *skipped || (*is_error && content.starts_with(crate::policy::DENIAL_PREFIX));
                let status = match (declined, *is_error) {
                    (true, _) => records::TelemetryToolStatus::Skipped,
                    (false, true) => records::TelemetryToolStatus::Failure,
                    (false, false) => records::TelemetryToolStatus::Success,
                };
                let decision = approval.complete().map(tool_decision).or_else(|| {
                    let (approval_type, approval_source) = if *skipped {
                        (
                            records::TelemetryApprovalType::Ask,
                            records::TelemetryApprovalSource::User,
                        )
                    } else {
                        (
                            records::TelemetryApprovalType::Never,
                            records::TelemetryApprovalSource::Never,
                        )
                    };
                    declined.then_some(records::ToolDecision {
                        verdict: records::TelemetryToolVerdict::Skip,
                        approval_type,
                        approval_source: Some(approval_source),
                    })
                });
                vec![TelemetryRecord::ToolCallFinished(
                    records::ToolCallFinished::new(records::ToolCallReport {
                        tool_name: &call.name,
                        status,
                        arguments: &call.arguments,
                        result: (!*is_error).then_some(typed_result),
                        decision,
                        agent_profile_name: &known(&turn.agent_profile),
                        model: &known(&turn.model),
                        message_id: turn.message_id.clone(),
                    }),
                )]
            }
            EngineEvent::CompactionOutcome {
                status,
                context_tokens_before,
                threshold,
                reason,
                ..
            } => {
                let session = Some(records::CompactedSession {
                    parent_session_id: self.context.parent_of(Some(&event.session_id)),
                });
                let compaction = TelemetryRecord::AutoCompactTriggered {
                    nb_context_tokens_before: *context_tokens_before,
                    auto_compact_threshold: *threshold,
                    status: status.label(),
                    session: session.clone(),
                };
                match reason {
                    Some(reason) => vec![
                        compaction,
                        TelemetryRecord::CompactionFailed {
                            reason: reason.label(),
                            session,
                        },
                    ],
                    None => vec![compaction],
                }
            }
            EngineEvent::Compaction { .. } => vec![TelemetryRecord::AutoCompactTriggered {
                nb_context_tokens_before: 0,
                auto_compact_threshold: 0,
                status: CompactionStatus::Success.label(),
                session: None,
            }],
            _ => Vec::new(),
        }
    }
}

fn tool_decision(approval: crate::tools::ToolApproval) -> records::ToolDecision {
    use crate::tools::{ToolApprovalSource, ToolApprovalType, ToolVerdict};
    records::ToolDecision {
        verdict: match approval.decision {
            ToolVerdict::Execute => records::TelemetryToolVerdict::Execute,
            ToolVerdict::Skip => records::TelemetryToolVerdict::Skip,
        },
        approval_type: match approval.approval_type {
            ToolApprovalType::Always => records::TelemetryApprovalType::Always,
            ToolApprovalType::Never => records::TelemetryApprovalType::Never,
            ToolApprovalType::Ask => records::TelemetryApprovalType::Ask,
        },
        approval_source: Some(match approval.approval_source {
            ToolApprovalSource::Config => records::TelemetryApprovalSource::Config,
            ToolApprovalSource::Smart => records::TelemetryApprovalSource::Smart,
            ToolApprovalSource::User => records::TelemetryApprovalSource::User,
            ToolApprovalSource::Bypass => records::TelemetryApprovalSource::Bypass,
            ToolApprovalSource::Never => records::TelemetryApprovalSource::Never,
        }),
    }
}

impl<T> ClientTelemetry for TelemetryEventObserver<T>
where
    T: TelemetryTransport + 'static,
{
    fn is_active(&self) -> bool {
        self.client.is_active()
    }

    fn record(&self, record: &TelemetryRecord, session_id: Option<&str>) {
        let _ = Self::record(self, record, session_id);
    }

    fn record_client_event(
        &self,
        name: &str,
        properties: Map<String, Value>,
        session_id: Option<&str>,
        correlate_last_request: bool,
    ) {
        let census = self.context.base_metadata(session_id).properties();
        self.deliver(TelemetryEnvelope::new(
            name,
            merge_properties(census, properties),
            self.correlation(correlate_last_request),
        ));
    }
}

impl<T> EventObserver for TelemetryEventObserver<T>
where
    T: TelemetryTransport + 'static,
{
    fn observe(&self, event: &EventEnvelope) -> Result<(), String> {
        for record in self.project(event) {
            let _ = self.queue(&record, Some(&event.session_id), None);
        }
        if let EngineEvent::SessionHandoff {
            from_session_id,
            to_session_id,
            cause: crate::events::SessionHandoffCause::ContextCleared { .. },
        } = &event.event
        {
            let _ = self.queue(&TelemetryRecord::SessionClosed, Some(from_session_id), None);
            self.context.session_parents.bind(to_session_id, None);
            self.context
                .session_resets
                .reset(from_session_id, to_session_id);
        }
        Ok(())
    }
}
