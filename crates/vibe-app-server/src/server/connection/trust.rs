use super::*;
use crate::startup::{
    WorkspaceTrustDecision, WorkspaceTrustError, decide_workspace_trust,
    read_untrusted_config_dirs, read_workspace_trust,
};
use vibe_core::trust::{self, TrustStore};

#[derive(Deserialize)]
struct TrustReadParams {
    #[serde(default)]
    cwd: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrustDecisionParams {
    #[serde(deserialize_with = "decision")]
    decision: WorkspaceTrustDecision,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
}

fn decision<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<WorkspaceTrustDecision, D::Error> {
    let value = String::deserialize(deserializer)?;
    WorkspaceTrustDecision::parse(&value)
        .ok_or_else(|| serde::de::Error::custom(format!("unknown trust decision `{value}`")))
}

fn trust_params<T: serde::de::DeserializeOwned>(
    request: &ServerRequest,
) -> Result<T, ProtocolFault> {
    crate::wire_validation::validate_params(&request.method, &request.params).map_err(rejected)
}

fn refused(error: &WorkspaceTrustError) -> ProtocolFault {
    ProtocolFault::plain(ProtocolErrorCode::InvalidParams, error.to_string())
}

impl ServerConnection {
    pub(super) fn trust_request(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.answer_trust(request))
    }

    fn trust_store(&self) -> TrustStore {
        TrustStore::for_vibe_home(self.server.workspace.vibe_home())
    }

    fn trust_directory(&self, cwd: Option<&str>) -> PathBuf {
        cwd.map_or_else(
            || self.server.workspace.working_directory().to_path_buf(),
            PathBuf::from,
        )
    }

    fn answer_trust(&mut self, request: ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let store = self.trust_store();
        let answer = match request.method.as_str() {
            "workspace/trust/status" => {
                let params: TrustReadParams = trust_params(&request)?;
                read_workspace_trust(&store, &self.trust_directory(params.cwd.as_deref()))
            }
            "workspace/trust/untrustedConfig" => {
                let params: TrustReadParams = trust_params(&request)?;
                read_untrusted_config_dirs(&store, &self.trust_directory(params.cwd.as_deref()))
            }
            _ => {
                let params: TrustDecisionParams = trust_params(&request)?;
                let decision = params.decision;
                match params.session_id {
                    Some(session_id) => {
                        return self.decide_session_trust(
                            request.id,
                            &store,
                            &session_id,
                            params.cwd.as_deref(),
                            decision,
                        );
                    }
                    None => decide_workspace_trust(
                        &store,
                        &self.trust_directory(params.cwd.as_deref()),
                        decision,
                    )
                    .map_err(|error| refused(&error))?,
                }
            }
        };
        Ok(success_batch(request.id, answer.into_iter().collect()))
    }

    fn decide_session_trust(
        &mut self,
        id: RequestId,
        store: &TrustStore,
        session_id: &str,
        requested: Option<&str>,
        decision: WorkspaceTrustDecision,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let (working_directory, busy) = {
            let sessions = self.server.lock_sessions();
            let session = sessions.get(session_id).ok_or_else(|| {
                ProtocolFault::new(
                    ProtocolErrorCode::NotFound,
                    format!("Session not found: {session_id}"),
                )
            })?;
            (
                session.working_directory.clone(),
                session.active_turn.is_some(),
            )
        };
        if let Some(batch) = self.attachment_error(id.clone(), session_id) {
            return Ok(batch);
        }
        let target = trust::resolve(Path::new(&working_directory));
        if requested.is_some_and(|requested| trust::resolve(Path::new(requested)) != target) {
            return Err(refused(&WorkspaceTrustError::OutsideSession));
        }
        let grant = matches!(
            decision,
            WorkspaceTrustDecision::TrustRepository | WorkspaceTrustDecision::TrustDirectory
        );
        if grant && busy {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                format!("Session {session_id} is running a turn"),
            ));
        }
        let answer =
            decide_workspace_trust(store, &target, decision).map_err(|error| refused(&error))?;
        if !grant {
            return Ok(success_batch(id, answer.into_iter().collect()));
        }
        let trusted = store.is_trusted(&target) == Some(true);
        if let Some(session) = self.server.lock_sessions().get_mut(session_id) {
            session.intent.trusted = trusted;
        }
        self.server
            .refresh_session_workspace_tools(session_id)
            .map_err(|error| ProtocolFault::internal(error.to_string()))?;
        self.server
            .reload_session_hooks(session_id)
            .map_err(|error| ProtocolFault::internal(error.to_string()))?;
        let mut batch = success_batch(id, answer.into_iter().collect());
        batch.outbound.extend(signal_frames(
            &self.server,
            session_id,
            &ResourceSignals {
                runtime_updated: true,
                ..ResourceSignals::default()
            },
        ));
        Ok(batch)
    }
}
