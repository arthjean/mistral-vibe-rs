use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;
use vibe_core::engine::CompletionProvider;
use vibe_core::provider::config::ModelConfig;

use crate::catalog::ModelTool;
use crate::gate::ToolGate;
use crate::state::{Advance, HarnessState, PublicError};
use crate::tools::files::Workspace;
use crate::tools::shell::ShellContext;

mod calls;
mod compaction_run;
mod conversation;
mod execute;
mod fork;
mod program;
mod provider_errors;
mod session_core;
mod stream;
mod turn;

pub use calls::model_content;
pub(crate) use calls::sorted;
pub use compaction_run::{CompactionEnd, compact_session};
pub use conversation::{ConversationMessage, FILE_IMAGE_LINK};
pub use fork::{fork_core, fork_core_before, fork_core_through, import_core};
pub use session_core::SessionCore;
pub use turn::run_turn;

#[derive(Debug, Clone, Default)]
pub struct TurnRequest {
    pub content: Vec<Value>,
    pub client_message_id: Option<String>,
    pub user_display_content: Option<Value>,
    pub injected: bool,
}

#[derive(Debug, Clone)]
pub struct Publication {
    pub state: HarnessState,
    pub advance: Advance,
    pub callbacks: Vec<Value>,
    pub event: Option<CallbackEvent>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallbackEvent {
    Requested(Value),
    Resolved(Value),
}

pub type Sink = Arc<dyn Fn(Publication) + Send + Sync>;

#[derive(Clone)]
pub struct TurnEnvironment {
    pub provider: Arc<dyn CompletionProvider>,
    pub model: Option<ModelConfig>,
    pub system_prompt: String,
    pub tools: Vec<ModelTool>,
    pub metadata: BTreeMap<String, String>,
    pub workspace: Workspace,
    pub shell: ShellContext,
    pub gate: Arc<dyn ToolGate>,
    pub skills: Vec<(String, String)>,
    pub callables: Arc<Vec<crate::programmatic::Callable>>,
    pub functions: Arc<Vec<crate::discovery::Function>>,
    pub provided: Option<Arc<dyn crate::programmatic::ProvidedTools>>,
    pub session_dir: Option<std::path::PathBuf>,
    pub subagents: Option<Arc<crate::subagents::SubagentSetup>>,
    pub message_id: Option<String>,
    pub compact_threshold: u64,
    pub max_iterations: Option<u32>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TurnEnd {
    Completed,
    Interrupted,
    Failed(PublicError),
}
