use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use url::Url;

use crate::config::DotenvValues;
use crate::extensions::{DiscoveryRoots, SkillDefinition};
use crate::policy::{
    PermissionContext, PermissionMode, PermissionRequirement, PolicyGuardedTool, ToolGuard,
};
use crate::skills::SkillDiscovery;
use crate::tools::config::{SharedToolConfig, TodoConfig, ToolConfigResolver, declared_document};
use crate::tools::document::Document;
use crate::tools::{
    OwnedToolHandlerFuture, RegistrationOutcome, ToolError, ToolHandler, ToolInvocation,
    ToolOutputSink, ToolRegistry,
};

mod skill;
mod todo;
mod web_fetch;
mod web_search;

pub use skill::skill_payload;
use skill::{SkillInvocationResolver, run_skill, skill_spec};
use todo::{run_todo, todo_spec};
use web_fetch::{fetch_url, web_fetch_handler, web_fetch_spec};
use web_search::{web_search_handler, web_search_spec};

const MAX_FETCH_REDIRECTS: usize = 20;
const MAX_LISTED_SKILLS: usize = 40;
const MAX_LISTED_SKILL_FILES: usize = 10;

const SEARCH_USER_AGENT: &str = concat!(
    "mistral-client-python/mistral-vibe-rs/",
    env!("CARGO_PKG_VERSION")
);

#[derive(Clone)]
pub struct WebSearchAccess {
    pub endpoint: String,
    pub api_key: SecretString,
}

impl std::fmt::Debug for WebSearchAccess {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WebSearchAccess")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl WebSearchAccess {
    pub const DEFAULT_ENDPOINT: &'static str = "https://api.mistral.ai";

    #[must_use]
    pub fn from_environment(dotenv: &DotenvValues, variable: &str) -> Option<Self> {
        let key = dotenv.variable(variable).filter(|key| !key.is_empty())?;
        Some(Self {
            endpoint: Self::DEFAULT_ENDPOINT.to_owned(),
            api_key: SecretString::from(key),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TodoItem {
    pub id: String,
    pub content: String,
    #[serde(default = "TodoItem::default_status")]
    pub status: String,
    #[serde(default = "TodoItem::default_priority")]
    pub priority: String,
}

impl TodoItem {
    const STATUSES: [&'static str; 4] = ["pending", "in_progress", "completed", "cancelled"];
    const PRIORITIES: [&'static str; 3] = ["low", "medium", "high"];

    fn default_status() -> String {
        "pending".to_owned()
    }

    fn default_priority() -> String {
        "medium".to_owned()
    }

    fn document(&self) -> Document {
        Document::new()
            .field("id", self.id.clone())
            .field("content", self.content.clone())
            .field("status", self.status.clone())
            .field("priority", self.priority.clone())
    }
}

#[derive(Clone)]
pub struct BuiltinTools {
    vibe_home: PathBuf,
    web_search: Option<WebSearchAccess>,
    todos: Arc<Mutex<BTreeMap<String, Vec<TodoItem>>>>,
    loaded_skills: Arc<Mutex<BTreeMap<String, BTreeSet<String>>>>,
    builtin_skills: Arc<BTreeMap<String, SkillDefinition>>,
}

impl std::fmt::Debug for BuiltinTools {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BuiltinTools")
            .field("vibe_home", &self.vibe_home)
            .field("web_search", &self.web_search.is_some())
            .finish_non_exhaustive()
    }
}

impl BuiltinTools {
    #[must_use]
    pub fn new(vibe_home: impl Into<PathBuf>, web_search: Option<WebSearchAccess>) -> Self {
        Self {
            vibe_home: vibe_home.into(),
            web_search,
            todos: Arc::new(Mutex::new(BTreeMap::new())),
            loaded_skills: Arc::new(Mutex::new(BTreeMap::new())),
            builtin_skills: Arc::new(crate::skills::builtins::builtin_skills()),
        }
    }

    #[must_use]
    pub fn with_builtin_skill(mut self, skill: SkillDefinition) -> Self {
        Arc::make_mut(&mut self.builtin_skills).insert(skill.name.clone(), skill);
        self
    }

    #[must_use]
    pub fn with_seeded_skills(mut self, skills: Arc<BTreeMap<String, SkillDefinition>>) -> Self {
        self.builtin_skills = skills;
        self
    }

    #[must_use]
    pub fn with_web_search(mut self, access: Option<WebSearchAccess>) -> Self {
        self.web_search = access;
        self
    }

    pub fn register(
        &self,
        session_id: &str,
        skills: SkillDiscovery,
        registry: &ToolRegistry,
        guard: &ToolGuard,
    ) -> Result<Vec<RegistrationOutcome>, ToolError> {
        let ToolGuard {
            policy,
            approval,
            config,
            scratchpad: _,
        } = guard;
        let mut outcomes = vec![
            registry.register(
                todo_spec(),
                Arc::new(PolicyGuardedTool::new(
                    "todo",
                    policy.clone(),
                    approval.clone(),
                    Arc::new(|_invocation| Ok(PermissionContext::deferred())),
                    self.todo_handler(session_id, config),
                )),
            )?,
            registry.register(
                skill_spec(),
                Arc::new(PolicyGuardedTool::new(
                    "skill",
                    policy.clone(),
                    approval.clone(),
                    Arc::new(|_invocation| Ok(PermissionContext::settled(PermissionMode::Always))),
                    self.skill_handler(session_id, skills.clone()),
                )),
            )?,
            registry.register(
                web_fetch_spec(),
                Arc::new(PolicyGuardedTool::new(
                    "web_fetch",
                    policy.clone(),
                    approval.clone(),
                    {
                        let settings = config.clone();
                        Arc::new(move |invocation: &ToolInvocation| {
                            let configured = settings.view::<SharedToolConfig>("web_fetch");
                            if configured.permission != PermissionMode::Ask {
                                return Ok(PermissionContext::settled(configured.permission));
                            }
                            let url = fetch_url(&invocation.arguments)?;
                            let Some(origin) = web_fetch::url_origin(&url) else {
                                return Ok(PermissionContext::deferred());
                            };
                            Ok(PermissionContext::asking(vec![
                                PermissionRequirement::url_pattern(&origin),
                            ]))
                        })
                    },
                    web_fetch_handler(config.clone()),
                )),
            )?,
        ];
        if let Some(access) = &self.web_search {
            let access = access.clone();
            Url::parse(&access.endpoint).map_err(|error| {
                ToolError::Execution(format!(
                    "the web search endpoint `{}` is not a URL: {error}",
                    access.endpoint
                ))
            })?;
            outcomes.push(registry.register(
                web_search_spec(),
                Arc::new(PolicyGuardedTool::new(
                    "web_search",
                    policy.clone(),
                    approval.clone(),
                    Arc::new(|_invocation| Ok(PermissionContext::deferred())),
                    web_search_handler(access, config.clone()),
                )),
            )?);
        }
        registry.set_invoked_skills(Arc::new(SkillInvocationResolver {
            roots: DiscoveryRoots {
                skills,
                ..DiscoveryRoots::default()
            },
            builtins: self.builtin_skills.clone(),
            loaded: self.loaded_skills.clone(),
            session_id: session_id.to_owned(),
        }));
        Ok(outcomes)
    }

    fn todo_handler(&self, session_id: &str, config: &ToolConfigResolver) -> Arc<dyn ToolHandler> {
        let todos = self.todos.clone();
        let session_id = session_id.to_owned();
        let config = config.clone();
        Arc::new(
            move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
                let todos = todos.clone();
                let session_id = session_id.clone();
                let settings: TodoConfig = config.view("todo");
                let arguments = invocation.arguments.clone();
                Box::pin(async move { run_todo(&todos, &session_id, &arguments, &settings) })
            },
        )
    }

    fn skill_handler(&self, session_id: &str, skills: SkillDiscovery) -> Arc<dyn ToolHandler> {
        let roots = DiscoveryRoots {
            skills,
            ..DiscoveryRoots::default()
        };
        let loaded = self.loaded_skills.clone();
        let builtins = self.builtin_skills.clone();
        let session_id = session_id.to_owned();
        Arc::new(
            move |invocation: &ToolInvocation, _output: ToolOutputSink| -> OwnedToolHandlerFuture {
                let roots = roots.clone();
                let builtins = builtins.clone();
                let loaded = loaded.clone();
                let session_id = session_id.clone();
                let name = invocation.arguments["name"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                Box::pin(async move { run_skill(&roots, &builtins, &loaded, &session_id, &name) })
            },
        )
    }
}

#[cfg(test)]
mod builtins_tests;
