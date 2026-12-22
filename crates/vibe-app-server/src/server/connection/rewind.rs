use super::*;
use crate::workspace::{WorkspaceServiceError, reference_message_index, rewind_entry_index};
use vibe_core::events::ModelMessage;

struct RewindTarget {
    stored: usize,
    turn: usize,
    message: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::server) struct RewindParams {
    pub(in crate::server) session_id: String,
    pub(in crate::server) entry_id: String,
    #[serde(default)]
    pub(in crate::server) restore_files: bool,
    #[serde(default)]
    pub(in crate::server) inplace: bool,
}

impl RewindParams {
    pub(in crate::server) fn read(request: &ServerRequest) -> Result<Self, ProtocolFault> {
        crate::wire_validation::validate_params(&request.method, &request.params).map_err(rejected)
    }
}

impl ServerConnection {
    pub(super) fn session_rewind_read(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.read_rewind(&request))
    }

    pub(super) fn session_rewind(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.rewind(&request))
    }

    fn read_rewind(&self, request: &ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let params = RewindParams::read(request)?;
        let (review, working_directory) = {
            let sessions = self.server.lock_sessions();
            let session = current_session(&sessions, &params.session_id)?;
            (session.review.clone(), session.working_directory.clone())
        };
        let target = self.rewind_target(&params)?;
        let paths = match review {
            Some(review) => review
                .restorable_paths_at(target.turn)
                .map_err(|error| ServerError::Resource(error.to_string()))?,
            None => Vec::new(),
        };
        let paths = absolute_paths(&working_directory, paths);
        Ok(success_batch(
            request.id.clone(),
            result_map([
                ("hasFileChanges", json!(!paths.is_empty())),
                ("paths", json!(paths)),
            ]),
        ))
    }

    fn rewind(&self, request: &ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let params = RewindParams::read(request)?;
        let mut sessions = self.server.lock_sessions();
        current_session(&sessions, &params.session_id)?;
        let key = sessions
            .key(&params.session_id)
            .map(ToOwned::to_owned)
            .ok_or_else(|| session_missing("Session not found"))?;
        if !self.attached_sessions.contains(&key) {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Session is not attached",
            ));
        }
        let RewindTarget {
            stored: index,
            turn,
            message,
        } = self.rewind_target(&params)?;
        let session = sessions
            .get_mut(&key)
            .ok_or_else(|| session_missing("Session not found"))?;
        if let Some(turn_id) = &session.active_turn {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                format!("Session is busy running turn {turn_id}"),
            ));
        }
        if session.compaction_pending {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Session is busy running lifecycle compact",
            ));
        }
        let history = session
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.history.clone())
            .unwrap_or_default();
        let position = history
            .iter()
            .position(|entry| entry.metadata().id == params.entry_id);
        let (restore_errors, restored_paths) = match (&session.review, params.restore_files) {
            (Some(review), true) => {
                let staged = review
                    .stage_restore_to_message(turn)
                    .map_err(|error| ServerError::Resource(error.to_string()))?;
                (staged.errors, staged.transaction.commit())
            }
            _ => (Vec::new(), Vec::new()),
        };
        let restored_paths = absolute_paths(&session.working_directory, restored_paths);
        let workspace = &self.server.workspace;
        let now = now_millis();
        if params.inplace {
            session.persisted = Some(workspace.truncate_session(&params.session_id, index)?);
        } else {
            let source = match workspace.publish_draft(&params.session_id)? {
                Some(published) => published,
                None => workspace.load_session(&params.session_id)?,
            };
            let draft = workspace.fork_draft(&source, index)?;
            let new_id = draft.metadata.id.clone();
            self.server
                .projects
                .rebind_session(&params.session_id, &new_id)
                .map_err(|error| ServerError::Projects(error.to_string()))?;
            sessions.rename(&key, &new_id)?;
            let session = sessions
                .get_mut(&new_id)
                .ok_or_else(|| session_missing("Session not found"))?;
            session.intent.resume = Some(new_id);
            session.persisted = Some(draft);
            session.created_at = now;
            session.bumped_at = None;
            session.event_watermark = 0;
            if let Some(snapshot) = session.snapshot.as_mut() {
                snapshot.title = None;
                snapshot.watermark = 0;
            }
        }
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or_else(|| session_missing("Session not found"))?;
        if let Some(review) = &session.review {
            review.drop_turns_from(turn);
        }
        let session_id = session.id.clone();
        let mut kept = match (position, &session.persisted) {
            (Some(position), _) => {
                let mut kept = history;
                kept.truncate(position);
                kept
            }
            (None, Some(persisted)) => {
                persisted_projection(persisted, u16::MAX, &session.working_directory).history
            }
            (None, None) => Vec::new(),
        };
        for entry in &mut kept {
            entry.rebind_session(session_id.clone());
        }
        kept.push(checkpoint_entry(
            &session_id,
            "rewind",
            "Conversation rewound",
            json!({
                "entryId": params.entry_id,
                "restoreFiles": params.restore_files,
                "inplace": params.inplace,
            }),
        ));
        session.replace_idle(kept);
        session.status = SessionStatus::Idle;
        session.updated_at = now;
        let state = public_session_state(session);
        drop(sessions);
        Ok(success_batch(
            request.id.clone(),
            result_map([
                ("message", json!(message)),
                ("restoreErrors", json!(restore_errors)),
                ("restoredPaths", json!(restored_paths)),
                ("state", state),
                ("sessionLog", self.server.session_log_summary(&session_id)),
            ]),
        ))
    }

    fn rewind_target(&self, params: &RewindParams) -> Result<RewindTarget, ProtocolFault> {
        let messages = match self.server.workspace.load_session(&params.session_id) {
            Ok(hydrated) => hydrated.messages,
            Err(WorkspaceServiceError::NotFound(_)) => Vec::new(),
            Err(error) => return Err(error.into()),
        };
        rewind_entry_index(&messages, &params.entry_id)
            .and_then(|index| match messages.get(index) {
                Some(ModelMessage::User { content, .. }) => Some(RewindTarget {
                    stored: index,
                    turn: reference_message_index(&messages, index),
                    message: content.clone(),
                }),
                _ => None,
            })
            .ok_or_else(|| {
                ProtocolFault::new(
                    ProtocolErrorCode::NotFound,
                    format!("Rewindable history entry not found: {}", params.entry_id),
                )
            })
    }
}

fn current_session<'a>(
    sessions: &'a SessionRegistry,
    session_id: &str,
) -> Result<&'a SessionRuntime, ProtocolFault> {
    sessions
        .get(session_id)
        .filter(|session| session.id == session_id)
        .ok_or_else(|| {
            ProtocolFault::new(
                ProtocolErrorCode::NotFound,
                format!("Session not found: {session_id}"),
            )
        })
}

fn absolute_paths(working_directory: &str, paths: Vec<String>) -> Vec<String> {
    paths
        .into_iter()
        .map(|path| {
            Path::new(working_directory)
                .join(&path)
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}
