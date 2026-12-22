use super::*;

pub(super) fn success_batch(id: RequestId, result: BTreeMap<String, Value>) -> DispatchBatch {
    DispatchBatch {
        outbound: vec![success_bytes(id, result)],
        deferred: Vec::new(),
        close_after_flush: false,
    }
}

pub(super) fn success_bytes(id: RequestId, result: BTreeMap<String, Value>) -> Vec<u8> {
    encode_frame(&Envelope::Success(SuccessResponse {
        jsonrpc: JsonRpcVersion::V2,
        id,
        result,
    }))
}

pub(super) fn error_batch(id: RequestId, code: ProtocolErrorCode, message: &str) -> DispatchBatch {
    ProtocolFault::new(code, message).into_batch(id)
}

pub(super) fn plain_error_batch(
    id: RequestId,
    code: ProtocolErrorCode,
    message: &str,
) -> DispatchBatch {
    let frame = Envelope::Error(ErrorResponse {
        jsonrpc: JsonRpcVersion::V2,
        id,
        error: ProtocolError {
            code,
            message: message.to_owned(),
            data: Value::Null,
        },
    });
    DispatchBatch {
        outbound: vec![encode_frame(&frame)],
        deferred: Vec::new(),
        close_after_flush: false,
    }
}

pub(super) fn resource_result_batch(
    id: RequestId,
    server: &AppServer,
    session_id: &str,
    result: Result<ResourceDispatch, ResourceError>,
) -> DispatchBatch {
    match result {
        Ok(mut dispatch) => {
            if let Some(state) = dispatch.signals.integrations.take() {
                lock(&server.resources).record_integrations(session_id, state);
            }
            let mut outbound = vec![success_bytes(id, dispatch.result)];
            outbound.extend(signal_frames(server, session_id, &dispatch.signals));
            DispatchBatch {
                outbound,
                deferred: Vec::new(),
                close_after_flush: false,
            }
        }
        Err(error) => resource_error_batch(id, error),
    }
}

pub(super) fn auth_required_frames(
    server: &AppServer,
    session_id: &str,
    accepted: &[serde_json::Map<String, Value>],
) -> Vec<Vec<u8>> {
    let mut frames = Vec::new();
    for params in accepted {
        frames.push(encode_notification(
            super::notification_method("mcp_catalog/authRequired"),
            params.clone().into_iter().collect(),
        ));
        if let Some(runtime) = server.runtime_snapshot(session_id) {
            frames.push(encode_notification(
                "runtime/updated",
                result_map([("sessionId", json!(session_id)), ("runtime", runtime)]),
            ));
        }
    }
    frames
}

pub(super) fn catalog_error_batch(id: RequestId, error: McpCatalogError) -> DispatchBatch {
    match error {
        McpCatalogError::Params(issues) => invalid_params_batch(
            id,
            ParamsRejection::with_issues(
                issues
                    .into_iter()
                    .map(|issue| InvalidParamsIssue {
                        path: issue.path,
                        message: issue.message,
                    })
                    .collect(),
            ),
        ),
        McpCatalogError::Refused { code, message } => plain_error_batch(id, code, &message),
    }
}

pub(super) fn signal_frames(
    server: &AppServer,
    session_id: &str,
    signals: &ResourceSignals,
) -> Vec<Vec<u8>> {
    let mut frames = auth_required_frames(server, session_id, &signals.auth_required);
    if signals.runtime_updated
        && let Some(runtime) = server.runtime_snapshot(session_id)
    {
        frames.push(encode_notification(
            "runtime/updated",
            result_map([("sessionId", json!(session_id)), ("runtime", runtime)]),
        ));
    }
    for warning in &signals.warnings {
        frames.push(encode_notification(
            "warning",
            result_map([(
                "warning",
                json!({"message": warning, "code": null, "details": null}),
            )]),
        ));
    }
    frames
}

pub(crate) enum ProtocolFault {
    InvalidParams(ParamsRejection),
    Other {
        code: ProtocolErrorCode,
        message: String,
    },
    WithData {
        code: ProtocolErrorCode,
        message: String,
        data: Value,
    },
}

impl ProtocolFault {
    pub(crate) fn new(code: ProtocolErrorCode, message: impl Into<String>) -> Self {
        let message = message.into();
        if code == ProtocolErrorCode::InvalidParams {
            return Self::InvalidParams(ParamsRejection::at_root(message));
        }
        Self::Other { code, message }
    }

    pub(crate) fn plain(code: ProtocolErrorCode, message: impl Into<String>) -> Self {
        Self::Other {
            code,
            message: message.into(),
        }
    }

    pub(crate) fn with_data(
        code: ProtocolErrorCode,
        message: impl Into<String>,
        data: Value,
    ) -> Self {
        Self::WithData {
            code,
            message: message.into(),
            data,
        }
    }

    pub(crate) fn invalid_params(message: impl Into<String>) -> Self {
        Self::InvalidParams(ParamsRejection::at_root(message.into()))
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::Other {
            code: ProtocolErrorCode::InternalError,
            message: message.into(),
        }
    }

    pub(crate) fn into_batch(self, id: RequestId) -> DispatchBatch {
        match self {
            Self::InvalidParams(rejection) => invalid_params_batch(id, rejection),
            Self::Other { code, message } => plain_error_batch(id, code, &message),
            Self::WithData {
                code,
                message,
                data,
            } => DispatchBatch {
                outbound: vec![encode_frame(&Envelope::Error(ErrorResponse {
                    jsonrpc: JsonRpcVersion::V2,
                    id,
                    error: ProtocolError {
                        code,
                        message,
                        data,
                    },
                }))],
                ..DispatchBatch::default()
            },
        }
    }
}

impl From<ParamsRejection> for ProtocolFault {
    fn from(rejection: ParamsRejection) -> Self {
        Self::InvalidParams(rejection)
    }
}

impl From<ResourceError> for ProtocolFault {
    fn from(error: ResourceError) -> Self {
        match error {
            ResourceError::MethodNotFound(message) => {
                Self::new(ProtocolErrorCode::MethodNotFound, message)
            }
            ResourceError::InvalidParams(message) => Self::invalid_params(message),
            ResourceError::NotFound(message) => Self::new(ProtocolErrorCode::NotFound, message),
            ResourceError::Conflict(message) | ResourceError::Unavailable(message) => {
                Self::new(ProtocolErrorCode::Conflict, message)
            }
        }
    }
}

impl From<WorkspaceServiceError> for ProtocolFault {
    fn from(error: WorkspaceServiceError) -> Self {
        match error {
            WorkspaceServiceError::MethodNotFound(message) => {
                Self::new(ProtocolErrorCode::MethodNotFound, message)
            }
            WorkspaceServiceError::InvalidParams(message) => Self::invalid_params(message),
            WorkspaceServiceError::NotFound(message) => {
                Self::new(ProtocolErrorCode::NotFound, message)
            }
            WorkspaceServiceError::Config(message)
            | WorkspaceServiceError::Storage(message)
            | WorkspaceServiceError::Extension(message)
            | WorkspaceServiceError::Prompt(message) => {
                Self::new(ProtocolErrorCode::Conflict, message)
            }
            WorkspaceServiceError::Json(_) => Self::internal(error.to_string()),
            WorkspaceServiceError::Rejected(issues) => {
                Self::InvalidParams(ParamsRejection::with_issues(issues))
            }
            WorkspaceServiceError::Refused(code, message) => Self::plain(code, message),
        }
    }
}

impl From<ProjectsServiceError> for ProtocolFault {
    fn from(error: ProjectsServiceError) -> Self {
        match error {
            ProjectsServiceError::MethodNotFound(message) => {
                Self::new(ProtocolErrorCode::MethodNotFound, message)
            }
            ProjectsServiceError::InvalidParams(message) => Self::invalid_params(message),
            ProjectsServiceError::NotFound(message) => {
                Self::new(ProtocolErrorCode::NotFound, message)
            }
            ProjectsServiceError::Conflict(message) => {
                Self::new(ProtocolErrorCode::Conflict, message)
            }
            ProjectsServiceError::Loop(message) => {
                Self::plain(ProtocolErrorCode::InvalidParams, message)
            }
            ProjectsServiceError::Persistence(_)
            | ProjectsServiceError::PersistenceState(_)
            | ProjectsServiceError::BackgroundTask
            | ProjectsServiceError::StatePoisoned
            | ProjectsServiceError::Json(_) => Self::internal(error.to_string()),
        }
    }
}

impl From<ServerError> for ProtocolFault {
    fn from(error: ServerError) -> Self {
        Self::internal(error.to_string())
    }
}

pub(super) fn session_missing(message: &'static str) -> ProtocolFault {
    ProtocolFault::new(ProtocolErrorCode::NotFound, message)
}

pub(super) fn rejected(issues: Vec<InvalidParamsIssue>) -> ProtocolFault {
    ProtocolFault::InvalidParams(ParamsRejection::with_issues(issues))
}

pub(super) fn answered(
    id: RequestId,
    outcome: Result<DispatchBatch, ProtocolFault>,
) -> DispatchBatch {
    outcome.unwrap_or_else(|fault| fault.into_batch(id))
}

pub(super) fn resource_error_batch(id: RequestId, error: ResourceError) -> DispatchBatch {
    ProtocolFault::from(error).into_batch(id)
}

pub(super) fn workspace_error_batch(id: RequestId, error: WorkspaceServiceError) -> DispatchBatch {
    ProtocolFault::from(error).into_batch(id)
}

pub(super) fn projects_error_batch(id: RequestId, error: ProjectsServiceError) -> DispatchBatch {
    ProtocolFault::from(error).into_batch(id)
}

pub(super) fn projects_dispatch_batch(id: RequestId, dispatch: ProjectsDispatch) -> DispatchBatch {
    let mut outbound = vec![success_bytes(id, dispatch.result)];
    for notification in dispatch.notifications {
        outbound.push(encode_notification(
            &notification.method,
            notification.params,
        ));
    }
    DispatchBatch {
        outbound,
        deferred: Vec::new(),
        close_after_flush: false,
    }
}

pub(super) fn internal_error_batch(id: RequestId, error: &ServerError) -> DispatchBatch {
    ProtocolFault::internal(error.to_string()).into_batch(id)
}

pub(super) fn encode_notification(method: &str, params: BTreeMap<String, Value>) -> Vec<u8> {
    encode_frame(&Envelope::Notification(Notification {
        jsonrpc: JsonRpcVersion::V2,
        method: notification_method(method).to_owned(),
        params,
    }))
}

pub(super) fn invalid_params_batch(id: RequestId, rejection: ParamsRejection) -> DispatchBatch {
    let detail = InvalidParamsData {
        error_count: rejection.issues.len(),
        issues: rejection.issues,
    };
    let frame = Envelope::Error(ErrorResponse {
        jsonrpc: JsonRpcVersion::V2,
        id,
        error: ProtocolError {
            code: ProtocolErrorCode::InvalidParams,
            message: rejection.message,
            data: serde_json::to_value(detail).unwrap_or(Value::Null),
        },
    });
    DispatchBatch {
        outbound: vec![encode_frame(&frame)],
        deferred: Vec::new(),
        close_after_flush: false,
    }
}
