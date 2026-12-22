use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::compaction::{CompactionFailureReason, CompactionStatus};

mod message;
mod public;
mod reduce;

use reduce::reduce_event;

pub mod detail;

pub use message::{
    ManualShellRecord, ModelMessage, ModelToolCall, NO_RESPONSE_TOOL_RESULT, PersistedToolResult,
    fill_missing_tool_responses,
};
pub use public::{
    EffectApproval, PublicCallbackState, PublicContentBlock, PublicEffectState,
    PublicEntryGenerationStatus, PublicEntryMetadata, PublicError, PublicHistoryEntry,
    PublicMessageRole, PublicMessageSource, PublicNoticeLevel, PublicTurn, PublicTurnStatus,
    PublicTurnStopReason, TurnErrorCode, canonical_user_resource, prompt_with_resources,
};

pub use detail::{
    ApprovalDecision, ApprovalDecisionType, CallbackDetail, CallbackOutput, EffectCallDisplay,
    EffectDetail, EffectResultDisplay, HookNotice, HookScope, HookSeverity, NoticeDetail,
    QuestionChoice, RemoteSettlement, RemoteToolKind, RemoteToolOrigin, TodoEffectPriority,
    TodoEffectStatus, ToolEffectKind, UserAnswer, UserQuestion, UserQuestionRequest,
    UserQuestionResult,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EventEnvelope {
    pub session_id: String,
    #[serde(skip)]
    pub turn_id: Option<String>,
    #[serde(skip)]
    pub emitted_at: u64,
    #[serde(skip)]
    pub working_directory: Option<PathBuf>,
    pub event_id: u64,
    #[serde(flatten)]
    pub event: EngineEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    UserMessage {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<PublicContentBlock>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        user_display_content: Option<Value>,
    },
    UserSteer {
        content: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    ContextInjected {
        content: String,
        as_message: bool,
    },
    ModelText {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    ModelReasoning {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message_id: Option<String>,
    },
    ToolCallAnnounced {
        call_id: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<RemoteToolOrigin>,
    },
    ToolCallUnresolved {
        call_id: String,
        name: String,
    },
    ToolCall {
        call_id: String,
        name: String,
        arguments: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remote: Option<RemoteToolOrigin>,
    },
    ToolStream {
        call_id: String,
        chunk: String,
    },
    SteerApplied,
    StepCompleted {
        turn_completing: bool,
    },
    ToolCallAbandoned {
        call_id: String,
    },
    ToolChildSession {
        call_id: String,
        child_session_id: String,
    },
    ToolResult {
        call_id: String,
        content: String,
        #[serde(default)]
        typed_result: Value,
        #[serde(default)]
        projected_result: Value,
        #[serde(default)]
        display: Value,
        #[serde(default)]
        duration_ms: u64,
        is_error: bool,
        #[serde(default)]
        cancelled: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        skipped: bool,
        #[serde(default, skip_serializing_if = "EffectApproval::is_unset")]
        approval: EffectApproval,
    },
    CallbackRequested {
        callback_id: String,
        kind: CallbackKind,
        prompt: String,
    },
    CallbackResolved {
        callback_id: String,
        accepted: bool,
        #[serde(default)]
        value: Option<String>,
    },
    Hook {
        event: crate::hooks::HookEvent,
    },
    Compaction {
        summary: String,
    },
    CompactionStarted {
        compaction_id: String,
        current_context_tokens: u64,
        threshold: u64,
    },
    CompactionCompleted {
        compaction_id: String,
        summary_length: u64,
        old_session_id: String,
        new_session_id: String,
    },
    CompactionOutcome {
        compaction_id: String,
        status: CompactionStatus,
        context_tokens_before: u64,
        threshold: u64,
        #[serde(default)]
        reason: Option<CompactionFailureReason>,
    },
    Title {
        title: String,
    },
    AgentChanged {
        agent_name: String,
    },
    SessionHandoff {
        from_session_id: String,
        to_session_id: String,
        #[serde(default)]
        cause: SessionHandoffCause,
    },
    Lifecycle {
        state: LifecycleState,
        #[serde(default)]
        message: Option<String>,
    },
    Stats {
        context_tokens: u64,
        input_tokens: u64,
        output_tokens: u64,
        #[serde(default)]
        cached_tokens: u64,
    },
    Retrying {
        category: String,
        detail: String,
    },
    TurnOpened {
        model: String,
        agent_profile: String,
        #[serde(default)]
        message_id: Option<String>,
    },
    RequestSent {
        model: String,
        agent_profile: String,
        nb_context_chars: u64,
        nb_context_messages: u64,
        nb_prompt_chars: u64,
        nb_images: u64,
        supports_images: bool,
        #[serde(default)]
        message_id: Option<String>,
        #[serde(default)]
        call_type: crate::telemetry::TelemetryCallType,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum SessionHandoffCause {
    #[default]
    Compaction,
    ContextCleared {
        #[serde(default)]
        plan_file_path: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CallbackKind {
    Approval,
    UserInput,
    ConnectorAuth,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleState {
    #[default]
    Idle,
    Running,
    WaitingCallback,
    Completed,
    Failed,
    Cancelled,
}

impl LifecycleState {
    fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::WaitingCallback)
    }

    fn require_active(self, event: &'static str) -> Result<(), ProjectionError> {
        if self.is_active() {
            Ok(())
        } else {
            Err(ProjectionError::IllegalTransition { from: self, event })
        }
    }

    fn require_one_of(self, allowed: &[Self], event: &'static str) -> Result<(), ProjectionError> {
        if allowed.contains(&self) {
            Ok(())
        } else {
            Err(ProjectionError::IllegalTransition { from: self, event })
        }
    }

    fn transition_to(self, to: Self) -> Result<(), ProjectionError> {
        let valid = matches!(
            (self, to),
            (Self::Idle, Self::Running)
                | (Self::Running, Self::WaitingCallback)
                | (Self::WaitingCallback, Self::Running)
                | (
                    Self::Running | Self::WaitingCallback,
                    Self::Completed | Self::Failed | Self::Cancelled
                )
                | (Self::Completed, Self::Running)
        );
        if valid {
            Ok(())
        } else {
            Err(ProjectionError::IllegalTransition {
                from: self,
                event: "lifecycle",
            })
        }
    }
}

#[must_use]
pub const fn unfinished_effect_reason(cancelled: bool) -> &'static str {
    if cancelled {
        "Turn interrupted"
    } else {
        "Turn ended"
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionSnapshot {
    pub session_id: String,
    #[serde(skip)]
    pub turn_id: Option<String>,
    #[serde(skip)]
    pub handoff_cause: Option<SessionHandoffCause>,
    pub watermark: u64,
    pub lifecycle: LifecycleState,
    pub title: Option<String>,
    pub history: Vec<PublicHistoryEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectionReducer {
    state: ProjectionSnapshot,
}

impl ProjectionReducer {
    #[must_use]
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            state: ProjectionSnapshot {
                session_id: session_id.into(),
                turn_id: None,
                handoff_cause: None,
                watermark: 0,
                lifecycle: LifecycleState::Idle,
                title: None,
                history: Vec::new(),
            },
        }
    }

    #[must_use]
    pub fn for_turn(session_id: impl Into<String>, turn_id: impl Into<String>) -> Self {
        let mut reducer = Self::new(session_id);
        reducer.state.turn_id = Some(turn_id.into());
        reducer
    }

    #[must_use]
    pub fn state(&self) -> &ProjectionSnapshot {
        &self.state
    }

    #[must_use]
    pub fn into_state(self) -> ProjectionSnapshot {
        self.state
    }

    pub fn apply(&mut self, envelope: &EventEnvelope) -> Result<ApplyOutcome, ProjectionError> {
        if envelope.event_id == 0 {
            return Err(ProjectionError::InvalidEventId);
        }
        if envelope.session_id != self.state.session_id {
            return Err(ProjectionError::ForeignSession {
                expected: self.state.session_id.clone(),
                actual: envelope.session_id.clone(),
            });
        }
        if envelope.event_id <= self.state.watermark {
            return Ok(ApplyOutcome::Duplicate);
        }
        let expected = self.state.watermark.saturating_add(1);
        if envelope.event_id != expected {
            return Err(ProjectionError::Gap {
                expected,
                actual: envelope.event_id,
            });
        }

        reduce_event(
            &mut self.state,
            envelope.event_id,
            envelope.emitted_at,
            envelope.working_directory.as_deref(),
            &envelope.event,
        )?;
        self.state.watermark = envelope.event_id;
        Ok(ApplyOutcome::Applied)
    }

    pub fn restore(
        &mut self,
        snapshot: ProjectionSnapshot,
        expected_watermark: u64,
    ) -> Result<(), ProjectionError> {
        if snapshot.session_id != self.state.session_id {
            return Err(ProjectionError::ForeignSession {
                expected: self.state.session_id.clone(),
                actual: snapshot.session_id,
            });
        }
        if snapshot.watermark != expected_watermark {
            return Err(ProjectionError::WatermarkMismatch {
                expected: expected_watermark,
                actual: snapshot.watermark,
            });
        }
        self.state = snapshot;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    Duplicate,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProjectionError {
    #[error("event IDs must be positive")]
    InvalidEventId,
    #[error("event gap: expected {expected}, received {actual}")]
    Gap { expected: u64, actual: u64 },
    #[error("foreign session: expected `{expected}`, received `{actual}`")]
    ForeignSession { expected: String, actual: String },
    #[error("snapshot watermark mismatch: expected {expected}, received {actual}")]
    WatermarkMismatch { expected: u64, actual: u64 },
    #[error("illegal lifecycle transition from {from:?} through `{event}`")]
    IllegalTransition {
        from: LifecycleState,
        event: &'static str,
    },
    #[error("callback `{0}` is not pending")]
    CallbackNotPending(String),
    #[error("handoff source `{actual}` does not match current session `{expected}`")]
    InvalidHandoff { expected: String, actual: String },
}

#[cfg(test)]
mod events_tests;
