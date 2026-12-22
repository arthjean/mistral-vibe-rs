use super::*;
use crate::server::projection::session_preview;
use crate::server::session_callbacks::{
    callback_effect_id, entry_added_frame, rejection_output, set_effect_state,
    settled_callback_frame,
};
use crate::server::turns::preview_updated_frame;
use crate::server::unified::params::CallbackResultParams;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallbackResultRequest {
    session_id: String,
    #[serde(flatten)]
    result: CallbackResultParams,
}

#[derive(Clone, Copy)]
pub(super) enum SteerAnswer {
    Turn,
    LastEvent,
}

impl ServerConnection {
    pub(super) fn turn_start(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.start_turn(request))
    }

    fn start_turn(&mut self, request: ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let mut params = from_params::<TurnStartParams>(&request.params)?;
        let scheduled = scheduled_loop_turn(&params.user_display_content)
            .map_err(ProtocolFault::invalid_params)?;
        let mut prompt = content_text(&params.input);
        if let Some(batch) = self.attachment_error(request.id.clone(), &params.session_id) {
            return Ok(batch);
        }
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        if session.active_turn.is_some() {
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::Conflict,
                "A turn is already running",
            ));
        }
        if !session.turn_queue.is_empty() {
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::Conflict,
                "Resume queued turns before starting a new turn",
            ));
        }
        if session.compaction_pending || session.status == SessionStatus::Closed {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Session cannot start another turn",
            ));
        }
        if let Some(operation) = &session.shell_operation {
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::Conflict,
                format!("Session is already running shell {}", operation.id),
            ));
        }
        if let Some(operation_id) = &session.teleport_operation {
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::Conflict,
                format!("Session is already running teleport {operation_id}"),
            ));
        }
        let mut loop_notice = None;
        if let Some((loop_id, fired_at)) = scheduled {
            let fire = self.server.projects.fire_loop_for_session(
                &loop_id,
                &session.id,
                fired_at,
                true,
            )?;
            prompt.clone_from(&fire.prompt);
            params.input = vec![PublicContentBlock::Text { text: fire.prompt }];
            params.user_display_content = Some(json!({
                "kind": "scheduled_loop",
                "loopId": fire.loop_id,
                "firedAt": fired_at,
            }));
            session.active_scheduled_loop = Some(loop_id);
            loop_notice = Some((fire.notice, fired_at));
        }
        let turn = self.open_turn(session, params.injected, None)?;
        let turn_id = turn.id.clone();
        let started_at = turn.started_at;
        let canonical_session_id = session.id.clone();
        let last_event_id = session.event_watermark;
        let activity = self.accept_user_activity(session, started_at)?;
        drop(sessions);
        let mut outbound = vec![success_bytes(
            request.id,
            result_map([("lastEventId", json!(last_event_id)), ("turn", json!(turn))]),
        )];
        outbound.extend(self.user_activity_frames(&canonical_session_id, activity));
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(&canonical_session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        if let Some((mut notice, fired_at)) = loop_notice {
            let event_id = next_event_id(session);
            notice.params.insert("eventId".to_owned(), json!(event_id));
            notice
                .params
                .insert("sessionId".to_owned(), json!(canonical_session_id.clone()));
            notice
                .params
                .insert("turnId".to_owned(), json!(turn_id.clone()));
            notice.params.insert(
                "emittedAt".to_owned(),
                json!(fired_at.saturating_mul(1_000)),
            );
            if let Some(entry) = notice.params.get_mut("entry") {
                entry["id"] = json!(format!("scheduled-loop:{turn_id}"));
                entry["sessionId"] = json!(canonical_session_id.clone());
                entry["turnId"] = json!(turn_id.clone());
            }
            outbound.push(encode_notification(&notice.method, notice.params));
        }
        Ok(DispatchBatch {
            outbound,
            deferred: vec![DeferredWork::RunTurn {
                session_id: canonical_session_id,
                turn_id,
                prompt,
                input: params.input,
                injected: params.injected,
                client_user_message_id: params.client_user_message_id,
                auto_title: params.auto_title,
                user_display_content: params.user_display_content,
                mention_stats: params.mention_stats,
            }],
            close_after_flush: false,
        })
    }

    pub(super) fn open_turn(
        &self,
        session: &mut SessionRuntime,
        injected: bool,
        queue_item_id: Option<String>,
    ) -> Result<PublicTurn, ProtocolFault> {
        if let Some(published) = self.server.workspace.publish_draft(&session.id)? {
            session.persisted = Some(published);
        }
        let turn_id = self.server.mint_turn_id();
        if let Some(review) = &session.review {
            let message_index = review_message_index(&self.server.workspace, session)?;
            review
                .begin_turn_at(message_index)
                .map_err(|error| ProtocolFault::from(ServerError::Resource(error.to_string())))?;
        }
        session.active_turn = Some(turn_id.clone());
        session.stats.injected_turn = injected;
        let started_at = now_millis();
        session.active_turn_started_at = Some(started_at);
        session.status = SessionStatus::Running;
        let turn = PublicTurn {
            input_entry_id: None,
            id: turn_id,
            session_id: session.id.clone(),
            status: PublicTurnStatus::InProgress,
            started_at,
            completed_at: None,
            error: None,
            stop_reason: None,
            queue_item_id,
        };
        session.record_turn(turn.clone());
        session.updated_at = started_at;
        Ok(turn)
    }

    pub(super) fn accept_user_activity(
        &self,
        session: &mut SessionRuntime,
        now: u64,
    ) -> Result<(bool, Option<Vec<u8>>), ProtocolFault> {
        let pinned = self.pin_session_model(session)?;
        Ok((pinned, self.bump_session(session, now)?))
    }

    pub(super) fn pin_session_model(
        &self,
        session: &mut SessionRuntime,
    ) -> Result<bool, ProtocolFault> {
        if !self.server.workspace.persists_runtime_sessions() {
            return Ok(false);
        }
        let Some(alias) = self
            .server
            .workspace
            .session_model(&crate::server::turns::prompt_scope(session, None))
            .ok()
            .flatten()
            .map(|model| model.alias)
            .or_else(|| self.server.workspace.active_model_alias())
        else {
            return Ok(false);
        };
        if session.pinned_model.as_deref() == Some(alias.as_str()) {
            return Ok(false);
        }
        let store = self.server.workspace.session_store();
        if let Ok(mut hydrated) = store.open(&session.id) {
            store
                .persist_active_model(&mut hydrated.metadata, &alias)
                .map_err(|error| ProtocolFault::internal(error.to_string()))?;
        }
        session.pinned_model = Some(alias);
        Ok(true)
    }

    pub(super) fn bump_session(
        &self,
        session: &mut SessionRuntime,
        now: u64,
    ) -> Result<Option<Vec<u8>>, ProtocolFault> {
        bump_session(&self.server.workspace, session, now).map_err(ProtocolFault::internal)
    }

    pub(super) fn user_activity_frames(
        &self,
        session_id: &str,
        (pinned, bumped): (bool, Option<Vec<u8>>),
    ) -> Vec<Vec<u8>> {
        let runtime = pinned
            .then(|| self.runtime_updated_frame(session_id))
            .flatten();
        runtime.into_iter().chain(bumped).collect()
    }

    pub(super) fn turn_steer(&mut self, request: ServerRequest) -> DispatchBatch {
        self.steer_turn(request, SteerAnswer::Turn)
    }

    pub(super) fn steer_turn(
        &mut self,
        request: ServerRequest,
        answer: SteerAnswer,
    ) -> DispatchBatch {
        let params = match from_params::<TurnSteerParams>(&request.params) {
            Ok(params) => params,
            Err(rejection) => {
                return ProtocolFault::from(rejection).into_batch(request.id);
            }
        };
        let session_id = params.session_id.clone();
        let turn_id = params.expected_turn_id.clone();
        let content = decoded_prompt(&params.input);
        let inject_invoked_skill = params.inject_invoked_skill;
        let expected_turn_id = params.expected_turn_id.clone();
        let lookup_turn_id = expected_turn_id.clone();
        self.mutate_active_turn(request.id, &params.session_id, &lookup_turn_id, |session| {
            if session.status != SessionStatus::Running {
                return Err(ProtocolFault::new(
                    ProtocolErrorCode::NotSteerable,
                    "Turn is not steerable",
                ));
            }
            session.steering.push(content.clone());
            session.updated_at = now_millis();
            let result = match answer {
                SteerAnswer::Turn => result_map([("turnId", json!(turn_id))]),
                SteerAnswer::LastEvent => {
                    result_map([("lastEventId", json!(session.event_watermark))])
                }
            };
            Ok((
                result,
                vec![DeferredWork::SteerTurn {
                    session_id,
                    turn_id: expected_turn_id,
                    content,
                    inject_invoked_skill,
                }],
            ))
        })
    }

    pub(super) fn context_inject(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.inject_context(request))
    }

    fn inject_context(&mut self, request: ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let params = from_params::<ContextInjectParams>(&request.params)?;
        if let Some(batch) = self.attachment_error(request.id.clone(), &params.session_id) {
            return Ok(batch);
        }
        let content = decoded_prompt(&params.input);
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        if session.active_turn.is_some() || session.status != SessionStatus::Idle {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Use turn/steer while a turn is active",
            ));
        }
        let timestamp = now_millis();
        session.context.push(content.clone());
        session.updated_at = timestamp;
        let persist = !params.inject_invoked_skill;
        if !params.as_message {
            let persisted = persist
                && self
                    .server
                    .persist_injected_message(session, &content, None, None)?;
            return Ok(DispatchBatch {
                outbound: vec![success_bytes(
                    request.id,
                    result_map([("entries", json!([]))]),
                )],
                deferred: (!persisted)
                    .then_some(DeferredWork::InjectContext {
                        session_id: params.session_id,
                        content,
                        as_message: false,
                        inject_invoked_skill: params.inject_invoked_skill,
                    })
                    .into_iter()
                    .collect(),
                close_after_flush: false,
            });
        }
        let turn_id = format!("injection:{}", vibe_core::session_id::uuid_v4());
        let entry_id = params
            .client_user_message_id
            .clone()
            .unwrap_or_else(vibe_core::session_id::uuid_v4);
        let entry = PublicHistoryEntry::Message {
            metadata: PublicEntryMetadata {
                input_entry_id: None,
                id: entry_id.clone(),
                session_id: session.id.clone(),
                turn_id: Some(turn_id.clone()),
                created_at: timestamp,
                updated_at: timestamp,
                generation_status: PublicEntryGenerationStatus::Completed,
                related_entry_id: None,
            },
            role: PublicMessageRole::User,
            content: params.input,
            source: Some(PublicMessageSource::Harness),
            user_display_content: None,
        };
        let history = session
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.history.clone())
            .unwrap_or_default();
        let had_preview = !session_preview(session, &history).is_empty();
        session.projection().history.push(entry.clone());
        let mut outbound = vec![entry_added_frame(session, &turn_id, &entry)];
        if !had_preview {
            outbound.push(preview_updated_frame(session, &content));
        }
        let persisted = persist
            && self
                .server
                .persist_injected_message(session, &content, Some(&entry_id), None)?;
        outbound.push(success_bytes(
            request.id,
            result_map([("entries", json!([entry]))]),
        ));
        Ok(DispatchBatch {
            outbound,
            deferred: (!persisted)
                .then_some(DeferredWork::InjectContext {
                    session_id: params.session_id,
                    content,
                    as_message: true,
                    inject_invoked_skill: params.inject_invoked_skill,
                })
                .into_iter()
                .collect(),
            close_after_flush: false,
        })
    }

    pub(super) fn turn_interrupt(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.interrupt_turn(request))
    }

    fn interrupt_turn(&mut self, request: ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let params = from_params::<TurnParams>(&request.params)?;
        if let Some(batch) = self.attachment_error(request.id.clone(), &params.session_id) {
            return Ok(batch);
        }
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        if session.active_turn.as_deref() != Some(&params.expected_turn_id) {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::StaleTurn,
                "Turn is stale",
            ));
        }
        let completed_at = now_millis();
        if let Some(loop_id) = &session.active_scheduled_loop {
            self.server
                .projects
                .finish_loop_fire(loop_id, completed_at / 1_000)?;
        }
        if let Some(review) = &session.review {
            review
                .seal_turn()
                .map_err(|error| ProtocolFault::from(ServerError::Resource(error.to_string())))?;
            self.server.publish_retention_notice(review);
        }
        let started_at = session.active_turn_started_at.unwrap_or_default();
        let canonical_session_id = session.id.clone();
        session.active_turn = None;
        session.active_turn_started_at = None;
        session.active_scheduled_loop = None;
        session.status = SessionStatus::Cancelled;
        session.record_turn(PublicTurn {
            input_entry_id: None,
            id: params.expected_turn_id.clone(),
            session_id: canonical_session_id,
            status: PublicTurnStatus::Interrupted,
            started_at,
            completed_at: Some(completed_at),
            error: None,
            stop_reason: None,
            queue_item_id: None,
        });
        session.updated_at = completed_at;
        cancel_pending_callback(session, "Turn was interrupted");
        let status = session_updated_frame(session);
        Ok(DispatchBatch {
            outbound: vec![
                success_bytes(request.id, result_map([("interrupted", json!(true))])),
                status,
            ],
            deferred: vec![DeferredWork::InterruptTurn {
                session_id: params.session_id,
                turn_id: params.expected_turn_id,
            }],
            close_after_flush: false,
        })
    }

    pub(super) fn reference_callback_result(
        &mut self,
        request: ServerRequest,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let CallbackResultRequest {
            session_id,
            result:
                CallbackResultParams {
                    callback_id,
                    output,
                    error,
                    ..
                },
        } = from_params(&request.params)?;
        let mut outbound = Vec::new();
        let deferred;
        if let Some(error) = error {
            let (status, work) =
                self.reject_named_callback(&session_id, &callback_id, &error.message)?;
            outbound.extend(status);
            deferred = work;
        } else if let Some(output) = output {
            let output =
                wire_validation::validate_nested_field("callback/result", "output", &output)
                    .map_err(|issues| self.rejected("callback/result", &issues))?;
            let (frames, work) = self.answer_named_callback(&session_id, &callback_id, output)?;
            outbound = frames;
            deferred = work;
        } else {
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::InvalidParams,
                "Callback result must include output or error",
            ));
        }
        let last_event_id = self
            .server
            .lock_sessions()
            .get(&session_id)
            .map_or(0, |session| session.event_watermark);
        outbound.push(success_bytes(
            request.id,
            result_map([
                ("lastEventId", json!(last_event_id)),
                ("accepted", json!(true)),
            ]),
        ));
        Ok(DispatchBatch {
            outbound,
            deferred,
            close_after_flush: false,
        })
    }

    fn answer_named_callback(
        &mut self,
        session_id: &str,
        callback_id: &str,
        output: Value,
    ) -> Result<(Vec<Vec<u8>>, Vec<DeferredWork>), ProtocolFault> {
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        let pending = session
            .pending_callback
            .as_ref()
            .filter(|callback| callback.id == callback_id)
            .cloned();
        let Some(callback) = pending else {
            let Some(resolved) = session.resolved_callbacks.get(callback_id) else {
                return Err(ProtocolFault::plain(
                    ProtocolErrorCode::NotFound,
                    format!("Callback not found: {callback_id}"),
                ));
            };
            if resolved.output == output {
                return Ok((Vec::new(), Vec::new()));
            }
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::Conflict,
                "Callback already has a different answer",
            ));
        };
        let kind = match output.get("type").and_then(Value::as_str) {
            Some("approval") => EngineCallbackKind::Approval,
            _ => EngineCallbackKind::UserInput,
        };
        if kind != callback.kind {
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::Conflict,
                "Callback answer has the wrong type",
            ));
        }
        let public = serde_json::from_value::<CallbackOutput>(output.clone())
            .map_err(|error| ProtocolFault::invalid_params(error.to_string()))?;
        let route = CallbackRoute {
            session_id: session.id.clone(),
            turn_id: session.active_turn.clone().unwrap_or_default(),
            callback_id: callback_id.to_owned(),
            answered: true,
        };
        let answer = CheckedAnswer {
            kind,
            output,
            public,
        };
        let settled = settle_answer(session, &route, answer, true);
        drop(sessions);
        self.mark_callback_answered(session_id, callback_id);
        Ok(settled)
    }

    fn reject_named_callback(
        &mut self,
        session_id: &str,
        callback_id: &str,
        message: &str,
    ) -> Result<(Option<Vec<u8>>, Vec<DeferredWork>), ProtocolFault> {
        let turn_id = {
            let sessions = self.server.lock_sessions();
            let session = sessions
                .get(session_id)
                .ok_or_else(|| session_missing("Session not found"))?;
            let pending = session
                .pending_callback
                .as_ref()
                .is_some_and(|callback| callback.id == callback_id);
            if !pending {
                if let Some(resolved) = session.resolved_callbacks.get(callback_id) {
                    if resolved.output == rejection_output(message) {
                        return Ok((None, Vec::new()));
                    }
                    return Err(ProtocolFault::plain(
                        ProtocolErrorCode::Conflict,
                        "Callback already has a different answer",
                    ));
                }
                return Err(ProtocolFault::plain(
                    ProtocolErrorCode::NotFound,
                    format!("Callback not found: {callback_id}"),
                ));
            }
            session.active_turn.clone().unwrap_or_default()
        };
        let route = CallbackRoute {
            session_id: session_id.to_owned(),
            turn_id,
            callback_id: callback_id.to_owned(),
            answered: false,
        };
        let (status, deferred) = self
            .server
            .reject_callback(&route, message)
            .map_err(|error| ProtocolFault::internal(error.to_string()))?;
        self.mark_callback_answered(session_id, callback_id);
        Ok(((!status.is_empty()).then_some(status), deferred))
    }

    fn mark_callback_answered(&mut self, session_id: &str, callback_id: &str) {
        for route in self.pending_server_requests.values_mut() {
            if route.session_id == session_id && route.callback_id == callback_id {
                route.answered = true;
            }
        }
    }

    pub(super) fn callback_respond(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.respond_to_callback(request))
    }

    fn respond_to_callback(
        &mut self,
        request: ServerRequest,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let params = from_params::<CallbackResponseParams>(&request.params)?;
        if let Some(batch) = self.attachment_error(request.id.clone(), &params.session_id) {
            return Ok(batch);
        }
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        let turn_id = session
            .active_turn
            .clone()
            .ok_or_else(|| ProtocolFault::new(ProtocolErrorCode::StaleTurn, "Turn is stale"))?;
        let Some(callback) = &session.pending_callback else {
            let kind =
                validate_callback_output(&params.output).map_err(ProtocolFault::invalid_params)?;
            let Some(resolved) = session.resolved_callbacks.get(&params.callback_id) else {
                return Err(ProtocolFault::new(
                    ProtocolErrorCode::Conflict,
                    "Callback is not pending",
                ));
            };
            if resolved.kind == kind && resolved.output == params.output {
                return Ok(success_batch(
                    request.id,
                    result_map([("status", json!("duplicate"))]),
                ));
            }
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Callback already has a different answer",
            ));
        };
        if callback.id != params.callback_id {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Callback ID does not match",
            ));
        }
        let kind = validate_callback_output_against_request(&params.output, callback)
            .map_err(ProtocolFault::invalid_params)?;
        let output =
            serde_json::from_value::<CallbackOutput>(params.output.clone()).map_err(|_| {
                ProtocolFault::invalid_params("Callback output does not match the protocol union")
            })?;
        let route = CallbackRoute {
            session_id: params.session_id.clone(),
            turn_id,
            callback_id: params.callback_id.clone(),
            answered: true,
        };
        let answer = CheckedAnswer {
            kind,
            output: params.output,
            public: output,
        };
        let (frames, deferred) = settle_answer(session, &route, answer, false);
        drop(sessions);
        self.mark_callback_answered(&params.session_id, &params.callback_id);
        let mut outbound = vec![success_bytes(
            request.id,
            result_map([("status", json!("accepted"))]),
        )];
        outbound.extend(frames);
        Ok(DispatchBatch {
            outbound,
            deferred,
            close_after_flush: false,
        })
    }

    pub(super) fn mutate_active_turn(
        &mut self,
        request_id: RequestId,
        session_id: &str,
        turn_id: &str,
        mutation: impl FnOnce(
            &mut SessionRuntime,
        )
            -> Result<(BTreeMap<String, Value>, Vec<DeferredWork>), ProtocolFault>,
    ) -> DispatchBatch {
        let id = request_id.clone();
        answered(
            id,
            self.mutate_active_turn_inner(request_id, session_id, turn_id, mutation),
        )
    }

    fn mutate_active_turn_inner(
        &mut self,
        request_id: RequestId,
        session_id: &str,
        turn_id: &str,
        mutation: impl FnOnce(
            &mut SessionRuntime,
        )
            -> Result<(BTreeMap<String, Value>, Vec<DeferredWork>), ProtocolFault>,
    ) -> Result<DispatchBatch, ProtocolFault> {
        if let Some(batch) = self.attachment_error(request_id.clone(), session_id) {
            return Ok(batch);
        }
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        if session.active_turn.as_deref() != Some(turn_id) {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::StaleTurn,
                "Turn is stale",
            ));
        }
        let (result, deferred) = mutation(session)?;
        Ok(DispatchBatch {
            outbound: vec![success_bytes(request_id, result)],
            deferred,
            close_after_flush: false,
        })
    }
}

pub(crate) fn bump_session(
    workspace: &crate::workspace::WorkspaceService,
    session: &mut SessionRuntime,
    now: u64,
) -> Result<Option<Vec<u8>>, String> {
    let bumped_at = session.bumped_at.map_or(now, |current| current.max(now));
    session.bumped_at = Some(bumped_at);
    if !workspace.persists_runtime_sessions() {
        return Ok(None);
    }
    let store = workspace.session_store();
    if let Ok(mut hydrated) = store.open(&session.id) {
        store
            .persist_bumped_at(&mut hydrated.metadata, bumped_at)
            .map_err(|error| error.to_string())?;
    }
    let event_id = next_event_id(session);
    Ok(Some(encode_notification(
        "session/updated",
        result_map([
            ("eventId", json!(event_id)),
            ("sessionId", json!(session.id)),
            (
                "patch",
                json!([{"op": "replace", "path": "/bumpedAt", "value": bumped_at}]),
            ),
            ("emittedAt", json!(now_millis())),
        ]),
    )))
}

struct CheckedAnswer {
    kind: EngineCallbackKind,
    output: Value,
    public: CallbackOutput,
}

fn settle_answer(
    session: &mut SessionRuntime,
    route: &CallbackRoute,
    answer: CheckedAnswer,
    publish_entries: bool,
) -> (Vec<Vec<u8>>, Vec<DeferredWork>) {
    let CheckedAnswer {
        kind,
        output,
        public,
    } = answer;
    let callback_id = route.callback_id.as_str();
    let cancel_turn = callback_requests_turn_cancel(&output);
    let value = serde_json::to_string(&output).ok();
    settle_pending_callback(
        session,
        callback_id,
        PublicCallbackState::Answered { output: public },
    );
    session.pending_callback = None;
    session
        .resolved_callbacks
        .insert(callback_id.to_owned(), ResolvedCallback { kind, output });
    let mut frames = Vec::new();
    if publish_entries {
        frames.extend(settled_callback_frame(session, &route.turn_id, callback_id));
        let effect_id = callback_effect_id(session, callback_id);
        frames.extend(set_effect_state(
            session,
            &route.turn_id,
            effect_id.as_deref(),
            |output_text| PublicEffectState::Running { output_text },
        ));
    }
    session.status = SessionStatus::Running;
    session.updated_at = now_millis();
    frames.push(session_updated_frame(session));
    let mut deferred = vec![DeferredWork::ResolveCallback {
        session_id: route.session_id.clone(),
        turn_id: route.turn_id.clone(),
        callback_id: callback_id.to_owned(),
        accepted: true,
        value,
    }];
    if cancel_turn {
        deferred.push(DeferredWork::InterruptTurn {
            session_id: route.session_id.clone(),
            turn_id: route.turn_id.clone(),
        });
    }
    (frames, deferred)
}
