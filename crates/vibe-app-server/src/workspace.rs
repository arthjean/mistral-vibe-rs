use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use vibe_core::sync::lock;

mod account;
pub use account::AccountLookup;
mod agents;
mod config;
mod internal;
mod provider_auth;
mod session_config;
mod sessions;
mod setup;
mod skills;
mod system_prompt;
pub(crate) use sessions::{
    history_entry_id, reference_message_index, rewind_entry_index, runtime_attachment,
};
pub use system_prompt::{PromptHost, SessionPromptScope, SystemPromptError};
mod worktrees;

use crate::builtin_agents;
use crate::host::now_millis;
use crate::params::{self, optional_string, required_string, usize_param};
use crate::vocabulary::AgentSafety;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use thiserror::Error;
use toml::{Table, Value as TomlValue};
use vibe_core::compaction::manager::CompactionPromptResolution;
use vibe_core::config::{
    ConfigDiscovery, ConfigMutation, ConfigPatchOp, ConfigPaths, ConfigSnapshot, ConfigTarget,
    ConfigWrite, DotenvValues, JsonPointer, LayeredConfig, PatchOperation, ProxyEnvironmentStore,
    ProxyKey,
};
use vibe_core::continuity::SessionContinuity;
use vibe_core::events::ModelMessage;
use vibe_core::extensions::{
    AgentKind, AgentProfile, AgentRegistry, DiscoveryRoots, ExtensionCatalog, ExtensionSource,
    discover_extensions,
};
use vibe_core::mcp::McpServerConfig;
use vibe_core::middleware::CompactionSettings;
use vibe_core::policy::AllowlistPersistence;
use vibe_core::skills::{
    RegistrySources, SearchInputs, SkillDiscovery, search_paths, skill_summary,
};
use vibe_core::storage::{HydratedSession, SessionLogging, SessionStore, StorageError};
use vibe_core::tools::config::ToolConfigResolver;
use vibe_core::tools::descriptions::{
    DirectoryDescriptions, SearchInputs as ToolSearchInputs, search_paths as tool_search_paths,
};

const MISTRAL_KEY: &str = "MISTRAL_API_KEY";

pub const WORKSPACE_METHODS: &[&str] = &[
    "agents/install",
    "agents/list",
    "agents/uninstall",
    "config/batchWrite",
    "config/fields/read",
    "config/model/write",
    "config/patch",
    "config/proxy/read",
    "config/proxy/write",
    "config/read",
    "config/reload",
    "config/schema",
    "config/thinking/write",
    "config/write",
    "session/agent/update",
    "skills/list",
    "setup/status",
    "setup/store-credential",
    "setup/submit-choices",
    "workspace/git/checkouts",
    "workspace/git/worktrees/limit/update",
    "workspace/git/worktrees/list",
    "workspace/git/worktrees/prune",
    "workspace/git/worktrees/reap",
    "workspace/git/worktrees/reap/cancel",
    "workspace/git/worktrees/remove",
    "workspace/prompt/prepare",
];

#[derive(Debug, Clone)]
pub struct WorkspacePaths {
    pub vibe_home: PathBuf,
    pub working_directory: PathBuf,
    pub session_root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RuntimeAttachment {
    pub id: String,
    pub working_directory: String,
    pub parent_session_id: Option<String>,
    pub agent: Option<String>,
    pub agent_profile: Option<AgentProfile>,
    pub hydrated: HydratedSession,
}

#[derive(Debug, Clone)]
pub struct RuntimeProjection {
    pub config: Value,
    pub bypass_tool_permissions: bool,
    pub active_agent: Value,
    pub agents: Vec<Value>,
    pub skills: Vec<Value>,
    pub issues: Vec<Value>,
}

pub(crate) fn agent_summary(profile: &AgentProfile) -> Value {
    json!({
        "name": profile.name,
        "displayName": profile.display_name,
        "description": profile.description,
        "safety": AgentSafety::parse(&profile.safety),
        "agentType": profile.kind,
    })
}

#[derive(Debug, Clone)]
pub struct WorkspaceDispatch {
    pub result: BTreeMap<String, Value>,
    pub attachment: Option<RuntimeAttachment>,
}

impl WorkspaceDispatch {
    fn result(entries: impl IntoIterator<Item = (impl Into<String>, Value)>) -> Self {
        Self {
            result: entries
                .into_iter()
                .map(|(key, value)| (key.into(), value))
                .collect(),
            attachment: None,
        }
    }
}

#[derive(Clone)]
pub struct WorkspaceService {
    paths: WorkspacePaths,
    defaults: Table,
    config: LayeredConfig,
    tool_config: ToolConfigResolver,
    store: SessionStore,
    continuity: SessionContinuity,
    discovery_roots: DiscoveryRoots,
    project_trusted: bool,
    allowed_roots: Vec<PathBuf>,
    agents: Arc<Mutex<AgentRegistry>>,
    forced_agents: BTreeSet<String>,
    persist_runtime_sessions: bool,
    drafts: Arc<Mutex<BTreeMap<String, HydratedSession>>>,
    session_logging: SessionLogging,
    identity_cache: Arc<vibe_core::identity::IdentityCache>,
    stored_keys: Arc<Mutex<BTreeMap<String, String>>>,
    seeded_skills: Option<Arc<BTreeMap<String, vibe_core::extensions::SkillDefinition>>>,
    unified_views: bool,
}

fn vibe_environment(vibe_home: &Path) -> BTreeMap<String, String> {
    DotenvValues::global(vibe_home)
        .environment()
        .into_iter()
        .filter(|(key, _)| key != "VIBE_HOME" && key.starts_with("VIBE_"))
        .collect()
}

fn project_skill_roots(config: &LayeredConfig, project_trusted: bool) -> Vec<PathBuf> {
    if !project_trusted {
        return Vec::new();
    }
    config.harness_files().project_roots()
}

fn project_discovery_roots(config: &LayeredConfig, project_trusted: bool) -> Vec<PathBuf> {
    if !project_trusted {
        return Vec::new();
    }
    config
        .harness_files()
        .project_roots()
        .into_iter()
        .map(|root| root.join(".vibe"))
        .collect()
}

fn tool_discovery(resolver: ToolConfigResolver) -> ConfigDiscovery {
    Arc::new(move || Ok(resolver.discovered_document()))
}

impl Default for WorkspaceService {
    fn default() -> Self {
        let working_directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let vibe_home = crate::host::vibe_home();
        let service = Self::build(
            WorkspacePaths {
                session_root: vibe_home.join("sessions"),
                vibe_home,
                working_directory,
            },
            false,
        );
        #[cfg(test)]
        let service = service.with_isolated_session_root();
        service
    }
}

#[cfg(test)]
impl WorkspaceService {
    fn with_isolated_session_root(mut self) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let index = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let root = self
            .session_logging
            .save_dir
            .join(format!("isolated-{}-{index}", std::process::id()));
        self.session_logging.save_dir.clone_from(&root);
        self.paths.session_root = root;
        self.store = self.session_logging.store();
        self.continuity = SessionContinuity::new(self.store.clone());
        self
    }
}

impl WorkspaceService {
    pub fn new(
        paths: WorkspacePaths,
        project_trusted: bool,
    ) -> Result<Self, WorkspaceServiceError> {
        Ok(Self::build(paths, project_trusted))
    }

    #[must_use]
    pub fn vibe_home(&self) -> &Path {
        &self.paths.vibe_home
    }

    #[must_use]
    pub fn working_directory(&self) -> &Path {
        &self.paths.working_directory
    }

    fn build(mut paths: WorkspacePaths, project_trusted: bool) -> Self {
        let defaults = vibe_core::config::registry::default_document();
        let config = LayeredConfig::new(
            ConfigPaths {
                vibe_home: paths.vibe_home.clone(),
                working_directory: paths.working_directory.clone(),
            },
            defaults.clone(),
        )
        .with_environment(vibe_environment(&paths.vibe_home))
        .with_discovery(tool_discovery(ToolConfigResolver::new()))
        .with_project_trusted(project_trusted);
        let tool_config = ToolConfigResolver::new();
        tool_config.follow(&config);
        let user_extensions = paths.vibe_home.join("extensions");
        let discovery_roots = DiscoveryRoots {
            configured: Vec::new(),
            project: project_discovery_roots(&config, project_trusted),
            user: vec![paths.vibe_home.clone(), user_extensions.clone()],
            project_trusted,
            agents: Vec::new(),
            skills: SkillDiscovery::default(),
        };
        let mut registry = AgentRegistry::with_initial(
            builtin_agents::default_profile(),
            user_extensions.join("agents"),
        );
        for profile in builtin_agents::profiles(&paths.vibe_home) {
            registry.register_builtin(profile);
        }
        let session_logging = config
            .load()
            .map(|snapshot| SessionLogging::from_effective(&snapshot.effective, &paths.vibe_home))
            .unwrap_or_else(|_| SessionLogging::defaults(&paths.vibe_home));
        paths.session_root.clone_from(&session_logging.save_dir);
        let store = session_logging.store();
        vibe_core::storage::permissions::start_restrict_session_log_permissions(
            &session_logging.save_dir,
        );
        Self {
            config,
            tool_config,
            store: store.clone(),
            continuity: SessionContinuity::new(store),
            defaults,
            discovery_roots,
            project_trusted,
            allowed_roots: vec![paths.working_directory.clone()],
            paths,
            agents: Arc::new(Mutex::new(registry)),
            forced_agents: BTreeSet::new(),
            persist_runtime_sessions: false,
            drafts: Arc::new(Mutex::new(BTreeMap::new())),
            session_logging,
            identity_cache: Arc::default(),
            stored_keys: Arc::default(),
            seeded_skills: None,
            unified_views: false,
        }
    }

    #[must_use]
    pub fn session_logging(&self) -> &SessionLogging {
        &self.session_logging
    }

    #[must_use]
    pub fn logged_session_root(&self) -> Option<PathBuf> {
        self.session_logging
            .enabled
            .then(|| self.paths.session_root.clone())
    }

    #[must_use]
    pub fn session_root(&self) -> &Path {
        &self.paths.session_root
    }

    #[must_use]
    pub fn layered_config(&self) -> LayeredConfig {
        self.config.clone()
    }

    #[must_use]
    pub fn session_store(&self) -> SessionStore {
        self.store.clone()
    }

    #[must_use]
    pub const fn project_trusted(&self) -> bool {
        self.project_trusted
    }

    #[must_use]
    pub fn tool_config(&self) -> ToolConfigResolver {
        self.tool_config.clone()
    }

    #[must_use]
    pub fn allowlist_persistence(&self) -> AllowlistPersistence {
        let config = self.config.clone();
        Arc::new(move |tool: &str, patterns: &[String]| {
            if patterns.is_empty() {
                let operation = ConfigPatchOp {
                    mutation: ConfigMutation::set(
                        ["tools", tool, "permission"],
                        toml::Value::String("always".to_owned()),
                    ),
                    target: None,
                };
                return config
                    .apply_patch(&[operation], "permanent tool approval")
                    .map(|_| ())
                    .map_err(|error| error.to_string());
            }
            let snapshot = config.load().map_err(|error| error.to_string())?;
            let mut merged = snapshot
                .effective
                .get("tools")
                .and_then(toml::Value::as_table)
                .and_then(|tools| tools.get(tool))
                .and_then(toml::Value::as_table)
                .and_then(|settings| settings.get("allowlist"))
                .and_then(toml::Value::as_array)
                .map(|entries| {
                    entries
                        .iter()
                        .filter_map(toml::Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let before = merged.len();
            merged.extend(patterns.iter().cloned());
            merged.sort();
            merged.dedup();
            if merged.len() == before {
                return Ok(());
            }
            let operation = ConfigPatchOp {
                mutation: ConfigMutation::set(
                    ["tools", tool, "allowlist"],
                    toml::Value::Array(merged.into_iter().map(toml::Value::String).collect()),
                ),
                target: None,
            };
            config
                .apply_patch(&[operation], "permanent tool approval")
                .map(|_| ())
                .map_err(|error| error.to_string())
        })
    }

    #[must_use]
    pub fn context_window(&self) -> u64 {
        self.compaction_settings().auto_compact_threshold
    }

    #[must_use]
    pub fn compaction_settings(&self) -> CompactionSettings {
        self.read_config(
            CompactionSettings::default(),
            ConfigSnapshot::compaction_settings,
        )
    }

    #[must_use]
    pub fn compaction_prompts(&self) -> CompactionPromptResolution {
        CompactionPromptResolution::resolve(
            &self.compaction_settings().compaction_prompt_id,
            &self.config.harness_files().prompts_dirs(),
        )
    }

    pub fn migrate_configuration(&self) -> Result<Vec<String>, WorkspaceServiceError> {
        self.config.migrate_sources().map_err(config_error)
    }

    #[must_use]
    pub fn with_unified_views(mut self, unified_views: bool) -> Self {
        self.unified_views = unified_views;
        self
    }

    pub(crate) fn published_config_view(
        &self,
        snapshot: &vibe_core::config::ConfigSnapshot,
    ) -> Value {
        if self.unified_views {
            snapshot.unified_config_view()
        } else {
            snapshot.config_view()
        }
    }

    #[must_use]
    pub fn with_runtime_session_persistence(mut self) -> Self {
        self.persist_runtime_sessions = true;
        self
    }

    #[must_use]
    pub fn for_runtime_session_root(
        session_root: impl Into<PathBuf>,
        working_directory: impl Into<PathBuf>,
    ) -> Self {
        let session_root = session_root.into();
        let vibe_home = session_root
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| session_root.clone());
        Self::build(
            WorkspacePaths {
                vibe_home,
                working_directory: working_directory.into(),
                session_root,
            },
            false,
        )
        .with_runtime_session_persistence()
    }

    #[must_use]
    pub const fn persists_runtime_sessions(&self) -> bool {
        self.persist_runtime_sessions && self.session_logging.enabled
    }

    #[must_use]
    pub fn active_model_pricing(&self) -> (f64, f64, Option<f64>) {
        self.read_config((0.0, 0.0, None), ConfigSnapshot::active_model_pricing)
    }

    #[must_use]
    pub fn active_model_alias(&self) -> Option<String> {
        self.read_config(None, |snapshot| {
            snapshot.config_view()["activeModel"]["alias"]
                .as_str()
                .map(ToOwned::to_owned)
        })
    }

    pub fn displayed_workdir(&self) -> Option<String> {
        self.read_config(None, |snapshot| {
            Some(effective_text(snapshot, "displayed_workdir", ""))
                .filter(|workdir| !workdir.is_empty())
        })
    }

    pub fn active_model_supports_images(&self) -> bool {
        self.read_config(true, |snapshot| {
            snapshot.config_view()["activeModel"]["supportsImages"] == json!(true)
        })
    }

    fn vibe_base_url(&self) -> String {
        self.read_config(String::new(), |snapshot| {
            effective_text(snapshot, "vibe_base_url", "")
        })
    }

    pub fn session_logging_enabled(&self) -> bool {
        self.read_config(true, |snapshot| {
            snapshot
                .effective
                .get("session_logging")
                .and_then(TomlValue::as_table)
                .and_then(|logging| logging.get("enabled"))
                .and_then(TomlValue::as_bool)
                .unwrap_or(true)
        })
    }

    pub fn telemetry_enabled(&self) -> bool {
        self.read_config(false, |snapshot| {
            snapshot
                .effective
                .get("enable_telemetry")
                .and_then(TomlValue::as_bool)
                .unwrap_or(true)
        })
    }

    #[must_use]
    pub fn with_seeded_skills(
        mut self,
        skills: Option<Arc<BTreeMap<String, vibe_core::extensions::SkillDefinition>>>,
    ) -> Self {
        self.seeded_skills = skills;
        self
    }

    #[must_use]
    pub fn skill_seed(&self) -> BTreeMap<String, vibe_core::extensions::SkillDefinition> {
        self.seeded_skills
            .as_deref()
            .cloned()
            .unwrap_or_else(vibe_core::skills::builtins::builtin_skills)
    }

    #[must_use]
    pub fn with_allowed_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.allowed_roots.extend(roots);
        self.config = self
            .config
            .clone()
            .with_additional_roots(self.allowed_roots.clone());
        self.discovery_roots.project = project_discovery_roots(&self.config, self.project_trusted);
        self
    }

    pub fn dispatch(
        &self,
        method: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        match method {
            "config/read" => self.config_read(),
            "config/reload" => Ok(WorkspaceDispatch::result([] as [(&str, Value); 0])),
            "config/schema" => Ok(WorkspaceDispatch::result([
                (
                    "configSchemaVersion",
                    Value::from(LayeredConfig::schema_version()),
                ),
                ("schema", LayeredConfig::schema()),
            ])),
            "config/patch" => self.config_patch(params, "config screen edit"),
            "config/write" => self.config_patch(params, "config write"),
            "config/model/write" => self.model_config_write(params),
            "config/fields/read" => self.config_fields_read(),
            "config/batchWrite" => self.config_batch_write(params),
            "config/thinking/write" => self.thinking_write(params),
            "config/proxy/write" => self.proxy_write(params),
            "config/proxy/read" => self.proxy_read(),
            "session/list" => self.session_list(params),
            "history/list" => self.history_list(params),
            "session/log/read" => self.session_log(params),
            "session/resume" => self.resume(params),
            "session/continue" => self.continue_session(params),
            "session/fork" => self.fork(params),
            "session/title/update" => self.title_update(params),
            "session/delete" => self.delete(params),
            "session/history/clear" => self.history_clear(params),
            "agents/list" => self.agents_list(params),
            "agents/install" => self.agent_install(params),
            "agents/uninstall" => self.agent_uninstall(params),
            "session/agent/update" => self.agent_update(params),
            "skills/list" => self.skills_list(),
            "workspace/git/checkouts" => self.git_checkouts(params),
            "workspace/git/worktrees/list" => self.worktrees_list(params),
            "workspace/git/worktrees/limit/update" => self.worktrees_limit_update(params),
            "workspace/git/worktrees/prune" => self.worktrees_prune(params),
            "workspace/git/worktrees/remove" => self.worktrees_remove(params),
            "workspace/git/worktrees/reap" => self.worktrees_reap(params),
            "setup/status" => self.setup_status(params),
            "setup/store-credential" => self.setup_store_credential(params),
            "setup/submit-choices" => self.setup_submit_choices(params),
            "workspace/git/worktrees/reap/cancel" => self.worktrees_reap_cancel(params),
            _ => Err(WorkspaceServiceError::MethodNotFound(method.to_owned())),
        }
    }

    pub fn dispatch_scoped(
        &self,
        method: &str,
        params: &BTreeMap<String, Value>,
        working_directory: PathBuf,
        project_trusted: bool,
        project_file_trust: Option<bool>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let mut scoped = self.clone();
        scoped.config = self
            .config
            .scoped_to_working_directory(working_directory, project_trusted)
            .with_project_file_trust(project_file_trust);
        scoped.dispatch(method, params)
    }

    fn read_config<T>(&self, fallback: T, read: impl FnOnce(&ConfigSnapshot) -> T) -> T {
        self.config
            .load()
            .map_or(fallback, |snapshot| read(&snapshot))
    }
}

fn effective_text(snapshot: &ConfigSnapshot, key: &str, default: &str) -> String {
    snapshot
        .effective
        .get(key)
        .and_then(TomlValue::as_str)
        .unwrap_or(default)
        .to_owned()
}

fn parse_params<T: serde::de::DeserializeOwned>(
    params: &BTreeMap<String, Value>,
) -> Result<T, WorkspaceServiceError> {
    serde_json::from_value(Value::Object(
        params.clone().into_iter().collect::<Map<_, _>>(),
    ))
    .map_err(|error| WorkspaceServiceError::InvalidParams(error.to_string()))
}

fn config_error(error: vibe_core::config::ConfigError) -> WorkspaceServiceError {
    WorkspaceServiceError::Config(error.to_string())
}

fn storage_error(error: vibe_core::storage::StorageError) -> WorkspaceServiceError {
    let message = error.to_string();
    match error {
        vibe_core::storage::StorageError::NoSessions
        | vibe_core::storage::StorageError::SessionNotFound(_)
        | vibe_core::storage::StorageError::AmbiguousSession(_) => {
            WorkspaceServiceError::NotFound(message)
        }
        _ => WorkspaceServiceError::Storage(message),
    }
}

impl From<params::ParamError> for WorkspaceServiceError {
    fn from(error: params::ParamError) -> Self {
        Self::InvalidParams(error.message())
    }
}

#[derive(Debug, Error)]
pub enum WorkspaceServiceError {
    #[error("unknown workspace method `{0}`")]
    MethodNotFound(String),
    #[error("invalid parameters: {0}")]
    InvalidParams(String),
    #[error("{0}")]
    NotFound(String),
    #[error("configuration failed: {0}")]
    Config(String),
    #[error("session storage failed: {0}")]
    Storage(String),
    #[error("extension failed: {0}")]
    Extension(String),
    #[error("prompt preparation failed: {0}")]
    Prompt(String),
    #[error("JSON conversion failed: {0}")]
    Json(#[from] serde_json::Error),
    #[error("invalid request parameters")]
    Rejected(Vec<vibe_protocol::InvalidParamsIssue>),
    #[error("{1}")]
    Refused(vibe_protocol::ProtocolErrorCode, String),
}

#[cfg(test)]
mod workspace_tests;

#[must_use]
pub fn has_agents_md(working_directory: &Path) -> bool {
    ["AGENTS.md", "VIBE.md"]
        .into_iter()
        .any(|name| working_directory.join(name).is_file())
}
