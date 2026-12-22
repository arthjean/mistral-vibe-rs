use super::*;
use crate::workspace::{history_entry_id, reference_message_index};
use vibe_core::compaction::context::is_compaction_context_message;
use vibe_core::events::detail::persisted_effect_state;

pub(super) fn public_session_status(session: &SessionRuntime) -> Value {
    match session.status {
        SessionStatus::Idle | SessionStatus::Cancelled => json!({"type": "idle"}),
        SessionStatus::Running => json!({
            "type": "running",
            "activeTurnId": session.active_turn,
        }),
        SessionStatus::WaitingCallback => json!({
            "type": "blocked",
            "activeTurnId": session.active_turn,
            "callbackId": session.pending_callback.as_ref().map(|callback| &callback.id),
            "reason": session
                .pending_callback
                .as_ref()
                .map_or("approval", |callback| match callback.kind {
                    EngineCallbackKind::Approval => "approval",
                    EngineCallbackKind::UserInput => "user_input",
                    EngineCallbackKind::ConnectorAuth => "connector_auth",
                }),
        }),
        SessionStatus::Failed => json!({
            "type": "failed",
            "message": session
                .latest_turn
                .as_ref()
                .and_then(|turn| turn.error.as_ref())
                .map_or("Turn failed", |error| error.message.as_str()),
        }),
        SessionStatus::Closed => json!({"type": "archived"}),
    }
}

pub(crate) fn message_preview(messages: &[vibe_core::events::ModelMessage]) -> Option<String> {
    messages.iter().find_map(|message| match message {
        vibe_core::events::ModelMessage::User {
            content,
            injected: false,
            ..
        } if !content.is_empty() => Some(content.chars().take(160).collect()),
        _ => None,
    })
}

fn previewing_message(entry: &PublicHistoryEntry) -> Option<(&[PublicContentBlock], bool)> {
    match entry {
        PublicHistoryEntry::Message {
            metadata,
            role: PublicMessageRole::User,
            content,
            source,
            ..
        } => {
            let harness = *source == Some(PublicMessageSource::Harness);
            let turn_id = metadata.turn_id.as_deref();
            (!harness || turn_id.is_none_or(|turn_id| turn_id.starts_with("injection:")))
                .then_some((content.as_slice(), harness && turn_id.is_none()))
        }
        _ => None,
    }
}

#[must_use]
pub fn entry_preview(entry: &PublicHistoryEntry) -> Option<String> {
    let (content, _) = previewing_message(entry)?;
    Some(content_text(content))
        .filter(|text| !text.is_empty())
        .map(|text| text.chars().take(160).collect())
}

pub(super) fn session_preview(session: &SessionRuntime, history: &[PublicHistoryEntry]) -> String {
    let since_clear = history
        .iter()
        .rposition(
            |entry| matches!(entry, PublicHistoryEntry::Checkpoint { kind, .. } if kind == "clear"),
        )
        .map_or(0, |index| index + 1);
    let persisted = || message_preview(&session.persisted.as_ref()?.messages);
    history
        .get(since_clear..)
        .unwrap_or_default()
        .iter()
        .find_map(|entry| {
            let (content, replayed) = previewing_message(entry)?;
            replayed
                .then(persisted)
                .flatten()
                .or_else(|| Some(content_text(content)).filter(|text| !text.is_empty()))
        })
        .or_else(persisted)
        .map(|text| text.chars().take(160).collect::<String>())
        .unwrap_or_default()
}

pub(super) fn public_session_state(session: &SessionRuntime) -> Value {
    let history = session
        .snapshot
        .as_ref()
        .map(|snapshot| snapshot.history.clone())
        .unwrap_or_default();
    let status = public_session_status(session);
    let preview = session_preview(session, &history);
    let parent_session_id = session
        .persisted
        .as_ref()
        .and_then(|persisted| persisted.metadata.parent_session_id.as_deref());
    let retained_from = history.len().saturating_sub(PUBLIC_HISTORY_LIMIT);
    let history_before_cursor = (retained_from > 0)
        .then(|| {
            history
                .get(retained_from)
                .map(|entry| entry.metadata().id.clone())
        })
        .flatten();
    let turns = session
        .turns
        .get(session.turns.len().saturating_sub(PUBLIC_HISTORY_LIMIT)..)
        .unwrap_or_default();
    let mut workspace_roots = vec![&session.working_directory];
    for root in &session.intent.add_directories {
        if !workspace_roots.contains(&root) {
            workspace_roots.push(root);
        }
    }
    json!({
        "format": "vibe.public-session-state/v1",
        "eventId": session.event_watermark,
        "session": {
            "id": session.id,
            "rootSessionId": parent_session_id.unwrap_or(&session.id),
            "parentSessionId": parent_session_id,
            "title": session.snapshot.as_ref().and_then(|snapshot| snapshot.title.as_ref()),
            "preview": preview,
            "status": status,
            "createdAt": session.created_at,
            "updatedAt": session.updated_at,
            "bumpedAt": session.bumped_at,
            "pinnedAt": null,
            "archivedAt": session
                .persisted
                .as_ref()
                .and_then(|persisted| persisted.metadata.archived_at.as_deref())
                .and_then(vibe_core::time::parse_iso_millis),
            "isUnseen": false,
            "cwd": session.displayed_workdir.as_ref().unwrap_or(&session.working_directory),
            "workspaceRoots": workspace_roots,
            "worktree": null,
            "model": session.intent.model.as_ref().or(session.active_model_alias.as_ref()),
            "reasoningEffort": null,
            "agent": session.agent_summary,
            "tokenUsage": {
                "inputTokens": session.stats.session_prompt_tokens,
                "outputTokens": session.stats.session_completion_tokens,
                "totalTokens": session
                    .stats
                    .session_prompt_tokens
                    .saturating_add(session.stats.session_completion_tokens),
            },
            "contextUsage": null,
            "harness": null,
        },
        "isQuiescent": !session.title_in_flight,
        "history": history.get(retained_from..).unwrap_or_default(),
        "historyBeforeCursor": history_before_cursor,
        "turns": turns,
        "activeCallbacks": session
            .pending_callback
            .iter()
            .map(|callback| callback.entry.clone())
            .collect::<Vec<_>>(),
        "childSessions": [],
        "backgroundProcesses": [],
        "turnQueue": {"items": [], "paused": false, "maxItems": TURN_QUEUE_MAX_ITEMS},
        "retrying": null,
    })
}

pub(super) fn empty_projection(
    session_id: &str,
    turn_id: Option<&str>,
    lifecycle: LifecycleState,
) -> ProjectionSnapshot {
    ProjectionSnapshot {
        session_id: session_id.to_owned(),
        turn_id: turn_id.map(ToOwned::to_owned),
        handoff_cause: None,
        watermark: 0,
        lifecycle,
        title: None,
        history: Vec::new(),
    }
}

pub(super) fn checkpoint_entry(
    session_id: &str,
    kind: &str,
    message: &str,
    details: Value,
) -> PublicHistoryEntry {
    let timestamp = now_millis();
    PublicHistoryEntry::Checkpoint {
        metadata: vibe_core::events::PublicEntryMetadata {
            input_entry_id: None,
            id: format!("checkpoint:{kind}:{}", vibe_core::session_id::uuid_v4()),
            session_id: session_id.to_owned(),
            turn_id: None,
            created_at: timestamp,
            updated_at: timestamp,
            generation_status: vibe_core::events::PublicEntryGenerationStatus::Completed,
            related_entry_id: None,
        },
        kind: kind.to_owned(),
        message: Some(message.to_owned()),
        details,
    }
}

pub(super) const PUBLIC_HISTORY_LIMIT: usize = 200;

const TURN_QUEUE_MAX_ITEMS: u32 = 32;

fn effect_id(call_id: &String) -> Option<&String> {
    (!call_id.is_empty()).then_some(call_id)
}

pub(super) fn persisted_projection(
    hydrated: &HydratedSession,
    history_limit: u16,
    working_directory: &str,
) -> ProjectionSnapshot {
    let working_directory = Some(Path::new(working_directory));
    let session_id = &hydrated.metadata.id;
    let base_timestamp = crate::host::now_millis();
    let mut effect_indices = BTreeMap::<String, usize>::new();
    let mut history = Vec::new();
    let metadata = |index: usize, suffix: &str, id: Option<&String>| PublicEntryMetadata {
        input_entry_id: None,
        id: id.cloned().unwrap_or_else(|| {
            history_entry_id(reference_message_index(&hydrated.messages, index), suffix)
        }),
        session_id: session_id.clone(),
        turn_id: None,
        created_at: base_timestamp.saturating_add(u64::try_from(index).unwrap_or(u64::MAX)),
        updated_at: base_timestamp.saturating_add(u64::try_from(index).unwrap_or(u64::MAX)),
        generation_status: PublicEntryGenerationStatus::Completed,
        related_entry_id: None,
    };
    for (index, message) in hydrated.messages.iter().enumerate() {
        match message {
            ModelMessage::System { .. } => {}
            message if is_compaction_context_message(message) => {
                let message_id = match message {
                    ModelMessage::User {
                        message_id: Some(message_id),
                        ..
                    } => message_id.clone(),
                    _ => history_entry_id(
                        reference_message_index(&hydrated.messages, index),
                        "compaction",
                    ),
                };
                history.push(PublicHistoryEntry::Checkpoint {
                    metadata: metadata(
                        index,
                        "compaction",
                        Some(&format!("checkpoint:compaction:{message_id}")),
                    ),
                    kind: "compaction".to_owned(),
                    message: Some("Context compacted".to_owned()),
                    details: json!({}),
                });
            }
            ModelMessage::User {
                injected: true,
                manual_shell,
                ..
            } => {
                if let Some(record) = manual_shell {
                    history.push(super::manual_shell::restored_shell_entry(
                        session_id, record,
                    ));
                }
            }
            ModelMessage::User {
                content,
                message_id,
                attachments,
                user_display_content,
                input_text,
                ..
            } => history.push(PublicHistoryEntry::Message {
                metadata: metadata(index, "user", message_id.as_ref()),
                role: PublicMessageRole::User,
                content: Some(input_text.as_ref().unwrap_or(content))
                    .filter(|text| !text.is_empty())
                    .map(|text| PublicContentBlock::Text { text: text.clone() })
                    .into_iter()
                    .chain(attachments.iter().cloned())
                    .collect(),
                source: Some(PublicMessageSource::Harness),
                user_display_content: user_display_content.clone(),
            }),
            ModelMessage::Assistant {
                content,
                reasoning,
                tool_calls,
                message_id,
                reasoning_message_id,
                ..
            } => {
                if let Some(reasoning) = reasoning.as_ref().filter(|value| !value.is_empty()) {
                    history.push(PublicHistoryEntry::Reasoning {
                        metadata: metadata(index, "reasoning", reasoning_message_id.as_ref()),
                        text: reasoning.clone(),
                        summary: Vec::new(),
                    });
                }
                if !content.is_empty() {
                    history.push(PublicHistoryEntry::Message {
                        metadata: metadata(index, "assistant", message_id.as_ref()),
                        role: PublicMessageRole::Assistant,
                        content: vec![PublicContentBlock::Text {
                            text: content.clone(),
                        }],
                        source: Some(PublicMessageSource::Harness),
                        user_display_content: None,
                    });
                }
                for tool_call in tool_calls {
                    let detail = if tool_call.presentation.is_some() {
                        EffectDetail::for_encoded_call_at(
                            &tool_call.name,
                            &tool_call.arguments,
                            working_directory,
                        )
                    } else {
                        EffectDetail::generic(&tool_call.name, Some(&tool_call.arguments))
                    };
                    effect_indices.insert(tool_call.id.clone(), history.len());
                    history.push(PublicHistoryEntry::Effect {
                        metadata: metadata(index, "effect", effect_id(&tool_call.id)),
                        title: tool_call.name.clone(),
                        state: persisted_effect_state(&detail, None),
                        detail: Box::new(detail),
                        tool_call_id: tool_call.id.clone(),
                    });
                }
            }
            ModelMessage::Tool {
                call_id,
                content,
                name,
                result,
                ..
            } => {
                let answer = Some((content.as_str(), result.as_deref()));
                if let Some(&position) = effect_indices.get(call_id) {
                    if let Some(PublicHistoryEntry::Effect { detail, state, .. }) =
                        history.get_mut(position)
                    {
                        *state = persisted_effect_state(detail, answer);
                    }
                    continue;
                }
                let title = if name.is_empty() {
                    "tool"
                } else {
                    name.as_str()
                };
                let detail = EffectDetail::generic(title, None);
                history.push(PublicHistoryEntry::Effect {
                    metadata: metadata(index, "effect", effect_id(call_id)),
                    title: title.to_owned(),
                    state: persisted_effect_state(&detail, answer),
                    detail: Box::new(detail),
                    tool_call_id: call_id.clone(),
                });
            }
        }
    }
    history.sort_by_key(|entry| entry.metadata().created_at);
    let retained_from = history.len().saturating_sub(usize::from(history_limit));
    history.drain(..retained_from);
    ProjectionSnapshot {
        session_id: session_id.clone(),
        turn_id: None,
        handoff_cause: None,
        watermark: 0,
        lifecycle: LifecycleState::Idle,
        title: hydrated.metadata.title.clone(),
        history,
    }
}
