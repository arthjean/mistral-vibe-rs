use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::json;

use serde_json::Value;

use super::agents::{AgentKind, AgentProfile};
use super::{ExtensionError, MAX_DELEGATION_DEPTH};
use crate::engine::CancellationToken;
use crate::storage::{CHILD_SESSIONS_DIRECTORY, SessionStore, StorageError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentRun {
    pub response: String,
    pub turns_used: u32,
    pub completed: bool,
}

impl SubagentRun {
    #[must_use]
    pub fn unfinished(response: String) -> Self {
        Self {
            response,
            turns_used: 0,
            completed: false,
        }
    }
}

pub type SubagentFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SubagentRun, String>> + Send + 'a>>;

pub trait SubagentRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        context: ChildContext,
        cancellation: CancellationToken,
    ) -> SubagentFuture<'a>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildLoggingPolicy {
    Full,
    SummaryOnly,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DelegationUpdate {
    Linked(String),
    Progress(String),
}

pub type DelegationSignal = Arc<dyn Fn(DelegationUpdate) + Send + Sync>;

#[derive(Clone)]
pub struct DelegationRequest {
    pub parent_session_id: String,
    pub tool_call_id: String,
    pub agent: AgentProfile,
    pub prompt: String,
    pub logging: ChildLoggingPolicy,
    pub signal: Option<DelegationSignal>,
}

impl std::fmt::Debug for DelegationRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DelegationRequest")
            .field("parent_session_id", &self.parent_session_id)
            .field("tool_call_id", &self.tool_call_id)
            .field("agent", &self.agent.name)
            .field("prompt", &self.prompt)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
pub struct ChildContext {
    pub parent_session_id: String,
    pub child_session_id: String,
    pub store: SessionStore,
    pub depth: u8,
    pub agent: AgentProfile,
    pub prompt: String,
    pub config: BTreeMap<String, Value>,
    pub logging: ChildLoggingPolicy,
    pub working_directory: String,
    pub signal: Option<DelegationSignal>,
}

impl ChildContext {
    pub fn report(&self, update: DelegationUpdate) {
        if let Some(signal) = &self.signal {
            signal(update);
        }
    }
}

impl ChildContext {
    #[must_use]
    pub fn delegation_refusal(&self) -> Option<String> {
        (self.depth >= MAX_DELEGATION_DEPTH).then(|| {
            ExtensionError::DelegationDepth {
                maximum: MAX_DELEGATION_DEPTH,
            }
            .to_string()
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DelegationStatus {
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationEffect {
    pub parent_session_id: String,
    pub child_session_id: String,
    pub public_session_id: String,
    pub status: DelegationStatus,
    pub result: String,
    pub turns_used: u32,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildActivity {
    pub root_session_id: String,
    pub child_session_id: String,
    pub public_session_id: String,
    pub kind: String,
}

#[derive(Clone)]
pub struct SubagentManager {
    store: SessionStore,
    runner: Arc<dyn SubagentRunner>,
    pub(super) active: Arc<tokio::sync::Mutex<BTreeMap<String, (String, CancellationToken)>>>,
}

impl SubagentManager {
    #[must_use]
    pub fn new(store: SessionStore, runner: Arc<dyn SubagentRunner>) -> Self {
        Self {
            store,
            runner,
            active: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        }
    }

    pub async fn delegate(
        &self,
        request: DelegationRequest,
        now_ms: u64,
    ) -> Result<DelegationEffect, ExtensionError> {
        if request.agent.kind != AgentKind::Subagent {
            return Err(ExtensionError::AgentNotSubagent(request.agent.name));
        }
        let parent = self.store.open(&request.parent_session_id)?;
        let parent_depth = parent
            .metadata
            .agent_profile
            .as_ref()
            .and_then(|profile| profile.get("depth"))
            .and_then(Value::as_u64)
            .and_then(|depth| u8::try_from(depth).ok())
            .unwrap_or(0);
        let depth = parent_depth.saturating_add(1);
        if depth > MAX_DELEGATION_DEPTH {
            return Err(ExtensionError::DelegationDepth {
                maximum: MAX_DELEGATION_DEPTH,
            });
        }
        let child_store = self
            .store
            .child_store(&parent.metadata, &request.agent.name);
        let child_session_id = crate::session_id::uuid_v4();
        let mut metadata = child_store.create(
            &child_session_id,
            &parent.metadata.working_directory,
            Some(request.parent_session_id.clone()),
            now_ms,
        )?;
        metadata.config = parent.metadata.config.clone();
        metadata.agent_profile = Some(json!({
            "name": request.agent.name,
            "kind": "subagent",
            "depth": depth,
            "logging": request.logging,
        }));
        child_store.persist_empty(&mut metadata, now_ms)?;
        if let Err(error) = self.store.record_child_session(
            &request.parent_session_id,
            json!({
                "session_id": child_session_id,
                "tool_call_id": request.tool_call_id,
                "agent": request.agent.name,
                "relative_path": format!("{CHILD_SESSIONS_DIRECTORY}/{}", metadata.directory),
            }),
        ) {
            let _ = child_store.delete(&child_session_id);
            return Err(error.into());
        }
        let cancellation = CancellationToken::default();
        self.active.lock().await.insert(
            child_session_id.clone(),
            (request.parent_session_id.clone(), cancellation.clone()),
        );
        let finalizer = DelegationFinalizer::new(
            child_store.clone(),
            self.active.clone(),
            request.parent_session_id.clone(),
            child_session_id.clone(),
            cancellation.clone(),
            now_ms.saturating_add(1),
        );
        let context = ChildContext {
            parent_session_id: request.parent_session_id.clone(),
            child_session_id: child_session_id.clone(),
            store: child_store,
            depth,
            agent: request.agent,
            prompt: request.prompt,
            config: parent.metadata.config,
            logging: request.logging,
            working_directory: parent.metadata.working_directory,
            signal: request.signal,
        };
        context.report(DelegationUpdate::Linked(child_session_id.clone()));
        let (status, run) = tokio::select! {
            biased;
            () = cancellation.cancelled() => {
                (
                    DelegationStatus::Cancelled,
                    SubagentRun::unfinished("Subagent cancelled".to_owned()),
                )
            }
            outcome = self.runner.run(context, cancellation.clone()) => {
                match outcome {
                    Ok(run) => (DelegationStatus::Completed, run),
                    Err(error) => (DelegationStatus::Failed, SubagentRun::unfinished(error)),
                }
            }
        };
        let result = match finalizer.finish().await {
            Ok(()) => run.response,
            Err(error) => format!(
                "{}\n\n[child session cleanup failed: {error}]",
                run.response
            ),
        };
        Ok(DelegationEffect {
            parent_session_id: request.parent_session_id,
            child_session_id: child_session_id.clone(),
            public_session_id: child_session_id,
            status,
            result,
            turns_used: run.turns_used,
            completed: run.completed,
        })
    }

    pub async fn cancel_parent(&self, parent_session_id: &str) {
        for (parent, cancellation) in self.active.lock().await.values() {
            if parent == parent_session_id {
                cancellation.cancel();
            }
        }
    }

    #[must_use]
    pub fn activity(effect: &DelegationEffect, kind: &str) -> ChildActivity {
        ChildActivity {
            root_session_id: effect.parent_session_id.clone(),
            child_session_id: effect.child_session_id.clone(),
            public_session_id: effect.public_session_id.clone(),
            kind: kind.to_owned(),
        }
    }
}

struct DelegationFinalizer {
    store: SessionStore,
    active: Arc<tokio::sync::Mutex<BTreeMap<String, (String, CancellationToken)>>>,
    parent_session_id: String,
    child_session_id: String,
    cancellation: CancellationToken,
    close_at_ms: u64,
    finished: bool,
}

impl DelegationFinalizer {
    fn new(
        store: SessionStore,
        active: Arc<tokio::sync::Mutex<BTreeMap<String, (String, CancellationToken)>>>,
        parent_session_id: String,
        child_session_id: String,
        cancellation: CancellationToken,
        close_at_ms: u64,
    ) -> Self {
        Self {
            store,
            active,
            parent_session_id,
            child_session_id,
            cancellation,
            close_at_ms,
            finished: false,
        }
    }

    async fn finish(mut self) -> Result<(), StorageError> {
        self.active.lock().await.remove(&self.child_session_id);
        self.store.close(&self.child_session_id, self.close_at_ms)?;
        self.finished = true;
        Ok(())
    }
}

impl Drop for DelegationFinalizer {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        self.cancellation.cancel();
        let _ = self.store.close(&self.child_session_id, self.close_at_ms);
        if let Ok(mut active) = self.active.try_lock() {
            active.remove(&self.child_session_id);
            return;
        }
        let active = self.active.clone();
        let child_session_id = self.child_session_id.clone();
        let parent_session_id = self.parent_session_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut active = active.lock().await;
                if active
                    .get(&child_session_id)
                    .is_some_and(|(parent, _)| parent == &parent_session_id)
                {
                    active.remove(&child_session_id);
                }
            });
        }
    }
}
