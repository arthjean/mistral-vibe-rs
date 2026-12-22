use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};

use vibe_core::policy::{
    ApprovalAgent, ApprovalDecision, ApprovalFuture, ApprovalRequest, PathGrantScope, PolicyError,
    available_path_scopes,
};
use vibe_core::tools::{
    OwnedToolHandlerFuture, ToolError, ToolHandler, ToolInvocation, ToolOutputSink, ToolRegistry,
};

use super::ClientError;
use crate::server::{ApprovalAgentFactory, SessionToolFactory};
use plan_review::{interactive_plan_review_spec, plan_file_path, run_interactive_plan_review};
use questions::{interactive_question_spec, run_interactive_questions};
use vibe_core::events::EffectDetail;

pub(crate) mod plan_review;
pub(crate) mod questions;
pub(crate) mod queue;

pub(crate) enum InteractiveCallbackRequest {
    Approval {
        session_id: String,
        request: ApprovalRequest,
        response: tokio::sync::oneshot::Sender<ApprovalDecision>,
    },
    Tool {
        session_id: String,
        detail: Value,
        response: tokio::sync::oneshot::Sender<Result<Value, String>>,
    },
    ClearContext {
        session_id: String,
        continuation: String,
        plan_file_path: Option<String>,
        response: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    ActiveAgent {
        session_id: String,
        response: tokio::sync::oneshot::Sender<Option<String>>,
    },
    SwitchAgent {
        session_id: String,
        agent_name: String,
        response: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
}

impl InteractiveCallbackRequest {
    pub(crate) fn session_id(&self) -> &str {
        match self {
            Self::Approval { session_id, .. }
            | Self::Tool { session_id, .. }
            | Self::ClearContext { session_id, .. }
            | Self::ActiveAgent { session_id, .. }
            | Self::SwitchAgent { session_id, .. } => session_id,
        }
    }

    pub(crate) fn is_turn_control(&self) -> bool {
        matches!(
            self,
            Self::ClearContext { .. } | Self::ActiveAgent { .. } | Self::SwitchAgent { .. }
        )
    }
}

pub(crate) type TurnRoutes = Arc<
    std::sync::Mutex<
        std::collections::HashMap<
            String,
            tokio::sync::mpsc::UnboundedSender<InteractiveCallbackRequest>,
        >,
    >,
>;

#[derive(Clone)]
pub(crate) enum CallbackChannel {
    Shared(tokio::sync::mpsc::Sender<InteractiveCallbackRequest>),
    Routed(TurnRoutes),
}

impl CallbackChannel {
    pub(crate) async fn send(&self, request: InteractiveCallbackRequest) -> Result<(), ()> {
        match self {
            Self::Shared(sender) => sender.send(request).await.map_err(drop),
            Self::Routed(routes) => {
                let route = vibe_core::sync::lock(routes)
                    .get(request.session_id())
                    .cloned()
                    .ok_or(())?;
                route.send(request).map_err(drop)
            }
        }
    }
}

pub(crate) enum InteractiveCallbackResponse {
    Approval(tokio::sync::oneshot::Sender<ApprovalDecision>),
    Tool(tokio::sync::oneshot::Sender<Result<Value, String>>),
}

pub(crate) struct InteractiveApprovalFactory {
    pub(crate) channel: CallbackChannel,
}

impl ApprovalAgentFactory for InteractiveApprovalFactory {
    fn for_session(&self, session_id: &str, auto_approve: bool) -> Arc<dyn ApprovalAgent> {
        if auto_approve {
            Arc::new(ApproveInteractiveRequest)
        } else {
            Arc::new(InteractiveApprovalAgent {
                session_id: session_id.to_owned(),
                channel: self.channel.clone(),
            })
        }
    }
}

pub(crate) struct ApproveInteractiveRequest;

impl ApprovalAgent for ApproveInteractiveRequest {
    fn request<'a>(&'a self, _request: ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async { Ok(ApprovalDecision::ApproveOnce) })
    }

    fn attribution(&self, _tool: &str) -> vibe_core::tools::ToolApprovalSource {
        vibe_core::tools::ToolApprovalSource::Bypass
    }
}

pub(crate) struct InteractiveApprovalAgent {
    pub(crate) session_id: String,
    pub(crate) channel: CallbackChannel,
}

impl ApprovalAgent for InteractiveApprovalAgent {
    fn request<'a>(&'a self, request: ApprovalRequest) -> ApprovalFuture<'a> {
        Box::pin(async move {
            let (response, receiver) = tokio::sync::oneshot::channel();
            self.channel
                .send(InteractiveCallbackRequest::Approval {
                    session_id: self.session_id.clone(),
                    request,
                    response,
                })
                .await
                .map_err(|()| PolicyError::TurnCancelled)?;
            receiver.await.map_err(|_| PolicyError::TurnCancelled)
        })
    }
}

pub(crate) struct InteractiveSessionToolFactory {
    pub(crate) sender: CallbackChannel,
    pub(crate) plan_directory: Option<PathBuf>,
}

impl SessionToolFactory for InteractiveSessionToolFactory {
    fn register(&self, session_id: &str, tools: &ToolRegistry) -> Result<(), String> {
        let question_sender = self.sender.clone();
        let question_session_id = session_id.to_owned();
        let question_handler: Arc<dyn ToolHandler> = Arc::new(
            move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
                let sender = question_sender.clone();
                let session_id = question_session_id.clone();
                let arguments = invocation.arguments.clone();
                let call_id = invocation.call_id.clone();
                Box::pin(async move {
                    run_interactive_questions(sender, session_id, call_id, arguments).await
                })
            },
        );
        tools
            .register(interactive_question_spec(), question_handler)
            .map_err(|error| error.to_string())?;

        let Some(plan_directory) = self.plan_directory.as_deref() else {
            return Ok(());
        };
        let plan_sender = self.sender.clone();
        let plan_session_id = session_id.to_owned();
        let plan_path = plan_file_path(plan_directory, session_id);
        let plan_handler: Arc<dyn ToolHandler> = Arc::new(
            move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
                let sender = plan_sender.clone();
                let session_id = plan_session_id.clone();
                let plan_path = plan_path.clone();
                let call_id = invocation.call_id.clone();
                Box::pin(async move {
                    run_interactive_plan_review(sender, session_id, call_id, plan_path).await
                })
            },
        );
        tools
            .register(interactive_plan_review_spec(), plan_handler)
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

pub(crate) fn approval_callback_detail(
    request: &ApprovalRequest,
    working_directory: Option<&std::path::Path>,
    remote: Option<&vibe_core::events::RemoteToolOrigin>,
) -> Value {
    let effect =
        EffectDetail::for_gated_call(&request.tool, &request.input, remote, working_directory);
    json!({
        "kind": "approval",
        "effect": effect,
        "requiredPermissions": request.requirements,
        "choices": [
            "approve",
            "approve_for_session",
            "approve_permanently",
            "deny",
            "cancel_turn",
        ],
        "pathScopeChoices": available_path_scopes(&request.requirements),
        "relatedEntryId": request.call_id,
        "reason": null,
    })
}

const OPERATION_CANCELLED: &str =
    "<user_cancellation>The user declined this call.</user_cancellation>";

pub(crate) fn approval_decision_from_output(
    output: &Value,
) -> Result<ApprovalDecision, ClientError> {
    if output.get("type").and_then(Value::as_str) != Some("approval") {
        return Err(ClientError::InvalidResponse(
            "approval callback returned a non-approval output".to_owned(),
        ));
    }
    let path_scope = match output.pointer("/decision/pathScope") {
        None | Some(Value::Null) => None,
        Some(scope) => Some(
            serde_json::from_value::<PathGrantScope>(scope.clone()).map_err(|_| {
                ClientError::InvalidResponse(format!("unknown approval path scope `{scope}`"))
            })?,
        ),
    };
    match output.pointer("/decision/type").and_then(Value::as_str) {
        Some("approve") => Ok(ApprovalDecision::ApproveOnce),
        Some("approve_for_session") => Ok(ApprovalDecision::ApproveForSession(path_scope)),
        Some("approve_permanently") => Ok(ApprovalDecision::ApprovePermanently(path_scope)),
        Some("deny") => Ok(ApprovalDecision::Reject(
            output
                .get("feedback")
                .and_then(Value::as_str)
                .map_or_else(|| OPERATION_CANCELLED.to_owned(), str::to_owned),
        )),
        Some("cancel_turn") => Ok(ApprovalDecision::CancelTurn),
        Some(decision) => Err(ClientError::InvalidResponse(format!(
            "unknown approval decision `{decision}`"
        ))),
        None => Err(ClientError::InvalidResponse(
            "approval callback omitted its decision".to_owned(),
        )),
    }
}

pub(crate) fn settle_turn_control<D: super::TurnDriver + ?Sized>(
    server: &crate::server::AppServer,
    driver: &D,
    request: InteractiveCallbackRequest,
) {
    let session_id = request.session_id().to_owned();
    let active_turn = || {
        server
            .session(&session_id)
            .map_err(|error| error.to_string())?
            .active_turn
            .ok_or_else(|| "turn is no longer active".to_owned())
    };
    match request {
        InteractiveCallbackRequest::ActiveAgent { response, .. } => {
            let agent = server
                .session(&session_id)
                .ok()
                .and_then(|session| session.intent.agent);
            let _ = response.send(agent);
        }
        InteractiveCallbackRequest::ClearContext {
            continuation,
            plan_file_path,
            response,
            ..
        } => {
            let outcome = active_turn().and_then(|turn_id| {
                driver
                    .clear_context(
                        &session_id,
                        &turn_id,
                        &continuation,
                        plan_file_path.as_deref(),
                    )
                    .map_err(|error| error.to_string())
            });
            let _ = response.send(outcome);
        }
        InteractiveCallbackRequest::SwitchAgent {
            agent_name,
            response,
            ..
        } => {
            let outcome = active_turn().and_then(|turn_id| {
                let (profile, intent, tools) = server
                    .switch_agent_in_turn(&session_id, &agent_name)
                    .map_err(|error| error.to_string())?;
                driver
                    .switch_agent(&session_id, &turn_id, &profile, &intent, &tools)
                    .map_err(|error| error.to_string())
            });
            let _ = response.send(outcome);
        }
        request => reject_interactive_request(request, "not a turn control"),
    }
}

pub(crate) fn reject_interactive_request(request: InteractiveCallbackRequest, message: &str) {
    match request {
        InteractiveCallbackRequest::Approval { response, .. } => {
            let _ = response.send(ApprovalDecision::CancelTurn);
        }
        InteractiveCallbackRequest::Tool { response, .. } => {
            let _ = response.send(Err(message.to_owned()));
        }
        InteractiveCallbackRequest::ClearContext { response, .. }
        | InteractiveCallbackRequest::SwitchAgent { response, .. } => {
            let _ = response.send(Err(message.to_owned()));
        }
        InteractiveCallbackRequest::ActiveAgent { response, .. } => {
            let _ = response.send(None);
        }
    }
}

pub(crate) fn fail_interactive_response(response: InteractiveCallbackResponse, message: &str) {
    match response {
        InteractiveCallbackResponse::Approval(response) => {
            let _ = response.send(ApprovalDecision::CancelTurn);
        }
        InteractiveCallbackResponse::Tool(response) => {
            let _ = response.send(Err(message.to_owned()));
        }
    }
}

fn related_entry_id(call_id: String) -> Value {
    if call_id.is_empty() {
        Value::Null
    } else {
        Value::String(call_id)
    }
}

async fn request_interactive_tool_callback(
    sender: CallbackChannel,
    session_id: String,
    detail: Value,
) -> Result<Value, ToolError> {
    let (response, receiver) = tokio::sync::oneshot::channel();
    sender
        .send(InteractiveCallbackRequest::Tool {
            session_id,
            detail,
            response,
        })
        .await
        .map_err(|_| ToolError::Execution("interactive callback queue closed".to_owned()))?;
    receiver
        .await
        .map_err(|_| ToolError::Execution("interactive callback was abandoned".to_owned()))?
        .map_err(ToolError::TurnFailed)
}
