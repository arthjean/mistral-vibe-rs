use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use super::ledger::TurnRecorder;
use super::{
    Compactor, CompletionProvider, ConversationEngine, EngineError, ToolExecutor, TranscriptSink,
    TurnStopReason,
};
use crate::events::{EngineEvent, ModelMessage, SessionHandoffCause};
use crate::provider::ProviderInput;
use crate::sync;

#[derive(Debug, Clone)]
pub struct CancellationToken {
    inner: Arc<CancellationState>,
}

#[derive(Debug, Default)]
struct CancellationState {
    cancelled: AtomicBool,
    notify: Notify,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self {
            inner: Arc::new(CancellationState::default()),
        }
    }
}

impl CancellationToken {
    pub fn cancel(&self) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst) {
            self.inner.notify.notify_waiters();
        }
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.inner.notify.notified().await;
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum TurnControl {
    Steer {
        content: String,
        inject_invoked_skill: bool,
    },
    InjectContext {
        content: String,
        as_message: bool,
    },
    ResolveCallback {
        callback_id: String,
        accepted: bool,
        value: Option<String>,
    },
    ClearContext {
        continuation: String,
        plan_file_path: Option<String>,
    },
    SwitchAgent {
        agent_name: String,
        tools: Vec<crate::provider::ToolDefinition>,
        profile: serde_json::Value,
    },
}

pub(super) enum ControlOutcome {
    Continue(bool),
    Stop(TurnStopReason),
    Failed(String),
}

#[derive(Debug, Clone, Default)]
pub struct TurnControlHandle {
    queue: Arc<Mutex<VecDeque<TurnControl>>>,
    arrived: Arc<Notify>,
}

impl TurnControlHandle {
    pub fn send(&self, control: TurnControl) {
        sync::lock(&self.queue).push_back(control);
        self.arrived.notify_one();
    }

    pub(super) async fn arrived(&self) {
        self.arrived.notified().await;
    }

    pub(super) fn take_steers(&self) -> Vec<(String, bool)> {
        let mut steers = Vec::new();
        sync::lock(&self.queue).retain(|control| match control {
            TurnControl::Steer {
                content,
                inject_invoked_skill,
            } => {
                steers.push((content.clone(), *inject_invoked_skill));
                false
            }
            _ => true,
        });
        steers
    }

    fn drain(&self) -> Vec<TurnControl> {
        sync::lock(&self.queue).drain(..).collect()
    }
}

impl<P, T, C, S> ConversationEngine<P, T, C, S>
where
    P: CompletionProvider,
    T: ToolExecutor,
    C: Compactor,
    S: TranscriptSink,
{
    pub(super) fn apply_steer<'a>(
        &'a self,
        recorder: &'a mut TurnRecorder<'_>,
        messages: &'a mut Vec<ModelMessage>,
        content: String,
        inject_implicit: bool,
        cancellation: &'a CancellationToken,
    ) -> Pin<Box<dyn Future<Output = Result<Option<String>, EngineError>> + Send + 'a>> {
        Box::pin(async move {
            let message_id = crate::session_id::uuid_v4();
            recorder.emit(EngineEvent::UserSteer {
                content: content.clone(),
                message_id: Some(message_id.clone()),
            })?;
            messages.push(ModelMessage::User {
                content: content.clone(),
                injected: false,
                message_id: Some(message_id),
                attachments: Vec::new(),
                manual_shell: None,
                compaction_boundary: false,
                input_text: None,
                user_display_content: None,
            });
            if inject_implicit {
                self.inject_invoked_skill(recorder, messages, &content)?;
                if let Some(failure) = self
                    .inject_mentioned_files(recorder, messages, &content, cancellation)
                    .await?
                {
                    return Ok(Some(failure));
                }
            }
            recorder.emit(EngineEvent::SteerApplied)?;
            Ok(None)
        })
    }

    pub(super) async fn apply_controls(
        &self,
        recorder: &mut TurnRecorder<'_>,
        messages: &mut Vec<ModelMessage>,
        input: &mut ProviderInput,
        controls: &TurnControlHandle,
        cancellation: &CancellationToken,
    ) -> Result<ControlOutcome, EngineError> {
        let mut cleared = false;
        for control in controls.drain() {
            match control {
                TurnControl::Steer {
                    content,
                    inject_invoked_skill,
                } => {
                    if let Some(message) = self
                        .apply_steer(
                            recorder,
                            messages,
                            content,
                            inject_invoked_skill,
                            cancellation,
                        )
                        .await?
                    {
                        return Ok(ControlOutcome::Failed(message));
                    }
                }
                TurnControl::InjectContext {
                    content,
                    as_message,
                } => {
                    recorder.emit(EngineEvent::ContextInjected {
                        content: content.clone(),
                        as_message,
                    })?;
                    messages.push(if as_message {
                        ModelMessage::user(content)
                    } else {
                        ModelMessage::injected_user(content)
                    });
                }
                TurnControl::ResolveCallback {
                    callback_id,
                    accepted,
                    value,
                } => {
                    if recorder.has_callback(&callback_id) {
                        recorder.emit(EngineEvent::CallbackResolved {
                            callback_id,
                            accepted,
                            value,
                        })?;
                    }
                    if !accepted {
                        return Ok(ControlOutcome::Stop(TurnStopReason::Cancelled));
                    }
                }
                TurnControl::ClearContext {
                    continuation,
                    plan_file_path,
                } => {
                    let from_session_id = recorder.state().session_id.clone();
                    let to_session_id = self
                        .compactor
                        .cleared_session_id(&from_session_id)
                        .map_err(EngineError::Compaction)?;
                    messages.retain(|message| matches!(message, ModelMessage::System { .. }));
                    if !continuation.is_empty() {
                        messages.push(ModelMessage::injected_user(continuation));
                    }
                    recorder.emit(EngineEvent::SessionHandoff {
                        from_session_id,
                        to_session_id,
                        cause: SessionHandoffCause::ContextCleared { plan_file_path },
                    })?;
                    cleared = true;
                }
                TurnControl::SwitchAgent {
                    agent_name,
                    tools,
                    profile,
                } => {
                    input.tools = tools;
                    self.sink.record_agent(&profile);
                    recorder.emit(EngineEvent::AgentChanged { agent_name })?;
                }
            }
        }
        Ok(ControlOutcome::Continue(cleared))
    }
}

pub(super) struct Steering<'a> {
    pub(super) controls: &'a TurnControlHandle,
    pub(super) messages: &'a mut Vec<ModelMessage>,
}

pub(super) async fn steer_arrived(steering: Option<&Steering<'_>>) {
    match steering {
        Some(steering) => steering.controls.arrived().await,
        None => std::future::pending().await,
    }
}
