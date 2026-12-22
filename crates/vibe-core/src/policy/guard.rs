use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;

use super::store::granted_without_asking;
use super::{ApprovalAgent, PermissionContext, PermissionStore, PolicyError};
use crate::tools::config::ToolConfigResolver;
use crate::tools::{
    ToolApproval, ToolError, ToolExecutionOutput, ToolHandler, ToolInvocation, ToolOutputSink,
    ToolSkip,
};

#[derive(Clone)]
pub struct ToolGuard {
    pub policy: PermissionStore,
    pub approval: Arc<dyn ApprovalAgent>,
    pub config: ToolConfigResolver,
    pub scratchpad: Option<PathBuf>,
}

impl ToolGuard {
    #[must_use]
    pub fn new(policy: PermissionStore, approval: Arc<dyn ApprovalAgent>) -> Self {
        let config = policy.tool_config();
        Self {
            policy,
            approval,
            config,
            scratchpad: None,
        }
    }

    #[must_use]
    pub fn with_scratchpad(mut self, scratchpad: Option<PathBuf>) -> Self {
        self.scratchpad = scratchpad;
        self
    }
}

pub type RequirementResolver =
    dyn Fn(&ToolInvocation) -> Result<PermissionContext, ToolError> + Send + Sync;

pub struct PolicyGuardedTool {
    name: String,
    store: PermissionStore,
    approval: Arc<dyn ApprovalAgent>,
    requirements: Arc<RequirementResolver>,
    inner: Arc<dyn ToolHandler>,
}

impl PolicyGuardedTool {
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        store: PermissionStore,
        approval: Arc<dyn ApprovalAgent>,
        requirements: Arc<RequirementResolver>,
        inner: Arc<dyn ToolHandler>,
    ) -> Self {
        Self {
            name: name.into(),
            store,
            approval,
            requirements,
            inner,
        }
    }

    #[must_use]
    pub fn allowed_outright(&self) -> ToolApproval {
        granted_without_asking(false, self.approval.attribution(&self.name))
    }
}

impl ToolHandler for PolicyGuardedTool {
    fn resolve_permission<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
    ) -> Option<crate::tools::PermissionFuture<'a>> {
        Some(Box::pin(async move {
            let context = (self.requirements)(invocation)
                .map_err(|error| PolicyError::Approval(error.to_string()))?;
            self.store.outcome(&self.name, &context).await
        }))
    }

    fn invoke<'a>(
        &'a self,
        invocation: &'a ToolInvocation,
        output: ToolOutputSink,
    ) -> crate::tools::ToolHandlerFuture<'a> {
        let invocation = invocation.clone();
        let name = self.name.clone();
        let store = self.store.clone();
        let approval = self.approval.clone();
        let requirements = self.requirements.clone();
        let inner = self.inner.clone();
        Box::pin(async move {
            if let Some(approval) = crate::tools::gated_approval() {
                crate::tools::mark_call_started(approval);
                return inner.invoke(&invocation, output).await.map(|mut result| {
                    result.approval.get_or_insert(approval);
                    result
                });
            }
            let mut context = requirements(&invocation)?;
            context.call_id = Some(invocation.call_id.clone()).filter(|id| !id.is_empty());
            let lease = match store
                .authorize(
                    &name,
                    invocation.arguments.clone(),
                    context,
                    approval.as_ref(),
                )
                .await
            {
                Ok(lease) => lease,
                Err(PolicyError::Skipped { reason, cancelled }) => {
                    let mut output = ToolExecutionOutput::text(reason);
                    output.typed_result = Value::Null;
                    output.skip = Some(ToolSkip { cancelled });
                    output.approval = Some(ToolApproval::declined());
                    return Ok(output);
                }
                Err(PolicyError::TurnFailed(message)) => {
                    return Err(ToolError::TurnFailed(message));
                }
                Err(error) => return Err(ToolError::Execution(error.to_string())),
            };
            let _frozen = lease
                .revalidated()
                .await
                .map_err(|error| ToolError::Execution(error.to_string()))?;
            let approval = lease.approval();
            crate::tools::mark_call_started(approval);
            match inner.invoke(&invocation, output).await {
                Ok(mut result) => {
                    result.approval.get_or_insert(approval);
                    Ok(result)
                }
                Err(source) => Err(ToolError::Approved {
                    approval,
                    source: Box::new(source),
                }),
            }
        })
    }
}
