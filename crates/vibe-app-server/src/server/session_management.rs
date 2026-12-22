use super::*;
use crate::session_lifecycle::{DeleteSessionError, delete_session_transactionally};
use crate::workspace::WorkspaceDispatch;
use std::path::PathBuf;

#[derive(Clone, Copy)]
struct MethodPlan {
    dispatch: Dispatch,
    after: &'static [After],
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dispatch {
    Plain,
    SessionScoped,
    AgentScoped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    PersistAgent,
    ClearCheckpointLog,
    ConfigContext,
    ActiveAgent,
}

fn plan(method: &str) -> MethodPlan {
    match method {
        "session/agent/update" => MethodPlan {
            dispatch: Dispatch::AgentScoped,
            after: &[After::PersistAgent],
        },
        "session/history/clear" => MethodPlan {
            dispatch: Dispatch::Plain,
            after: &[After::ClearCheckpointLog],
        },
        "agents/list" | "agents/install" | "agents/uninstall" => MethodPlan {
            dispatch: Dispatch::AgentScoped,
            after: &[After::ActiveAgent],
        },
        "config/read"
        | "config/patch"
        | "config/reload"
        | "config/thinking/write"
        | "config/write"
        | "config/model/write" => MethodPlan {
            dispatch: Dispatch::SessionScoped,
            after: &[After::ConfigContext],
        },
        method if method.starts_with("config/") => MethodPlan {
            dispatch: Dispatch::SessionScoped,
            after: &[],
        },
        _ => MethodPlan {
            dispatch: Dispatch::Plain,
            after: &[],
        },
    }
}

pub(super) struct Answered {
    pub(super) result: BTreeMap<String, Value>,
    pub(super) then: Vec<Vec<u8>>,
}

pub(super) fn dispatch(connection: &mut ServerConnection, request: ServerRequest) -> DispatchBatch {
    if request.method == "session/delete" {
        let target_session_id = target_session_id(&request);
        return delete_session(connection, request, target_session_id.as_deref());
    }
    let id = request.id.clone();
    match answer(connection, request) {
        Ok(answered) => {
            let mut batch = success_batch(id, answered.result);
            batch.outbound.extend(answered.then);
            batch
        }
        Err(refused) => refused,
    }
}

pub(super) fn answer(
    connection: &mut ServerConnection,
    request: ServerRequest,
) -> Result<Answered, DispatchBatch> {
    let target_session_id = target_session_id(&request);
    if let Some(conflict) = mutation_conflict(connection, &request, target_session_id.as_deref()) {
        return Err(conflict);
    }
    if request.method == "session/agent/update"
        && let Some(session_id) = target_session_id.as_deref()
        && connection.server.unified_session(session_id).is_some()
    {
        return switch_unified_agent(connection, request, session_id);
    }
    let plan = plan(&request.method);
    let dispatched = dispatch_workspace(connection, &request, plan, target_session_id.as_deref());
    let mut dispatch =
        dispatched.map_err(|error| workspace_error_batch(request.id.clone(), error))?;
    let result_session_id = dispatch
        .attachment
        .as_ref()
        .map(|attachment| attachment.id.clone());
    let newly_attached = attach_runtime(connection, &dispatch, None)
        .map_err(|error| internal_error_batch(request.id.clone(), &error))?;
    for step in plan.after {
        let session_id = match step {
            After::ClearCheckpointLog => result_session_id.as_deref(),
            _ => target_session_id.as_deref(),
        };
        let Some(session_id) = session_id else {
            continue;
        };
        apply_after(connection, *step, session_id, &request, &mut dispatch)
            .map_err(|error| internal_error_batch(request.id.clone(), &error))?;
    }
    if request.method == "config/read" && target_session_id.is_none() {
        for (field, value) in connection.server.harness_selection().config_read_fields() {
            dispatch.result.insert(field.to_owned(), value);
        }
        let cwd = request
            .params
            .get("cwd")
            .and_then(Value::as_str)
            .map_or_else(|| PathBuf::from("."), PathBuf::from);
        let cwd = vibe_core::trust::resolve(&cwd);
        let workspace = &connection.server.workspace;
        let trusted = vibe_core::trust::TrustStore::for_vibe_home(workspace.vibe_home())
            .is_trusted(&cwd)
            == Some(true);
        dispatch.result.insert(
            "hooksCount".to_owned(),
            json!(workspace.session_hooks(&cwd, trusted, &[]).count()),
        );
    }
    if request.method == "config/read"
        && let Some(session_id) = target_session_id.as_deref()
        && let Some(session) = connection.server.lock_sessions().get(session_id)
    {
        dispatch
            .result
            .insert("hooksCount".to_owned(), json!(session.hooks.count()));
    }
    let runtime_updated = match request.method.as_str() {
        "config/reload" => true,
        "config/write" | "config/model/write" => {
            dispatch.result.get("rejected") == Some(&Value::Bool(false))
                && dispatch
                    .result
                    .get("failures")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
        }
        _ => false,
    };
    let reload_runtime = request.params.get("reloadRuntime").and_then(Value::as_bool);
    let reload_hooks = match request.method.as_str() {
        "config/reload" => reload_runtime != Some(false),
        "config/write" => runtime_updated && reload_runtime == Some(true),
        "config/model/write" => runtime_updated,
        _ => false,
    };
    if reload_hooks && let Some(session_id) = target_session_id.as_deref() {
        connection
            .server
            .reload_session_hooks(session_id)
            .map_err(|error| internal_error_batch(request.id.clone(), &error))?;
        if dispatch.result.contains_key("runtime")
            && let Some(snapshot) = connection.server.runtime_snapshot(session_id)
        {
            dispatch.result.insert("runtime".to_owned(), snapshot);
        }
    }
    let mut then = Vec::new();
    if runtime_updated && let Some(session_id) = target_session_id.as_deref() {
        then.extend(connection.runtime_updated_frame(session_id));
    }
    if let Some(session_id) = newly_attached {
        then.extend(connection.attachment_frames(&session_id));
    }
    Ok(Answered {
        result: dispatch.result,
        then,
    })
}

fn dispatch_workspace(
    connection: &ServerConnection,
    request: &ServerRequest,
    plan: MethodPlan,
    target_session_id: Option<&str>,
) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
    let workspace = &connection.server.workspace;
    match plan.dispatch {
        Dispatch::Plain => workspace.dispatch(&request.method, &request.params),
        Dispatch::SessionScoped => match session_scope(connection, target_session_id) {
            Some((working_directory, project_trusted, project_file_trust)) => workspace
                .dispatch_scoped(
                    &request.method,
                    &request.params,
                    working_directory,
                    project_trusted,
                    project_file_trust,
                ),
            None => workspace.dispatch(&request.method, &request.params),
        },
        Dispatch::AgentScoped => {
            let scoped = match target_session_id {
                Some(session_id) => connection
                    .server
                    .lock_sessions()
                    .get(session_id)
                    .map(|session| connection.server.agent_workspace(session)),
                None => {
                    let cwd = vibe_core::trust::resolve(workspace.working_directory());
                    let trusted =
                        vibe_core::trust::TrustStore::for_vibe_home(workspace.vibe_home())
                            .is_trusted(&cwd)
                            == Some(true);
                    Some(workspace.scoped_to_agents(cwd, trusted, &[], None, &[]))
                }
            };
            scoped
                .as_ref()
                .unwrap_or(workspace)
                .dispatch(&request.method, &request.params)
        }
    }
}

fn session_scope(
    connection: &ServerConnection,
    target_session_id: Option<&str>,
) -> Option<(PathBuf, bool, Option<bool>)> {
    let sessions = connection.server.lock_sessions();
    sessions.get(target_session_id?).map(|session| {
        (
            PathBuf::from(&session.working_directory),
            session.intent.trusted,
            session.intent.project_file_trust,
        )
    })
}

fn attach_runtime(
    connection: &mut ServerConnection,
    dispatch: &WorkspaceDispatch,
    review: Option<Arc<ReviewManager>>,
) -> Result<Option<String>, ServerError> {
    let Some(attachment) = &dispatch.attachment else {
        return Ok(None);
    };
    if connection.attached_sessions.contains(&attachment.id) {
        connection
            .server
            .refresh_workspace_runtime(attachment, review)?;
        return Ok(None);
    }
    connection
        .server
        .attach_workspace_runtime(attachment, review)?;
    connection.attached_sessions.insert(attachment.id.clone());
    Ok(Some(attachment.id.clone()))
}

fn apply_after(
    connection: &ServerConnection,
    step: After,
    session_id: &str,
    request: &ServerRequest,
    dispatch: &mut WorkspaceDispatch,
) -> Result<(), ServerError> {
    match step {
        After::PersistAgent => {
            update_runtime_agent(connection, request);
            Ok(())
        }
        After::ClearCheckpointLog => reset_checkpoint_log(connection, session_id, 1),
        After::ConfigContext => {
            enrich_config_response(connection, session_id, &request.method, dispatch);
            Ok(())
        }
        After::ActiveAgent => {
            enrich_active_agent(connection, session_id, dispatch);
            Ok(())
        }
    }
}

fn target_session_id(request: &ServerRequest) -> Option<String> {
    request
        .params
        .get("sessionId")
        .and_then(Value::as_str)
        .or_else(|| {
            request
                .params
                .get("sourceSessionId")
                .and_then(Value::as_str)
        })
        .map(ToOwned::to_owned)
}

fn mutation_conflict(
    connection: &ServerConnection,
    request: &ServerRequest,
    session_id: Option<&str>,
) -> Option<DispatchBatch> {
    if !matches!(
        request.method.as_str(),
        "session/agent/update" | "session/fork" | "session/history/clear"
    ) {
        return None;
    }
    let session_id = session_id?;
    connection
        .server
        .lock_sessions()
        .get(session_id)
        .is_some_and(|session| session.active_turn.is_some())
        .then(|| {
            error_batch(
                request.id.clone(),
                ProtocolErrorCode::Conflict,
                "Session agent and history can only change while the session is idle",
            )
        })
}

fn delete_session(
    connection: &mut ServerConnection,
    request: ServerRequest,
    session_id: Option<&str>,
) -> DispatchBatch {
    let Some(session_id) = session_id else {
        return error_batch(
            request.id,
            ProtocolErrorCode::InvalidParams,
            "session/delete requires sessionId",
        );
    };
    let attached = connection
        .server
        .lock_sessions()
        .get(session_id)
        .is_some_and(|session| session.attachments > 0);
    if attached {
        return error_batch(
            request.id,
            ProtocolErrorCode::Conflict,
            "An attached session cannot be deleted",
        );
    }
    match delete_session_transactionally(&connection.server.projects, session_id, || {
        connection
            .server
            .workspace
            .dispatch(&request.method, &request.params)
    }) {
        Ok(dispatch) => success_batch(request.id, dispatch.result),
        Err(DeleteSessionError::Prepare(error)) => projects_error_batch(request.id, error),
        Err(DeleteSessionError::Delete(error)) => workspace_error_batch(request.id, error),
        Err(DeleteSessionError::Rollback { delete, rollback }) => internal_error_batch(
            request.id,
            &ServerError::Projects(format!(
                "session delete failed ({delete}); rollback failed ({rollback})"
            )),
        ),
    }
}

fn enrich_active_agent(
    connection: &ServerConnection,
    session_id: &str,
    dispatch: &mut WorkspaceDispatch,
) {
    let summary = connection
        .server
        .lock_sessions()
        .get(session_id)
        .and_then(|session| session.agent_summary.clone());
    if let Some(summary) = summary {
        dispatch.result.insert("active".to_owned(), summary);
    }
    if connection.server.unified_session(session_id).is_some()
        && let Some(Value::Array(agents)) = dispatch.result.get_mut("agents")
    {
        agents.retain(|agent| agent["name"] != "plan");
    }
}

fn enrich_config_response(
    connection: &ServerConnection,
    session_id: &str,
    method: &str,
    dispatch: &mut WorkspaceDispatch,
) {
    let runtime = method != "config/read";
    if runtime && let Some(snapshot) = connection.server.runtime_snapshot(session_id) {
        dispatch.result.insert("runtime".to_owned(), snapshot);
        dispatch
            .result
            .insert("status".to_owned(), json!("applied"));
    }
    dispatch.result.insert(
        "strippedHistoryImages".to_owned(),
        json!(connection.server.stripped_history_images(session_id)),
    );
}

pub(super) fn reset_checkpoint_log(
    connection: &ServerConnection,
    session_id: &str,
    message_count: usize,
) -> Result<(), ServerError> {
    let review = {
        let sessions = connection.server.lock_sessions();
        sessions
            .get(session_id)
            .and_then(|session| session.review.clone())
    };
    let Some(review) = review else {
        return Ok(());
    };
    review
        .reset_messages(message_count)
        .map_err(|error| ServerError::Resource(error.to_string()))
}

fn switch_unified_agent(
    connection: &ServerConnection,
    request: ServerRequest,
    session_id: &str,
) -> Result<Answered, DispatchBatch> {
    let Some(name) = agent_name(&request) else {
        return Err(ProtocolFault::invalid_params("agentName is required").into_batch(request.id));
    };
    let switched = {
        let mut sessions = connection.server.lock_sessions();
        sessions
            .get_mut(session_id)
            .ok_or_else(|| {
                ProtocolFault::plain(
                    ProtocolErrorCode::NotFound,
                    format!("Session not found: {session_id}"),
                )
            })
            .and_then(|session| {
                if session.intent.agent.as_deref() == Some(name) {
                    return Ok(session.agent_summary.clone());
                }
                let profile = connection
                    .server
                    .agent_workspace(session)
                    .agent_profile(name)
                    .map_err(ProtocolFault::from)?;
                super::attachment::apply_agent_profile_settings(&mut session.intent, &profile);
                session.intent.agent = Some(name.to_owned());
                session.agent_summary = Some(crate::workspace::agent_summary(&profile));
                session.updated_at = now_millis();
                Ok(session.agent_summary.clone())
            })
    };
    match switched {
        Ok(agent) => Ok(Answered {
            result: result_map([("agent", agent.unwrap_or(Value::Null))]),
            then: Vec::new(),
        }),
        Err(fault) => Err(fault.into_batch(request.id)),
    }
}

fn agent_name(request: &ServerRequest) -> Option<&str> {
    request
        .params
        .get("agentName")
        .or_else(|| request.params.get("name"))
        .and_then(Value::as_str)
}

fn update_runtime_agent(connection: &ServerConnection, request: &ServerRequest) {
    let (Some(session_id), Some(agent)) = (
        request.params.get("sessionId").and_then(Value::as_str),
        agent_name(request),
    ) else {
        return;
    };
    if let Some(session) = connection.server.lock_sessions().get_mut(session_id)
        && session.intent.agent.as_deref() != Some(agent)
    {
        let summary = connection
            .server
            .agent_workspace(session)
            .agent_profile(agent)
            .ok()
            .as_ref()
            .map(crate::workspace::agent_summary);
        session.intent.agent = Some(agent.to_owned());
        session.agent_summary = summary;
        session.updated_at = now_millis();
    }
}
