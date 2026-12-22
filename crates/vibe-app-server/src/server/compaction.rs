use super::*;

impl AppServer {
    pub fn complete_manual_compaction(
        &self,
        request_id: RequestId,
        session_id: &str,
        summary: &str,
        hydrated: HydratedSession,
    ) -> DispatchBatch {
        let id = request_id.clone();
        answered(
            id,
            self.settle_manual_compaction(request_id, session_id, summary, hydrated),
        )
    }

    fn settle_manual_compaction(
        &self,
        request_id: RequestId,
        session_id: &str,
        summary: &str,
        hydrated: HydratedSession,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let (state, canonical_session_id) = {
            let mut sessions = self.lock_sessions();
            let session = sessions
                .get_mut(session_id)
                .ok_or_else(|| session_missing("Session was not found"))?;
            session.compaction_pending = false;
            if session.active_turn.is_some() {
                return Err(ProtocolFault::new(
                    ProtocolErrorCode::Conflict,
                    "Compaction reservation is stale",
                ));
            }
            if hydrated.metadata.id != session.id {
                return Err(ProtocolFault::new(
                    ProtocolErrorCode::CompactionFailed,
                    "Compaction wrote to another session",
                ));
            }
            session.status = SessionStatus::Idle;
            session.title_cadence.mark_compaction();
            let written = |key: &str| {
                hydrated
                    .metadata
                    .statistics
                    .get(key)
                    .and_then(Value::as_u64)
            };
            if let Some(prompt) = written("session_prompt_tokens") {
                session.stats.session_prompt_tokens = prompt;
            }
            if let Some(completion) = written("session_completion_tokens") {
                session.stats.session_completion_tokens = completion;
            }
            session.stats.context_tokens = 0;
            session.persisted = Some(hydrated);
            session.updated_at = now_millis();
            let checkpoint = checkpoint_entry(
                &session.id,
                "compaction",
                "Context compacted",
                json!({"summaryLength": summary.chars().count()}),
            );
            let mut history = std::mem::take(&mut session.projection().history);
            history.push(checkpoint);
            session.replace_idle(history);
            (public_session_state(session), session.id.clone())
        };
        let result = result_map([
            ("summary", json!(summary)),
            ("state", state),
            (
                "sessionLog",
                self.session_log_summary(&canonical_session_id),
            ),
        ]);
        Ok(success_batch(request_id, result))
    }

    pub fn fail_manual_compaction(
        &self,
        request_id: RequestId,
        session_id: &str,
        reason: &str,
    ) -> DispatchBatch {
        if let Some(session) = self.lock_sessions().get_mut(session_id) {
            session.compaction_pending = false;
            session.updated_at = now_millis();
        }
        error_batch(request_id, ProtocolErrorCode::CompactionFailed, reason)
    }
}
