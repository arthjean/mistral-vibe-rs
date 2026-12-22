use super::*;

pub(in crate::server) struct RaisedCallback {
    pub(in crate::server) callback_id: String,
    pub(in crate::server) request_id: RequestId,
    pub(in crate::server) frames: Vec<Vec<u8>>,
}

impl AppServer {
    fn approval_prompt_effect(prompt: &str) -> EffectDetail {
        let mut effect = EffectDetail::for_call("callback", &json!({}));
        effect.display.content = Some(prompt.to_owned());
        effect
    }

    pub(in crate::server) fn request_callback(
        &self,
        session_id: &str,
        turn_id: &str,
        kind: EngineCallbackKind,
        prompt: impl Into<String>,
    ) -> Result<RaisedCallback, ServerError> {
        if kind == EngineCallbackKind::ConnectorAuth {
            return Err(ServerError::UnsupportedCallbackKind(kind));
        }
        let prompt = prompt.into();
        let detail = match kind {
            EngineCallbackKind::Approval => json!({
                "kind": "approval",
                "effect": Self::approval_prompt_effect(&prompt),
                "requiredPermissions": [],
                "choices": [
                    "approve",
                    "approve_for_session",
                    "approve_permanently",
                    "deny",
                    "cancel_turn",
                ],
                "relatedEntryId": null,
            }),
            EngineCallbackKind::UserInput => json!({
                "kind": "user_input",
                "request": {
                    "questions": [{
                        "question": prompt,
                        "header": "",
                        "options": [
                            {"label": "Yes", "description": ""},
                            {"label": "No", "description": ""},
                        ],
                        "multiSelect": false,
                        "hideOther": false,
                    }],
                    "footerNote": null,
                },
                "relatedEntryId": null,
            }),
            EngineCallbackKind::ConnectorAuth => {
                return Err(ServerError::UnsupportedCallbackKind(kind));
            }
        };
        self.request_callback_with_detail(session_id, turn_id, kind, prompt, detail)
    }

    pub(in crate::server) fn request_callback_with_detail(
        &self,
        session_id: &str,
        turn_id: &str,
        kind: EngineCallbackKind,
        title: impl Into<String>,
        detail: Value,
    ) -> Result<RaisedCallback, ServerError> {
        if kind == EngineCallbackKind::ConnectorAuth {
            return Err(ServerError::UnsupportedCallbackKind(kind));
        }
        let title = title.into();
        let CallbackRequestDetail {
            detail,
            plan_review_path,
        } = parse_callback_request(kind, &title, &detail)
            .map_err(|message| ServerError::InvalidCallbackDetail(message.to_owned()))?;
        let related_entry_id = detail.related_entry_id().map(str::to_owned);
        let related = related_entry_id.clone();
        let mut sessions = self.lock_sessions();
        let session = sessions.active_turn_mut(session_id, turn_id)?;
        if session.pending_callback.is_some() {
            return Err(ServerError::CallbackConflict);
        }
        let callback_sequence = self.next_callback.fetch_add(1, Ordering::Relaxed);
        let callback_id = vibe_core::session_id::uuid_v4();
        let timestamp = now_millis();
        let callback = PublicHistoryEntry::Callback {
            metadata: PublicEntryMetadata {
                input_entry_id: None,
                id: format!("callback:{callback_id}"),
                session_id: session.id.clone(),
                turn_id: Some(turn_id.to_owned()),
                created_at: timestamp,
                updated_at: timestamp,
                generation_status: PublicEntryGenerationStatus::InProgress,
                related_entry_id,
            },
            callback_id: callback_id.clone(),
            title,
            detail,
            state: vibe_core::events::PublicCallbackState::Open,
        };
        session.status = SessionStatus::WaitingCallback;
        session.updated_at = timestamp;
        session.pending_callback = Some(PendingCallback {
            id: callback_id.clone(),
            kind,
            entry: callback.clone(),
        });
        let snapshot = session.snapshot.get_or_insert_with(|| {
            empty_projection(&session.id, Some(turn_id), LifecycleState::Running)
        });
        let mut notice = None;
        if let Some(file_path) = plan_review_path {
            let entry = PublicHistoryEntry::Notice {
                metadata: PublicEntryMetadata {
                    input_entry_id: None,
                    id: format!("notice:{callback_id}:plan-review"),
                    session_id: snapshot.session_id.clone(),
                    turn_id: Some(turn_id.to_owned()),
                    created_at: timestamp,
                    updated_at: timestamp,
                    generation_status: PublicEntryGenerationStatus::Completed,
                    related_entry_id: None,
                },
                level: vibe_core::events::PublicNoticeLevel::Info,
                message: "Plan ready for review".to_owned(),
                detail: NoticeDetail::PlanReviewStarted { file_path },
            };
            snapshot.history.push(entry.clone());
            notice = Some(entry);
        }
        if !snapshot.history.iter().any(|entry| {
            matches!(
                entry,
                PublicHistoryEntry::Callback {
                    callback_id: existing,
                    ..
                } if existing == &callback_id
            )
        }) {
            snapshot.history.push(callback.clone());
        }
        let mut frames = notice
            .iter()
            .map(|notice| entry_added_frame(session, turn_id, notice))
            .collect::<Vec<_>>();
        frames.push(entry_added_frame(session, turn_id, &callback));
        frames.extend(set_effect_state(
            session,
            turn_id,
            related.as_deref(),
            |output_text| PublicEffectState::Blocked {
                callback_id: callback_id.clone(),
                output_text,
            },
        ));
        frames.push(session_updated_frame(session));
        let request_id = RequestId::Integer(i64::try_from(callback_sequence).unwrap_or(i64::MAX));
        frames.push(encode_frame(&Envelope::Request(ServerRequest {
            jsonrpc: JsonRpcVersion::V2,
            id: request_id.clone(),
            method: "callback/call".to_owned(),
            params: result_map([("callback", json!(callback))]),
        })));
        Ok(RaisedCallback {
            callback_id,
            request_id,
            frames,
        })
    }

    pub(super) fn reject_callback(
        &self,
        route: &CallbackRoute,
        reason: &str,
    ) -> Result<(Vec<u8>, Vec<DeferredWork>), ServerError> {
        let mut sessions = self.lock_sessions();
        let session = sessions.active_turn_mut(&route.session_id, &route.turn_id)?;
        let Some(callback) = session.pending_callback.take() else {
            return Ok((Vec::new(), Vec::new()));
        };
        if callback.id != route.callback_id {
            session.pending_callback = Some(callback);
            return Err(ServerError::CallbackConflict);
        }
        session.resolved_callbacks.insert(
            callback.id.clone(),
            ResolvedCallback {
                kind: callback.kind,
                output: rejection_output(reason),
            },
        );
        session.callback_rejection = Some(reason.to_owned());
        Ok((
            Vec::new(),
            vec![DeferredWork::ResolveCallback {
                session_id: route.session_id.clone(),
                turn_id: route.turn_id.clone(),
                callback_id: route.callback_id.clone(),
                accepted: false,
                value: Some(reason.to_owned()),
            }],
        ))
    }
}

pub(super) fn entry_added_frame(
    session: &mut SessionRuntime,
    turn_id: &str,
    entry: &PublicHistoryEntry,
) -> Vec<u8> {
    let event_id = next_event_id(session);
    encode_notification(
        "history/entryAdded",
        result_map([
            ("eventId", json!(event_id)),
            ("sessionId", json!(session.id)),
            ("turnId", json!(turn_id)),
            ("entry", json!(entry)),
            ("emittedAt", json!(now_millis())),
        ]),
    )
}

pub(super) fn entry_updated_frame(
    session: &mut SessionRuntime,
    turn_id: &str,
    entry_id: &str,
    fields: &[(&str, Value)],
    updated_at: u64,
) -> Vec<u8> {
    let event_id = next_event_id(session);
    let mut patch = fields
        .iter()
        .map(|(field, value)| json!({"op": "replace", "path": format!("/{field}"), "value": value}))
        .collect::<Vec<_>>();
    patch.push(json!({"op": "replace", "path": "/updatedAt", "value": updated_at}));
    encode_notification(
        "history/entryUpdated",
        result_map([
            ("eventId", json!(event_id)),
            ("sessionId", json!(session.id)),
            ("turnId", json!(turn_id)),
            ("entryId", json!(entry_id)),
            ("patch", json!(patch)),
            ("emittedAt", json!(now_millis())),
        ]),
    )
}

pub(super) fn set_effect_state(
    session: &mut SessionRuntime,
    turn_id: &str,
    effect_id: Option<&str>,
    state: impl FnOnce(String) -> PublicEffectState,
) -> Option<Vec<u8>> {
    let effect_id = effect_id?;
    let timestamp = now_millis();
    let snapshot = session.snapshot.as_mut()?;
    let (metadata, current) = snapshot
        .history
        .iter_mut()
        .rev()
        .find_map(|entry| match entry {
            PublicHistoryEntry::Effect {
                metadata, state, ..
            } if metadata.id == effect_id => Some((metadata, state)),
            _ => None,
        })?;
    let output_text = match current {
        PublicEffectState::Running { output_text }
        | PublicEffectState::Blocked { output_text, .. } => output_text.clone(),
        _ => String::new(),
    };
    *current = state(output_text);
    metadata.updated_at = timestamp;
    let value = json!(current);
    Some(entry_updated_frame(
        session,
        turn_id,
        effect_id,
        &[("state", value)],
        timestamp,
    ))
}

pub(super) fn settled_callback_frame(
    session: &mut SessionRuntime,
    turn_id: &str,
    callback_id: &str,
) -> Option<Vec<u8>> {
    let (entry_id, fields, updated_at) =
        session
            .snapshot
            .as_ref()?
            .history
            .iter()
            .rev()
            .find_map(|entry| match entry {
                PublicHistoryEntry::Callback {
                    metadata,
                    callback_id: existing,
                    state,
                    ..
                } if existing == callback_id => Some((
                    metadata.id.clone(),
                    [
                        ("state", json!(state)),
                        ("generationStatus", json!(metadata.generation_status)),
                    ],
                    metadata.updated_at,
                )),
                _ => None,
            })?;
    Some(entry_updated_frame(
        session, turn_id, &entry_id, &fields, updated_at,
    ))
}

pub(super) fn callback_effect_id(session: &SessionRuntime, callback_id: &str) -> Option<String> {
    session
        .snapshot
        .as_ref()?
        .history
        .iter()
        .find_map(|entry| match entry {
            PublicHistoryEntry::Callback {
                metadata,
                callback_id: existing,
                ..
            } if existing == callback_id => metadata.related_entry_id.clone(),
            _ => None,
        })
}

pub(super) fn rejection_output(reason: &str) -> Value {
    json!({"error": {"message": reason}})
}

pub(super) fn finalize_turn_entries(
    session: &mut SessionRuntime,
    turn_id: &str,
    cancelled: bool,
) -> Vec<Vec<u8>> {
    let reason = vibe_core::events::unfinished_effect_reason(cancelled);
    let timestamp = now_millis();
    let mut closed = Vec::new();
    if let Some(snapshot) = session.snapshot.as_mut() {
        for entry in &mut snapshot.history {
            let metadata = entry.metadata();
            if metadata.turn_id.as_deref() != Some(turn_id)
                || metadata.generation_status == PublicEntryGenerationStatus::Completed
            {
                continue;
            }
            let mut fields = Vec::new();
            match entry {
                PublicHistoryEntry::Effect { state, .. } => {
                    let output_text = match state {
                        PublicEffectState::Running { output_text }
                        | PublicEffectState::Blocked { output_text, .. } => output_text.clone(),
                        _ => String::new(),
                    };
                    let display = EffectResultDisplay {
                        success: false,
                        verb: String::new(),
                        message: reason.to_owned(),
                        warnings: Vec::new(),
                        approval_note: None,
                        suffix: String::new(),
                    };
                    *state = if cancelled {
                        PublicEffectState::Cancelled {
                            reason: reason.to_owned(),
                            output_text,
                            duration_ms: 0,
                            display: Some(display),
                            approval: vibe_core::events::EffectApproval::default(),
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
                            approval: vibe_core::events::EffectApproval::default(),
                        }
                    };
                    fields.push(("state", json!(state)));
                }
                PublicHistoryEntry::Callback { state, .. } => {
                    *state = PublicCallbackState::Cancelled {
                        reason: reason.to_owned(),
                    };
                    fields.push(("state", json!(state)));
                }
                _ => {}
            }
            fields.push(("generationStatus", json!("completed")));
            let metadata = entry.metadata_mut();
            metadata.generation_status = PublicEntryGenerationStatus::Completed;
            metadata.updated_at = timestamp;
            closed.push((metadata.id.clone(), fields));
        }
    }
    closed
        .into_iter()
        .map(|(entry_id, fields)| {
            entry_updated_frame(session, turn_id, &entry_id, &fields, timestamp)
        })
        .collect()
}
