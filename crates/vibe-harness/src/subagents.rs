use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::watch;
use vibe_core::sync::lock;

use crate::engine::{
    ConversationMessage, Publication, SessionCore, TurnEnd, TurnEnvironment, TurnRequest, run_turn,
};
use crate::state::{HarnessState, ToolResult};

mod directory;

pub use directory::ChildDirectory;

const MAX_CHILDREN: usize = 8;
const MAX_CONCURRENT_TURNS: usize = 4;
const MAX_LIFETIME_NAMES: usize = 128;

const INTERRUPT_REASON: &str = "interrupted by parent";

const WATCH_FAILURE: (&str, &str) = ("subagent_child_watch_failed", "child Turn is still running");

pub const LINK_META: &str = "mistral.vibe.subagent";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentType {
    pub name: String,
    pub instructions: Option<String>,
    pub ceiling: BTreeMap<String, String>,
}

const DECLARED_TOOLS: [&str; 6] = [
    "search_tool_functions",
    "run_typescript",
    "read_file",
    "write_file",
    "edit",
    "bash",
];

#[derive(Debug, Clone, Default)]
pub struct SubagentSetup {
    pub prompt: crate::prompt::PromptContext,
    pub agent_types: Vec<AgentType>,
}

pub type Listener = Arc<dyn Fn(&str, Publication) + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
enum Status {
    Running,
    Idle,
    TurnFailed(Failure),
    Stopped,
}

#[derive(Debug, Clone, PartialEq)]
struct Failure {
    code: String,
    message: String,
    reusable: bool,
}

impl Failure {
    fn output(&self) -> Value {
        failure(&self.code, &self.message)
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    Completed(String),
    Failed(Failure),
    Interrupted(String),
}

struct Child {
    name: String,
    agent_type: Option<String>,
    id: String,
    core: Arc<Mutex<SessionCore>>,
    generation: u64,
    status: Status,
    interrupt: Option<watch::Sender<Option<String>>>,
    interrupted: bool,
    store: Option<crate::store::SessionStore>,
    outcomes: watch::Sender<Option<(u64, Outcome)>>,
}

#[derive(Default)]
pub struct SubagentManager {
    children: Mutex<Vec<Child>>,
    notifications: Mutex<Vec<String>>,
    listener: Mutex<Option<Listener>>,
}

impl std::fmt::Debug for SubagentManager {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SubagentManager")
            .finish_non_exhaustive()
    }
}

fn success() -> Value {
    json!({"type": "success"})
}

fn failure(code: &str, message: &str) -> Value {
    json!({"type": "error", "error": format!("{code}: {message}")})
}

fn not_found(name: &str) -> Value {
    failure("subagent_not_found", &format!("Unknown subagent: {name}"))
}

fn stopped() -> Value {
    failure("subagent_stopped", "Subagent is permanently closed")
}

#[must_use]
pub fn child_id(parent_session_id: &str, action_id: &str) -> String {
    let hex = vibe_core::text::sha256_hex(format!("{parent_session_id}\0{action_id}").as_bytes());
    format!("child-{}", &hex[..24])
}

fn answer(value: Value, meta: Option<Map<String, Value>>) -> ToolResult {
    ToolResult::Success {
        content: Vec::new(),
        structured_content: Some(value),
        meta,
    }
}

impl SubagentManager {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn listen(&self, listener: Listener) {
        *lock(&self.listener) = Some(listener);
    }

    #[must_use]
    pub fn child_with_callback(
        &self,
        callback_id: &str,
    ) -> Option<(String, Arc<Mutex<SessionCore>>)> {
        let children = lock(&self.children);
        children.iter().find_map(|child| {
            let core = lock(&child.core);
            let book = &core.callbacks;
            let holds = book.is_open(callback_id)
                || book.answered.contains_key(callback_id)
                || book.closed.iter().any(|closed| closed == callback_id);
            holds.then(|| (child.id.clone(), Arc::clone(&child.core)))
        })
    }

    #[must_use]
    pub fn child_core(&self, child_id: &str) -> Option<Arc<Mutex<SessionCore>>> {
        lock(&self.children)
            .iter()
            .find(|child| child.id == child_id)
            .map(|child| Arc::clone(&child.core))
    }

    pub fn interrupt_child(&self, child_id: &str, reason: &str) {
        if let Some(child) = lock(&self.children)
            .iter()
            .find(|child| child.id == child_id)
            && let Some(interrupt) = &child.interrupt
        {
            interrupt.send_replace(Some(reason.to_owned()));
        }
    }

    pub fn announce(&self, child_id: &str, publication: Publication) {
        let listener = lock(&self.listener).clone();
        if let Some(listener) = listener {
            listener(child_id, publication);
        }
    }

    pub fn take_notifications(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.notifications))
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn execute(
        self: &Arc<Self>,
        operation: &str,
        arguments: &Value,
        action_id: &str,
        parent_session_id: &str,
        environment: &TurnEnvironment,
        message_id: Option<String>,
        scratchpad: &std::path::Path,
    ) -> ToolResult {
        let text = |key: &str| {
            arguments
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let name = text("agentName");
        match operation {
            "list" => answer(self.list(), None),
            "spawn" => {
                let agent_type = arguments
                    .get("agentType")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let spawn = Spawn {
                    name,
                    message: text("message"),
                    agent_type,
                    id: child_id(parent_session_id, action_id),
                    parent: parent_session_id.to_owned(),
                    message_id,
                    scratchpad: scratchpad.to_path_buf(),
                };
                match self.spawn(spawn, environment) {
                    Ok(child) => {
                        let mut meta = Map::new();
                        meta.insert(LINK_META.to_owned(), json!({"childSessionId": child}));
                        answer(success(), Some(meta))
                    }
                    Err(refusal) => answer(refusal, None),
                }
            }
            "wait" => {
                let timeout = arguments
                    .get("timeoutMs")
                    .and_then(Value::as_u64)
                    .unwrap_or(1);
                answer(self.wait(&name, Duration::from_millis(timeout)).await, None)
            }
            "send_message" => answer(
                self.send_message(&name, &text("message"), environment, message_id),
                None,
            ),
            "interrupt" => answer(self.interrupt(&name), None),
            "stop" => answer(self.stop(&name).await, None),
            other => {
                ToolResult::failed("tool_failed", format!("Unsupported tool: subagent.{other}"))
            }
        }
    }

    fn list(&self) -> Value {
        let children = lock(&self.children);
        let agents: Vec<Value> = children
            .iter()
            .map(|child| {
                let (status, pending) = match &child.status {
                    Status::Running => ("running", true),
                    Status::Idle => ("idle", false),
                    Status::TurnFailed(_) => ("failed", false),
                    Status::Stopped => ("stopped", false),
                };
                let mut agent = json!({
                    "agentName": child.name,
                    "agentType": child.agent_type,
                    "pendingTurn": pending,
                    "status": status,
                });
                if let Status::TurnFailed(failure) = &child.status {
                    agent["error"] = json!(failure.message);
                }
                agent
            })
            .collect();
        json!({"agents": agents})
    }

    fn spawn(
        self: &Arc<Self>,
        spawn: Spawn,
        environment: &TurnEnvironment,
    ) -> Result<String, Value> {
        let Some(setup) = environment.subagents.as_ref() else {
            return Err(failure(
                "subagent_depth_limit",
                "Subagents cannot start subagents",
            ));
        };
        let declared = match &spawn.agent_type {
            None => None,
            Some(name) => match setup.agent_types.iter().find(|agent| &agent.name == name) {
                Some(agent) => Some(agent.clone()),
                None => return Err(failure("subagent_type_not_found", "Unknown subagent type")),
            },
        };
        let core = {
            let mut children = lock(&self.children);
            if children.iter().any(|child| child.name == spawn.name) {
                return Err(failure(
                    "subagent_name_conflict",
                    &format!("Subagent name is already reserved: {}", spawn.name),
                ));
            }
            if children.len() >= MAX_LIFETIME_NAMES {
                return Err(failure(
                    "subagent_name_limit",
                    "Subagent lifetime name limit reached",
                ));
            }
            if children
                .iter()
                .filter(|child| child.status != Status::Stopped)
                .count()
                >= MAX_CHILDREN
            {
                return Err(failure(
                    "subagent_child_limit",
                    "Subagent child limit reached",
                ));
            }
            if running(&children) >= MAX_CONCURRENT_TURNS {
                return Err(failure(
                    "subagent_concurrency_limit",
                    "Subagent concurrent Turn limit reached",
                ));
            }
            let state = HarnessState::new(
                &spawn.id,
                Some(&spawn.parent),
                &spawn.parent,
                vibe_core::clock::now_millis(),
            );
            let core = Arc::new(Mutex::new(SessionCore::new(
                state,
                spawn.scratchpad.clone(),
            )));
            let (outcomes, _) = watch::channel(None);
            children.push(Child {
                name: spawn.name.clone(),
                agent_type: spawn.agent_type.clone(),
                id: spawn.id.clone(),
                core: Arc::clone(&core),
                generation: 0,
                status: Status::Idle,
                interrupt: None,
                interrupted: false,
                store: None,
                outcomes,
            });
            core
        };
        {
            let locked = lock(&core);
            let store = environment
                .session_dir
                .as_ref()
                .and_then(|parent| parent.parent())
                .and_then(|root| {
                    crate::store::SessionStore::create_child(root.join(&spawn.id), &locked).ok()
                });
            let publication = locked.publication(crate::state::Advance::Journaled, None);
            drop(locked);
            if let Some(child) = lock(&self.children)
                .iter_mut()
                .find(|child| child.id == spawn.id)
            {
                child.store = store;
            }
            self.announce(&spawn.id, publication);
        }
        let child_environment =
            child_environment(environment, setup, declared.as_ref(), spawn.message_id);
        self.start_turn(&spawn.name, &spawn.message, child_environment);
        Ok(spawn.id)
    }

    fn start_turn(self: &Arc<Self>, name: &str, message: &str, environment: TurnEnvironment) {
        let (core, id, generation, interrupted) = {
            let mut children = lock(&self.children);
            let Some(child) = children.iter_mut().find(|child| child.name == name) else {
                return;
            };
            child.generation += 1;
            child.status = Status::Running;
            child.interrupted = false;
            let (interrupt, interrupted) = watch::channel(None);
            child.interrupt = Some(interrupt);
            (
                Arc::clone(&child.core),
                child.id.clone(),
                child.generation,
                interrupted,
            )
        };
        let turn_id = format!("{id}:turn:{generation}");
        let request = TurnRequest {
            content: vec![json!({"type": "text", "text": message})],
            ..TurnRequest::default()
        };
        {
            let mut locked = lock(&core);
            locked.begin_turn_as(&request, turn_id.clone());
            let publication = locked.publication(crate::state::Advance::Journaled, None);
            drop(locked);
            self.announce(&id, publication);
        }
        let manager = Arc::clone(self);
        let name = name.to_owned();
        tokio::spawn(async move {
            let sink_manager = Arc::clone(&manager);
            let sink_id = id.clone();
            let sink: crate::engine::Sink = Arc::new(move |publication: Publication| {
                sink_manager.announce(&sink_id, publication);
            });
            let end = run_turn(Arc::clone(&core), turn_id, environment, sink, interrupted).await;
            let outcome = match end {
                TurnEnd::Completed => Outcome::Completed(final_answer(&core)),
                TurnEnd::Interrupted => Outcome::Interrupted(interrupt_reason(&core)),
                TurnEnd::Failed(error) => Outcome::Failed(Failure {
                    code: if error.code.is_empty() {
                        "subagent_turn_failed".to_owned()
                    } else {
                        error.code
                    },
                    message: error.message,
                    reusable: true,
                }),
            };
            manager.finish(&name, generation, outcome);
        });
    }

    fn finish(&self, name: &str, generation: u64, outcome: Outcome) {
        let mut children = lock(&self.children);
        let Some(child) = children.iter_mut().find(|child| child.name == name) else {
            return;
        };
        child.interrupt = None;
        if let Some(store) = child.store.as_mut() {
            let _ = store.commit(&lock(&child.core), false);
        }
        let outcome = match outcome {
            Outcome::Interrupted(_) if child.interrupted => Outcome::Failed(Failure {
                code: WATCH_FAILURE.0.to_owned(),
                message: WATCH_FAILURE.1.to_owned(),
                reusable: false,
            }),
            other => other,
        };
        if child.status != Status::Stopped {
            child.status = match &outcome {
                Outcome::Failed(failure) => Status::TurnFailed(failure.clone()),
                _ => Status::Idle,
            };
        }
        let (status, level, message, content) = match &outcome {
            Outcome::Completed(text) => (
                "completed",
                "info",
                format!("Subagent {name} completed turn {generation}."),
                Some(text.clone()),
            ),
            Outcome::Failed(failure) => ("failed", "error", failure.message.clone(), None),
            Outcome::Interrupted(reason) => ("interrupted", "warning", reason.clone(), None),
        };
        let notification = json!({
            "id": format!("subagent:{}:{name}:{generation}:{status}", child.id),
            "source": {"type": "subagent", "agent_name": name, "status": status},
            "level": level,
            "message": message,
        });
        let mut text = format!(
            "Runtime notification:\n{}",
            serde_json::to_string(&notification).unwrap_or_default()
        );
        if let Some(content) = content.filter(|content| !content.is_empty()) {
            text = format!("{text}\n\n{content}");
        }
        lock(&self.notifications).push(text);
        child.outcomes.send_replace(Some((generation, outcome)));
    }

    async fn wait(&self, name: &str, timeout: Duration) -> Value {
        let (mut outcomes, generation) = {
            let children = lock(&self.children);
            let Some(child) = children.iter().find(|child| child.name == name) else {
                return not_found(name);
            };
            if child.status == Status::Stopped {
                return stopped();
            }
            if child.generation == 0 {
                return failure("subagent_not_ready", "Subagent has no available generation");
            }
            (child.outcomes.subscribe(), child.generation)
        };
        let settled = tokio::time::timeout(timeout, turn_outcome(&mut outcomes, generation)).await;
        match settled {
            Ok(Some(Outcome::Completed(text))) => json!({"type": "success", "value": text}),
            Ok(Some(Outcome::Failed(failure))) => failure.output(),
            Ok(Some(Outcome::Interrupted(reason))) => failure("subagent_interrupted", &reason),
            Ok(None) => stopped(),
            Err(_) => failure(
                "subagent_wait_timeout",
                &format!("Timed out waiting for {name}"),
            ),
        }
    }

    fn send_message(
        self: &Arc<Self>,
        name: &str,
        message: &str,
        environment: &TurnEnvironment,
        message_id: Option<String>,
    ) -> Value {
        let steer = {
            let children = lock(&self.children);
            let Some(child) = children.iter().find(|child| child.name == name) else {
                return not_found(name);
            };
            match &child.status {
                Status::Stopped => return stopped(),
                Status::TurnFailed(failure) if !failure.reusable => return failure.output(),
                Status::Running => Some(Arc::clone(&child.core)),
                Status::Idle | Status::TurnFailed(_) => {
                    if running(&children) >= MAX_CONCURRENT_TURNS {
                        return failure(
                            "subagent_concurrency_limit",
                            "Subagent concurrent Turn limit reached",
                        );
                    }
                    None
                }
            }
        };
        if let Some(core) = steer {
            lock(&core).conversation.push(ConversationMessage::User {
                content: vec![json!({"type": "text", "text": message})],
                injected: false,
            });
            return success();
        }
        let Some(setup) = environment.subagents.as_ref() else {
            return stopped();
        };
        let declared = lock(&self.children)
            .iter()
            .find(|child| child.name == name)
            .and_then(|child| child.agent_type.clone())
            .and_then(|kind| {
                setup
                    .agent_types
                    .iter()
                    .find(|agent| agent.name == kind)
                    .cloned()
            });
        self.start_turn(
            name,
            message,
            child_environment(environment, setup, declared.as_ref(), message_id),
        );
        success()
    }

    fn interrupt(&self, name: &str) -> Value {
        let mut children = lock(&self.children);
        let Some(child) = children.iter_mut().find(|child| child.name == name) else {
            return not_found(name);
        };
        match &child.status {
            Status::Running => {
                child.interrupted = true;
                if let Some(interrupt) = &child.interrupt {
                    interrupt.send_replace(Some(INTERRUPT_REASON.to_owned()));
                }
                success()
            }
            Status::TurnFailed(failure) if !failure.reusable => failure.output(),
            Status::Idle | Status::TurnFailed(_) => {
                failure("subagent_not_running", "Subagent has no active Turn")
            }
            Status::Stopped => stopped(),
        }
    }

    async fn stop(&self, name: &str) -> Value {
        let (mut outcomes, generation) = {
            let mut children = lock(&self.children);
            let Some(child) = children.iter_mut().find(|child| child.name == name) else {
                return not_found(name);
            };
            match child.status {
                Status::Stopped => return success(),
                Status::Running => {
                    child.interrupted = true;
                    if let Some(interrupt) = &child.interrupt {
                        interrupt.send_replace(Some(INTERRUPT_REASON.to_owned()));
                    }
                    (Some(child.outcomes.subscribe()), child.generation)
                }
                _ => {
                    child.status = Status::Stopped;
                    discard(child);
                    (None, child.generation)
                }
            }
        };
        if let Some(outcomes) = outcomes.as_mut() {
            turn_outcome(outcomes, generation).await;
            if let Some(child) = lock(&self.children)
                .iter_mut()
                .find(|child| child.name == name)
            {
                child.status = Status::Stopped;
                discard(child);
            }
        }
        success()
    }

    pub fn shut_down(&self) {
        for child in lock(&self.children).iter() {
            if let Some(interrupt) = &child.interrupt {
                interrupt.send_replace(Some(INTERRUPT_REASON.to_owned()));
            }
        }
    }
}

struct Spawn {
    name: String,
    message: String,
    agent_type: Option<String>,
    id: String,
    parent: String,
    message_id: Option<String>,
    scratchpad: std::path::PathBuf,
}

async fn turn_outcome(
    outcomes: &mut watch::Receiver<Option<(u64, Outcome)>>,
    generation: u64,
) -> Option<Outcome> {
    loop {
        if let Some((ended, outcome)) = outcomes.borrow_and_update().clone()
            && ended >= generation
        {
            return Some(outcome);
        }
        if outcomes.changed().await.is_err() {
            return None;
        }
    }
}

fn discard(child: &mut Child) {
    if let Some(store) = child.store.take() {
        let _ = std::fs::remove_dir_all(store.dir());
    }
}

fn running(children: &[Child]) -> usize {
    children
        .iter()
        .filter(|child| child.status == Status::Running)
        .count()
}

fn interrupt_reason(core: &Arc<Mutex<SessionCore>>) -> String {
    lock(core)
        .projector
        .state
        .latest_turn
        .as_ref()
        .and_then(|turn| turn.reason.clone())
        .filter(|reason| !reason.is_empty())
        .unwrap_or_else(|| INTERRUPT_REASON.to_owned())
}

fn final_answer(core: &Arc<Mutex<SessionCore>>) -> String {
    lock(core)
        .conversation
        .iter()
        .rev()
        .find_map(|message| match message {
            ConversationMessage::Assistant { text, .. } => Some(text.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

fn child_environment(
    parent: &TurnEnvironment,
    setup: &SubagentSetup,
    declared: Option<&AgentType>,
    message_id: Option<String>,
) -> TurnEnvironment {
    let mut prompt = setup.prompt.clone();
    if let Some(instructions) = declared.and_then(|agent| agent.instructions.clone()) {
        prompt.instructions = instructions;
    }
    let callables: Vec<crate::programmatic::Callable> = parent
        .callables
        .iter()
        .filter(|callable| callable.group != "subagent")
        .filter(|callable| declared.is_none() || callable.group != "vibe")
        .cloned()
        .collect();
    let mut environment = parent.clone();
    if let Some(agent) = declared {
        environment
            .tools
            .retain(|tool| DECLARED_TOOLS.contains(&tool.name));
        environment.gate = Arc::new(CeilingGate {
            inner: Arc::clone(&parent.gate),
            ceiling: agent.ceiling.clone(),
        });
    }
    environment.system_prompt = crate::prompt::system_prompt(&prompt);
    environment.functions = Arc::new(crate::programmatic::documents(&callables));
    environment.callables = Arc::new(callables);
    environment.subagents = None;
    environment.message_id = message_id;
    environment.session_dir = None;
    environment
}

struct CeilingGate {
    inner: Arc<dyn crate::gate::ToolGate>,
    ceiling: BTreeMap<String, String>,
}

impl crate::gate::ToolGate for CeilingGate {
    fn check<'a>(
        &'a self,
        action: &'a crate::state::ToolAction,
        approver: &'a dyn crate::gate::Approver,
    ) -> crate::gate::GateFuture<'a> {
        if self
            .ceiling
            .get(&action.tool_name)
            .is_some_and(|mode| mode == "deny")
        {
            return Box::pin(async {
                crate::gate::GateVerdict::Refuse {
                    approval: crate::gate::approval_record("skip", "never", "never"),
                    message: "Tool execution denied by approval policy".to_owned(),
                }
            });
        }
        self.inner.check(action, approver)
    }
}

#[cfg(test)]
mod subagents_tests;
