use std::path::Path;

use serde_json::{Value, json};

use super::detail::{
    CallbackDetail, CallbackOutput, EffectDetail, EffectResultDisplay, NoticeDetail,
    RemoteSettlement, has_output_model, project_output, shell_transcript, tagged_text,
};
use super::*;

const COMPACTION_ENTRY_KIND: &str = "compaction";
const COMPACTION_STARTED_MESSAGE: &str = "Compacting context";
const COMPACTION_COMPLETED_MESSAGE: &str = "Context compacted";

fn compaction_progress_details(current_context_tokens: u64, threshold: u64) -> Value {
    json!({
        "currentContextTokens": current_context_tokens,
        "threshold": threshold,
    })
}

fn compaction_handoff_details(
    summary_length: u64,
    old_session_id: &str,
    new_session_id: &str,
) -> Value {
    json!({
        "summaryLength": summary_length,
        "oldSessionId": old_session_id,
        "newSessionId": new_session_id,
    })
}

const EXIT_PLAN_MODE: &str = "exit_plan_mode";

pub(super) fn reduce_event(
    state: &mut ProjectionSnapshot,
    event_id: u64,
    emitted_at: u64,
    working_directory: Option<&Path>,
    event: &EngineEvent,
) -> Result<(), ProjectionError> {
    match event {
        EngineEvent::UserMessage {
            content,
            message_id,
            attachments,
            user_display_content,
        } => {
            state.lifecycle.require_one_of(
                &[LifecycleState::Idle, LifecycleState::Completed],
                "user_message",
            )?;
            state.lifecycle = LifecycleState::Running;
            let mut entry = user_message(
                state,
                event_id,
                emitted_at,
                content,
                PublicMessageSource::TurnStart,
            );
            claim_identity(state, &mut entry, message_id.as_deref());
            if let PublicHistoryEntry::Message {
                content,
                user_display_content: shown,
                ..
            } = &mut entry
            {
                content.extend(attachments.iter().cloned());
                shown.clone_from(user_display_content);
            }
            state.history.push(entry);
        }
        EngineEvent::UserSteer {
            content,
            message_id,
        } => {
            state
                .lifecycle
                .require_one_of(&[LifecycleState::Running], "user_steer")?;
            let mut entry = user_message(
                state,
                event_id,
                emitted_at,
                content,
                PublicMessageSource::TurnSteer,
            );
            claim_identity(state, &mut entry, message_id.as_deref());
            state.history.push(entry);
        }
        EngineEvent::ContextInjected {
            content,
            as_message,
        } => {
            state.lifecycle.require_active("context_injected")?;
            complete_streaming_entries(state, emitted_at);
            let entry = if *as_message {
                user_message(
                    state,
                    event_id,
                    emitted_at,
                    content,
                    PublicMessageSource::Harness,
                )
            } else {
                PublicHistoryEntry::Checkpoint {
                    metadata: entry_metadata(
                        state,
                        event_id,
                        emitted_at,
                        PublicEntryGenerationStatus::Completed,
                    ),
                    kind: "context_injected".to_owned(),
                    message: None,
                    details: json!({"content": content}),
                }
            };
            state.history.push(entry);
        }
        EngineEvent::ModelText { text, message_id } => {
            state.lifecycle.require_active("model_text")?;
            let streaming = match message_id {
                Some(id) => state.history.iter_mut().rev().find(|entry| {
                    let metadata = entry.metadata();
                    &metadata.id == id
                        && metadata.generation_status == PublicEntryGenerationStatus::InProgress
                }),
                None => state.history.last_mut(),
            };
            let appended = match streaming {
                Some(PublicHistoryEntry::Message {
                    metadata,
                    role: PublicMessageRole::Assistant,
                    content,
                    ..
                }) if metadata.generation_status == PublicEntryGenerationStatus::InProgress => {
                    if let Some(PublicContentBlock::Text { text: current }) = content.first_mut() {
                        current.push_str(text);
                    }
                    metadata.updated_at = emitted_at;
                    true
                }
                _ => false,
            };
            if !appended {
                let mut entry = PublicHistoryEntry::Message {
                    metadata: entry_metadata(
                        state,
                        event_id,
                        emitted_at,
                        PublicEntryGenerationStatus::InProgress,
                    ),
                    role: PublicMessageRole::Assistant,
                    content: vec![PublicContentBlock::Text { text: text.clone() }],
                    source: None,
                    user_display_content: None,
                };
                claim_identity(state, &mut entry, message_id.as_deref());
                state.history.push(entry);
            }
        }
        EngineEvent::ModelReasoning { text, message_id } => {
            state.lifecycle.require_active("model_reasoning")?;
            let streaming = match message_id {
                Some(id) => state.history.iter_mut().rev().find(|entry| {
                    let metadata = entry.metadata();
                    &metadata.id == id
                        && metadata.generation_status == PublicEntryGenerationStatus::InProgress
                }),
                None => state.history.last_mut(),
            };
            let appended = match streaming {
                Some(PublicHistoryEntry::Reasoning {
                    metadata,
                    text: current,
                    ..
                }) if metadata.generation_status == PublicEntryGenerationStatus::InProgress => {
                    current.push_str(text);
                    metadata.updated_at = emitted_at;
                    true
                }
                _ => false,
            };
            if !appended {
                let mut entry = PublicHistoryEntry::Reasoning {
                    metadata: entry_metadata(
                        state,
                        event_id,
                        emitted_at,
                        PublicEntryGenerationStatus::InProgress,
                    ),
                    text: text.clone(),
                    summary: Vec::new(),
                };
                claim_identity(state, &mut entry, message_id.as_deref());
                state.history.push(entry);
            }
        }
        EngineEvent::ToolCallAnnounced {
            call_id,
            name,
            remote,
        } => {
            state.lifecycle.require_active("tool_call")?;
            complete_streaming_entries(state, emitted_at);
            state.history.push(PublicHistoryEntry::Effect {
                metadata: effect_metadata(state, call_id, event_id, emitted_at),
                title: name.clone(),
                detail: Box::new(EffectDetail::announced(name, remote.as_ref())),
                state: PublicEffectState::Running {
                    output_text: String::new(),
                },
                tool_call_id: call_id.clone(),
            });
        }
        EngineEvent::ToolCallUnresolved { call_id, name } => {
            state.lifecycle.require_active("tool_call")?;
            complete_streaming_entries(state, emitted_at);
            state.history.push(PublicHistoryEntry::Effect {
                metadata: effect_metadata(state, call_id, event_id, emitted_at),
                title: name.clone(),
                detail: Box::new(EffectDetail::unresolved(name)),
                state: PublicEffectState::Running {
                    output_text: String::new(),
                },
                tool_call_id: call_id.clone(),
            });
        }
        EngineEvent::ToolCall {
            call_id,
            name,
            arguments,
            remote,
        } => {
            state.lifecycle.require_active("tool_call")?;
            let resolved = match remote {
                Some(remote) => EffectDetail::for_proxied_call(name, arguments, remote),
                None => EffectDetail::for_encoded_call_at(name, arguments, working_directory),
            };
            if let Ok(PublicHistoryEntry::Effect {
                metadata, detail, ..
            }) = effect_entry(state, call_id, "tool_call")
            {
                **detail = resolved;
                metadata.updated_at = emitted_at;
                return Ok(());
            }
            complete_streaming_entries(state, emitted_at);
            state.history.push(PublicHistoryEntry::Effect {
                metadata: effect_metadata(state, call_id, event_id, emitted_at),
                title: name.clone(),
                detail: Box::new(resolved),
                state: PublicEffectState::Running {
                    output_text: String::new(),
                },
                tool_call_id: call_id.clone(),
            });
        }
        EngineEvent::ToolStream { call_id, chunk } => {
            state.lifecycle.require_active("tool_stream")?;
            let entry = effect_entry(state, call_id, "tool_stream_without_call")?;
            if let PublicHistoryEntry::Effect {
                metadata,
                state: PublicEffectState::Running { output_text },
                ..
            } = entry
            {
                output_text.push_str(chunk);
                metadata.updated_at = emitted_at;
            }
        }
        EngineEvent::ToolChildSession {
            call_id,
            child_session_id,
        } => {
            state.lifecycle.require_active("tool_child_session")?;
            let entry = effect_entry(state, call_id, "tool_child_session_without_call")?;
            if let PublicHistoryEntry::Effect {
                metadata, detail, ..
            } = entry
            {
                detail.child_session_id = Some(child_session_id.clone());
                metadata.updated_at = emitted_at;
            }
        }
        EngineEvent::ToolResult {
            call_id,
            content,
            typed_result,
            projected_result,
            display,
            duration_ms,
            is_error,
            cancelled,
            skipped,
            approval,
        } => {
            state.lifecycle.require_active("tool_result")?;
            if *cancelled && *is_error && !*skipped {
                return Ok(());
            }
            let approval = *approval;
            let entry = effect_entry(state, call_id, "tool_result_without_call")?;
            if let PublicHistoryEntry::Effect {
                metadata,
                detail,
                state: current_state,
                ..
            } = entry
            {
                let answered = if typed_result.is_null() {
                    json!(content)
                } else {
                    typed_result.clone()
                };
                let output = if has_output_model(detail.kind) && detail.remote.is_none() {
                    let result = if projected_result.is_null() {
                        typed_result
                    } else {
                        projected_result
                    };
                    project_output(detail.kind, result)
                } else if projected_result.is_null() {
                    answered.clone()
                } else {
                    projected_result.clone()
                };
                let streamed = match &*current_state {
                    PublicEffectState::Running { output_text }
                    | PublicEffectState::Blocked { output_text, .. } => output_text.clone(),
                    _ => String::new(),
                };
                let declined = || EffectResultDisplay {
                    success: false,
                    message: tagged_text(content).1,
                    ..EffectResultDisplay::default()
                };
                *current_state = if *skipped && *cancelled {
                    PublicEffectState::Cancelled {
                        reason: "Cancelled".to_owned(),
                        output_text: streamed,
                        duration_ms: *duration_ms,
                        display: Some(declined()),
                        approval,
                    }
                } else if *skipped {
                    PublicEffectState::Skipped {
                        reason: content.clone(),
                        display: declined(),
                        approval,
                    }
                } else if *cancelled {
                    PublicEffectState::Cancelled {
                        reason: content.clone(),
                        output_text: streamed,
                        duration_ms: *duration_ms,
                        display: EffectResultDisplay::cancelled(
                            &detail.tool_name,
                            typed_result,
                            display,
                        ),
                        approval,
                    }
                } else if *is_error {
                    PublicEffectState::Failed {
                        error: PublicError {
                            message: tagged_text(content).1,
                            code: None,
                            details: Value::Null,
                        },
                        output: Value::Null,
                        output_text: streamed,
                        duration_ms: *duration_ms,
                        display: failure_display(content),
                        approval,
                    }
                } else {
                    let output_text = if streamed.is_empty() && detail.kind == ToolEffectKind::Shell
                    {
                        shell_transcript(&output)
                    } else {
                        streamed
                    };
                    PublicEffectState::Completed {
                        output_text,
                        duration_ms: *duration_ms,
                        display: match &detail.remote {
                            Some(remote) => EffectResultDisplay::for_remote(
                                remote,
                                &detail.display,
                                &RemoteSettlement::answered(&answered),
                            ),
                            None => EffectResultDisplay::completed_at(
                                detail.kind,
                                &detail.display,
                                &answered,
                                display,
                                working_directory,
                            ),
                        },
                        output,
                        approval,
                    }
                };
                if detail.kind == ToolEffectKind::Subagent && detail.child_session_id.is_none() {
                    detail.child_session_id = subagent_child_session(display);
                }
                metadata.updated_at = emitted_at;
                metadata.generation_status = PublicEntryGenerationStatus::Completed;
                if detail.tool_name == EXIT_PLAN_MODE {
                    state.history.push(PublicHistoryEntry::Notice {
                        metadata: entry_metadata(
                            state,
                            event_id,
                            emitted_at,
                            PublicEntryGenerationStatus::Completed,
                        ),
                        level: PublicNoticeLevel::Info,
                        message: "Plan review ended".to_owned(),
                        detail: NoticeDetail::PlanReviewEnded,
                    });
                }
            }
        }
        EngineEvent::AgentChanged { agent_name } => {
            state.lifecycle.require_active("agent_changed")?;
            state.history.push(PublicHistoryEntry::Notice {
                metadata: entry_metadata(
                    state,
                    event_id,
                    emitted_at,
                    PublicEntryGenerationStatus::Completed,
                ),
                level: PublicNoticeLevel::Info,
                message: format!("Agent changed to {agent_name}"),
                detail: NoticeDetail::AgentChanged {
                    agent_name: agent_name.clone(),
                },
            });
        }
        EngineEvent::CallbackRequested {
            callback_id,
            kind,
            prompt,
        } => {
            state
                .lifecycle
                .require_one_of(&[LifecycleState::Running], "callback_requested")?;
            complete_streaming_entries(state, emitted_at);
            state.lifecycle = LifecycleState::WaitingCallback;
            state.history.push(PublicHistoryEntry::Callback {
                metadata: entry_metadata(
                    state,
                    event_id,
                    emitted_at,
                    PublicEntryGenerationStatus::InProgress,
                ),
                callback_id: callback_id.clone(),
                title: prompt.clone(),
                detail: CallbackDetail::for_engine(*kind, prompt),
                state: PublicCallbackState::Open,
            });
        }
        EngineEvent::CallbackResolved {
            callback_id,
            accepted,
            value,
        } => {
            state
                .lifecycle
                .require_one_of(&[LifecycleState::WaitingCallback], "callback_resolved")?;
            let callback = state
                .history
                .iter_mut()
                .rev()
                .find(|entry| {
                    matches!(entry, PublicHistoryEntry::Callback {
                        callback_id: id,
                        state: PublicCallbackState::Open,
                        ..
                    } if id == callback_id)
                })
                .ok_or_else(|| ProjectionError::CallbackNotPending(callback_id.clone()))?;
            if let PublicHistoryEntry::Callback {
                metadata,
                detail,
                state: callback_state,
                ..
            } = callback
            {
                *callback_state = if *accepted {
                    PublicCallbackState::Answered {
                        output: CallbackOutput::accepted(detail, value.as_deref()),
                    }
                } else {
                    PublicCallbackState::Cancelled {
                        reason: value
                            .clone()
                            .unwrap_or_else(|| "Callback rejected".to_owned()),
                    }
                };
                metadata.updated_at = emitted_at;
                metadata.generation_status = PublicEntryGenerationStatus::Completed;
            }
            state.lifecycle = if *accepted {
                LifecycleState::Running
            } else {
                LifecycleState::Cancelled
            };
        }
        EngineEvent::Hook { event } => {
            state.lifecycle.require_active("hook")?;
            let (message, detail) = NoticeDetail::for_hook(event);
            state.history.push(PublicHistoryEntry::Notice {
                metadata: entry_metadata(
                    state,
                    event_id,
                    emitted_at,
                    PublicEntryGenerationStatus::Completed,
                ),
                level: PublicNoticeLevel::Info,
                message,
                detail,
            });
        }
        EngineEvent::Compaction { summary } => {
            state.lifecycle.require_active("compaction")?;
            complete_streaming_entries(state, emitted_at);
            state.history.push(PublicHistoryEntry::Checkpoint {
                metadata: entry_metadata(
                    state,
                    event_id,
                    emitted_at,
                    PublicEntryGenerationStatus::Completed,
                ),
                kind: "compaction".to_owned(),
                message: Some(summary.clone()),
                details: Value::Null,
            });
        }
        EngineEvent::CompactionStarted {
            current_context_tokens,
            threshold,
            ..
        } => {
            state.lifecycle.require_active("compaction_started")?;
            complete_streaming_entries(state, emitted_at);
            state.history.push(PublicHistoryEntry::Checkpoint {
                metadata: entry_metadata(
                    state,
                    event_id,
                    emitted_at,
                    PublicEntryGenerationStatus::InProgress,
                ),
                kind: COMPACTION_ENTRY_KIND.to_owned(),
                message: Some(COMPACTION_STARTED_MESSAGE.to_owned()),
                details: compaction_progress_details(*current_context_tokens, *threshold),
            });
        }
        EngineEvent::CompactionCompleted {
            summary_length,
            old_session_id,
            new_session_id,
            ..
        } => {
            state.lifecycle.require_active("compaction_completed")?;
            let open = state.history.iter_mut().rev().find(|entry| {
                matches!(
                    entry,
                    PublicHistoryEntry::Checkpoint { metadata, kind, .. }
                        if kind == COMPACTION_ENTRY_KIND
                            && metadata.generation_status
                                == PublicEntryGenerationStatus::InProgress
                )
            });
            let handoff =
                compaction_handoff_details(*summary_length, old_session_id, new_session_id);
            match open {
                Some(PublicHistoryEntry::Checkpoint {
                    metadata,
                    message,
                    details,
                    ..
                }) => {
                    metadata.updated_at = emitted_at;
                    metadata.generation_status = PublicEntryGenerationStatus::Completed;
                    *message = Some(COMPACTION_COMPLETED_MESSAGE.to_owned());
                    *details = handoff;
                }
                _ => state.history.push(PublicHistoryEntry::Checkpoint {
                    metadata: entry_metadata(
                        state,
                        event_id,
                        emitted_at,
                        PublicEntryGenerationStatus::Completed,
                    ),
                    kind: COMPACTION_ENTRY_KIND.to_owned(),
                    message: Some(COMPACTION_COMPLETED_MESSAGE.to_owned()),
                    details: handoff,
                }),
            }
        }
        EngineEvent::Title { title } => {
            state.lifecycle.require_active("title")?;
            state.title = Some(title.clone());
            state.history.push(PublicHistoryEntry::Notice {
                metadata: entry_metadata(
                    state,
                    event_id,
                    emitted_at,
                    PublicEntryGenerationStatus::Completed,
                ),
                level: PublicNoticeLevel::Info,
                message: title.clone(),
                detail: NoticeDetail::SessionTitleUpdated {
                    title: title.clone(),
                },
            });
        }
        EngineEvent::SessionHandoff {
            from_session_id,
            to_session_id,
            cause,
        } => {
            state.lifecycle.require_active("session_handoff")?;
            if from_session_id != &state.session_id {
                return Err(ProjectionError::InvalidHandoff {
                    expected: state.session_id.clone(),
                    actual: from_session_id.clone(),
                });
            }
            state.session_id.clone_from(to_session_id);
            state.handoff_cause = Some(cause.clone());
            for entry in &mut state.history {
                entry.metadata_mut().session_id.clone_from(to_session_id);
            }
            if let SessionHandoffCause::ContextCleared { plan_file_path } = cause {
                state.history.push(PublicHistoryEntry::Notice {
                    metadata: entry_metadata(
                        state,
                        event_id,
                        emitted_at,
                        PublicEntryGenerationStatus::Completed,
                    ),
                    level: PublicNoticeLevel::Info,
                    message: "Context cleared".to_owned(),
                    detail: NoticeDetail::ContextCleared {
                        plan_file_path: plan_file_path.clone(),
                    },
                });
            }
        }
        EngineEvent::Stats { .. }
        | EngineEvent::ToolCallAbandoned { .. }
        | EngineEvent::SteerApplied
        | EngineEvent::StepCompleted { .. }
        | EngineEvent::Retrying { .. }
        | EngineEvent::RequestSent { .. }
        | EngineEvent::TurnOpened { .. }
        | EngineEvent::CompactionOutcome { .. } => {}
        EngineEvent::Lifecycle {
            state: next,
            message: _,
        } => {
            state.lifecycle.transition_to(*next)?;
            state.lifecycle = *next;
            if matches!(
                next,
                LifecycleState::Completed | LifecycleState::Failed | LifecycleState::Cancelled
            ) {
                settle_unfinished_effects(state, *next == LifecycleState::Cancelled, emitted_at);
            }
            complete_streaming_entries(state, emitted_at);
        }
    }
    Ok(())
}

fn user_message(
    state: &ProjectionSnapshot,
    event_id: u64,
    emitted_at: u64,
    content: &str,
    source: PublicMessageSource,
) -> PublicHistoryEntry {
    PublicHistoryEntry::Message {
        metadata: entry_metadata(
            state,
            event_id,
            emitted_at,
            PublicEntryGenerationStatus::Completed,
        ),
        role: PublicMessageRole::User,
        content: vec![PublicContentBlock::Text {
            text: content.to_owned(),
        }],
        source: Some(source),
        user_display_content: None,
    }
}

fn failure_display(error: &str) -> EffectResultDisplay {
    EffectResultDisplay {
        success: false,
        message: tagged_text(error).1,
        ..EffectResultDisplay::default()
    }
}

fn settle_unfinished_effects(state: &mut ProjectionSnapshot, cancelled: bool, emitted_at: u64) {
    let reason = super::unfinished_effect_reason(cancelled);
    for entry in &mut state.history {
        let PublicHistoryEntry::Effect {
            metadata,
            state: effect_state,
            ..
        } = entry
        else {
            continue;
        };
        if metadata.generation_status == PublicEntryGenerationStatus::Completed {
            continue;
        }
        let output_text = match &*effect_state {
            PublicEffectState::Running { output_text }
            | PublicEffectState::Blocked { output_text, .. } => output_text.clone(),
            _ => String::new(),
        };
        let display = EffectResultDisplay {
            success: false,
            message: reason.to_owned(),
            ..EffectResultDisplay::default()
        };
        *effect_state = if cancelled {
            PublicEffectState::Cancelled {
                reason: reason.to_owned(),
                output_text,
                duration_ms: 0,
                display: Some(display),
                approval: EffectApproval::default(),
            }
        } else {
            PublicEffectState::Failed {
                error: PublicError {
                    message: reason.to_owned(),
                    code: None,
                    details: Value::Null,
                },
                output: Value::Null,
                output_text,
                duration_ms: 0,
                display,
                approval: EffectApproval::default(),
            }
        };
        metadata.generation_status = PublicEntryGenerationStatus::Completed;
        metadata.updated_at = emitted_at;
    }
}

fn effect_entry<'a>(
    state: &'a mut ProjectionSnapshot,
    call_id: &str,
    event: &'static str,
) -> Result<&'a mut PublicHistoryEntry, ProjectionError> {
    let lifecycle = state.lifecycle;
    state
        .history
        .iter_mut()
        .rev()
        .find(|entry| {
            matches!(entry, PublicHistoryEntry::Effect { tool_call_id, .. }
                if tool_call_id == call_id)
        })
        .ok_or(ProjectionError::IllegalTransition {
            from: lifecycle,
            event,
        })
}

fn subagent_child_session(display: &Value) -> Option<String> {
    let effect = display.get("effect")?;
    ["publicSessionId", "childSessionId"]
        .iter()
        .find_map(|key| effect.get(*key).and_then(Value::as_str))
        .filter(|session_id| !session_id.is_empty())
        .map(str::to_owned)
}

fn entry_metadata(
    state: &ProjectionSnapshot,
    event_id: u64,
    emitted_at: u64,
    generation_status: PublicEntryGenerationStatus,
) -> PublicEntryMetadata {
    let id = state.turn_id.as_ref().map_or_else(
        || format!("entry-{event_id}"),
        |turn_id| format!("entry-{turn_id}-{event_id}"),
    );
    PublicEntryMetadata {
        input_entry_id: None,
        id,
        session_id: state.session_id.clone(),
        turn_id: state.turn_id.clone(),
        created_at: emitted_at,
        updated_at: emitted_at,
        generation_status,
        related_entry_id: None,
    }
}

fn claim_identity(state: &ProjectionSnapshot, entry: &mut PublicHistoryEntry, id: Option<&str>) {
    let Some(id) = id.filter(|id| !id.is_empty()) else {
        return;
    };
    if state
        .history
        .iter()
        .any(|existing| existing.metadata().id == id)
    {
        return;
    }
    entry.metadata_mut().id = id.to_owned();
}

fn effect_metadata(
    state: &ProjectionSnapshot,
    call_id: &str,
    event_id: u64,
    emitted_at: u64,
) -> PublicEntryMetadata {
    let mut metadata = entry_metadata(
        state,
        event_id,
        emitted_at,
        PublicEntryGenerationStatus::InProgress,
    );
    if !call_id.is_empty() {
        call_id.clone_into(&mut metadata.id);
    }
    metadata
}

fn complete_streaming_entries(state: &mut ProjectionSnapshot, emitted_at: u64) {
    for entry in state.history.iter_mut().rev() {
        if matches!(entry, PublicHistoryEntry::Effect { .. }) {
            continue;
        }
        let metadata = entry.metadata_mut();
        if metadata.generation_status == PublicEntryGenerationStatus::Completed {
            break;
        }
        metadata.generation_status = PublicEntryGenerationStatus::Completed;
        metadata.updated_at = emitted_at;
    }
}
