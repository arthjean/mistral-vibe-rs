use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use toml::Table;

use crate::sync::lock;
use crate::text::sha256_hex;
use document::{fingerprint_optional, read_table_optional, validate_table};
use effective::finalize_effective;
use environment::environment_table;
use merge::merge_layer;
use transaction::{
    ConfigFileLock, cleanup_orphan_sidecars, ensure_private_directory, recover_transaction,
};

pub mod admin;
mod document;
pub mod dotenv;
mod effective;
pub(crate) mod encode;
mod environment;
mod error;
pub mod events;
pub mod experiments_layer;
pub mod harness;
mod integrations;
pub mod introspect;
pub mod mcp;
mod merge;
pub mod migration;
mod models;
pub mod patch;
mod providers;
mod proxy;
pub mod registry;
mod snapshot;
mod transaction;
mod view;
mod write;

#[cfg(test)]
mod config_tests;
#[cfg(test)]
mod defaults_tests;
#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod dotenv_tests;
#[cfg(test)]
mod events_tests;
#[cfg(test)]
mod experiments_layer_tests;
#[cfg(test)]
mod harness_tests;
#[cfg(test)]
mod introspect_tests;
#[cfg(test)]
mod layers_parity_tests;
#[cfg(test)]
mod mcp_parity_tests;
#[cfg(test)]
mod mcp_tests;
#[cfg(test)]
mod merge_tests;
#[cfg(test)]
mod migration_tests;
#[cfg(test)]
mod patch_tests;
#[cfg(test)]
mod persist_provider_tests;
#[cfg(test)]
mod registry_tests;
#[cfg(test)]
mod surface_parity_tests;
#[cfg(test)]
mod view_tests;

pub use dotenv::{DotenvValues, global_env_file, inherited_by_children};
pub use encode::encode_document;
pub use error::ConfigError;
pub use events::{ConfigChangeBus, ConfigChangeEvent, ConfigSubscription};
pub use experiments_layer::{
    EXPERIMENTS_LAYER_NAME, ExperimentsLayer, MAPPED_EXPERIMENTS, PromptResolves, configured_fields,
};
pub use harness::{ConfigSource, HarnessFiles};
pub use introspect::{ConfigFieldView, ConfigFields, ConfigLayerValue, HIDDEN_FIELDS};
pub use models::{active_model_alias, available_model_aliases, default_model_alias};
pub use patch::{ConfigMutation, JsonPointer, PatchError, PatchOperation};
pub use proxy::{ProxyEnvironmentStore, ProxyKey, ProxyKeyError};
pub use snapshot::{ConfigSnapshot, IntegrationPreference};
pub use write::{ConfigPatchOp, ConfigPatchOutcome, ConfigWrite};

const ACTIVE_MODEL_FIELD: &str = "active_model";
const ROUTED_DEFAULT_MODEL_FIELD: &str = "routed_default_model";
const ROUTED_MODEL_CONFIG_FIELD: &str = "routed_model_config";

pub const AGENT_PROTECTED_FIELDS: [&str; 3] = [
    "console_base_url",
    "vibe_base_url",
    "vibe_code_sessions_base_url",
];

const CONFIG_FILE: &str = "config.toml";
const PROJECT_DIRECTORY: &str = ".vibe";
const TRANSACTION_FILE: &str = ".config-transaction.json";
const LOCK_FILE: &str = ".config.lock";
const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

pub const THEME_VALUES: [&str; 25] = [
    "system",
    "light",
    "dark",
    "auto",
    "ansi-light",
    "atom-one-light",
    "catppuccin-latte",
    "rose-pine-dawn",
    "solarized-light",
    "textual-light",
    "ansi-dark",
    "atom-one-dark",
    "catppuccin-frappe",
    "catppuccin-macchiato",
    "catppuccin-mocha",
    "dracula",
    "flexoki",
    "gruvbox",
    "monokai",
    "nord",
    "rose-pine",
    "rose-pine-moon",
    "solarized-dark",
    "textual-dark",
    "tokyo-night",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigLayerKind {
    Defaults,
    Discovered,
    Experiments,
    UserToml,
    ProjectToml,
    Environment,
    Runtime,
    Agent,
    Admin,
}

impl ConfigLayerKind {
    #[must_use]
    pub const fn reference_name(self) -> &'static str {
        match self {
            Self::Defaults => "default",
            Self::Discovered => "discovered",
            Self::Experiments => "growthbook",
            Self::UserToml => "user-toml",
            Self::ProjectToml => "project-toml",
            Self::Environment => "environment",
            Self::Runtime => "overrides",
            Self::Agent => "agent-profile",
            Self::Admin => "admin",
        }
    }
}

pub type ConfigDiscovery = Arc<dyn Fn() -> Result<Table, String> + Send + Sync>;

pub type ConfigObserver = Arc<dyn Fn(&ConfigSnapshot) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfigTarget {
    User,
    Project,
    Ephemeral,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ConfigLayer {
    pub kind: ConfigLayerKind,
    pub values: Table,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPaths {
    pub vibe_home: PathBuf,
    pub working_directory: PathBuf,
}

impl ConfigPaths {
    #[must_use]
    pub fn user_config(&self) -> PathBuf {
        self.vibe_home.join(CONFIG_FILE)
    }

    #[must_use]
    pub fn project_config(&self) -> PathBuf {
        self.discovered_project_config()
            .unwrap_or_else(|| self.local_project_config())
    }

    #[must_use]
    pub fn discovered_project_config(&self) -> Option<PathBuf> {
        harness::discover_project_config(&self.working_directory, &self.vibe_home)
    }

    #[must_use]
    pub fn local_project_config(&self) -> PathBuf {
        self.working_directory
            .join(PROJECT_DIRECTORY)
            .join(CONFIG_FILE)
    }
}

#[derive(Clone)]
pub struct LayeredConfig {
    paths: ConfigPaths,
    defaults: Table,
    discovery: Option<ConfigDiscovery>,
    experiments: Arc<Mutex<Table>>,
    admin: Arc<Mutex<Table>>,
    experiment_model_pending: Arc<AtomicBool>,
    runtime: Table,
    agent: Table,
    environment: BTreeMap<String, String>,
    project_trusted: bool,
    project_file_trust: Option<bool>,
    sources: BTreeSet<ConfigSource>,
    additional_roots: Vec<PathBuf>,
    ephemeral: Arc<Mutex<Table>>,
    migrated: Arc<Mutex<bool>>,
    migration_warnings: Arc<Mutex<Vec<String>>>,
    transaction_lock: Arc<Mutex<()>>,
    events: Arc<ConfigChangeBus>,
    observers: Arc<Mutex<Vec<ConfigObserver>>>,
}

impl LayeredConfig {
    #[must_use]
    pub fn working_directory(&self) -> &Path {
        &self.paths.working_directory
    }

    #[must_use]
    pub fn new(paths: ConfigPaths, defaults: Table) -> Self {
        Self {
            paths,
            defaults,
            discovery: None,
            experiments: Arc::new(Mutex::new(Table::new())),
            admin: Arc::new(Mutex::new(Table::new())),
            experiment_model_pending: Arc::new(AtomicBool::new(false)),
            runtime: Table::new(),
            agent: Table::new(),
            environment: BTreeMap::new(),
            project_trusted: false,
            project_file_trust: None,
            sources: ConfigSource::all(),
            additional_roots: Vec::new(),
            ephemeral: Arc::new(Mutex::new(Table::new())),
            migrated: Arc::new(Mutex::new(false)),
            migration_warnings: Arc::new(Mutex::new(Vec::new())),
            transaction_lock: Arc::new(Mutex::new(())),
            events: Arc::new(ConfigChangeBus::default()),
            observers: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn observe(&self, observer: ConfigObserver) {
        lock(&self.observers).push(observer);
    }

    #[must_use]
    pub fn with_sources(mut self, sources: BTreeSet<ConfigSource>) -> Self {
        self.sources = sources;
        self
    }

    #[must_use]
    pub fn with_additional_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.additional_roots = roots;
        self
    }

    #[must_use]
    pub fn harness_files(&self) -> HarnessFiles {
        HarnessFiles::new(
            self.paths.clone(),
            self.sources.clone(),
            self.additional_roots.clone(),
            self.project_trusted,
        )
        .with_project_file_trust(self.project_file_trust)
    }

    pub fn subscribe(
        &self,
        keys: Option<BTreeSet<String>>,
        callback: impl Fn(&ConfigChangeEvent) + Send + Sync + 'static,
    ) -> ConfigSubscription {
        self.events.subscribe(keys, callback)
    }

    #[must_use]
    pub fn with_discovery(mut self, discovery: ConfigDiscovery) -> Self {
        self.discovery = Some(discovery);
        self
    }

    #[must_use]
    pub fn with_experiments(self, values: Table) -> Self {
        self.set_experiments(values);
        self
    }

    pub fn set_experiments(&self, values: Table) {
        *lock(&self.experiments) = values;
    }

    pub fn set_experiment_model_pending(&self, pending: bool) {
        self.experiment_model_pending
            .store(pending, Ordering::Release);
    }

    pub fn set_experiment_variants(
        &self,
        variants: &Map<String, JsonValue>,
        prompt_resolves: PromptResolves,
    ) {
        self.set_experiments(
            ExperimentsLayer::from_variants(variants, prompt_resolves).into_values(),
        );
    }

    #[must_use]
    pub fn with_experiment_variants(
        self,
        variants: &Map<String, JsonValue>,
        prompt_resolves: PromptResolves,
    ) -> Self {
        self.set_experiment_variants(variants, prompt_resolves);
        self
    }

    pub fn set_admin(&self, values: Table) -> Table {
        std::mem::replace(&mut *lock(&self.admin), values)
    }

    #[must_use]
    pub fn with_runtime_overrides(mut self, values: Table) -> Self {
        self.runtime = values;
        self
    }

    #[must_use]
    pub fn with_agent_overlay(mut self, mut values: Table) -> Self {
        for field in AGENT_PROTECTED_FIELDS {
            values.remove(field);
        }
        self.agent = values;
        self
    }

    #[must_use]
    pub fn with_environment(mut self, values: impl IntoIterator<Item = (String, String)>) -> Self {
        self.environment = values.into_iter().collect();
        self
    }

    #[must_use]
    pub fn with_project_trusted(mut self, trusted: bool) -> Self {
        self.project_trusted = trusted;
        self
    }

    #[must_use]
    pub fn scoped_to_working_directory(
        &self,
        working_directory: PathBuf,
        project_trusted: bool,
    ) -> Self {
        let mut scoped = self.clone();
        scoped.paths.working_directory = working_directory;
        scoped.project_trusted = project_trusted;
        scoped.project_file_trust = None;
        scoped
    }

    #[must_use]
    pub fn with_project_file_trust(mut self, trust: Option<bool>) -> Self {
        self.project_file_trust = trust;
        self
    }

    fn project_writable(&self) -> bool {
        self.project_file_trust.unwrap_or(self.project_trusted)
    }

    fn discovered_layer(&self) -> (Table, Option<String>) {
        match self.discovery.as_ref().map(|discovery| discovery()) {
            None => (Table::new(), None),
            Some(Ok(values)) => (values, None),
            Some(Err(reason)) => (
                Table::new(),
                Some(format!("Runtime discovery is unavailable: {reason}")),
            ),
        }
    }

    pub fn load(&self) -> Result<ConfigSnapshot, ConfigError> {
        let _guard = lock(&self.transaction_lock);
        ensure_private_directory(&self.paths.vibe_home)?;
        let _file_guard = ConfigFileLock::acquire(&self.paths.vibe_home)?;
        recover_transaction(&self.paths)?;
        cleanup_orphan_sidecars(&self.paths)?;

        let harness = self.harness_files();
        let user_path = self.paths.user_config();
        let project_path = self.paths.project_config();
        let user_enabled = self.sources.contains(&ConfigSource::User);
        let trusted_project = harness.trusted_project_config();
        let (selected_target, selected_path) = harness
            .config_file()
            .unwrap_or((ConfigTarget::Ephemeral, PathBuf::new()));

        let user_values = if user_enabled {
            read_table_optional(&user_path)?
        } else {
            Table::new()
        };
        let project_values = match &trusted_project {
            Some(trusted) => read_table_optional(trusted)?,
            None => Table::new(),
        };
        let mut target_values = BTreeMap::from([
            (ConfigTarget::User, user_values),
            (ConfigTarget::Project, project_values),
        ]);
        if selected_target == ConfigTarget::Ephemeral {
            target_values.insert(ConfigTarget::Ephemeral, self.ephemeral_document());
        }
        let mut runtime = self.runtime.clone();
        if let Some(ephemeral) = target_values.get(&ConfigTarget::Ephemeral) {
            merge_layer(&mut runtime, ephemeral)?;
        }
        let environment = environment_table(&self.environment)?;
        let (discovered, discovery_failure) = self.discovered_layer();
        let layers = vec![
            ConfigLayer {
                kind: ConfigLayerKind::Defaults,
                values: self.defaults.clone(),
            },
            ConfigLayer {
                kind: ConfigLayerKind::Discovered,
                values: discovered,
            },
            ConfigLayer {
                kind: ConfigLayerKind::Experiments,
                values: lock(&self.experiments).clone(),
            },
            ConfigLayer {
                kind: ConfigLayerKind::UserToml,
                values: target_values
                    .get(&ConfigTarget::User)
                    .cloned()
                    .unwrap_or_default(),
            },
            ConfigLayer {
                kind: ConfigLayerKind::ProjectToml,
                values: target_values
                    .get(&ConfigTarget::Project)
                    .cloned()
                    .unwrap_or_default(),
            },
            ConfigLayer {
                kind: ConfigLayerKind::Environment,
                values: environment,
            },
            ConfigLayer {
                kind: ConfigLayerKind::Runtime,
                values: runtime,
            },
            ConfigLayer {
                kind: ConfigLayerKind::Agent,
                values: self.agent.clone(),
            },
            ConfigLayer {
                kind: ConfigLayerKind::Admin,
                values: lock(&self.admin).clone(),
            },
        ];
        let mut effective = Table::new();
        for layer in &layers {
            merge_layer(&mut effective, &layer.values)?;
        }
        validate_table(&effective)?;
        let mut validation_warnings = lock(&self.migration_warnings).clone();
        validation_warnings.extend(discovery_failure);
        let admin = layers
            .iter()
            .find(|layer| layer.kind == ConfigLayerKind::Admin)
            .map(|layer| layer.values.clone())
            .unwrap_or_default();
        validation_warnings.extend(finalize_effective(
            &mut effective,
            &self.paths.vibe_home,
            &admin,
        )?);
        let prompts_dirs = self.harness_files().prompts_dirs();
        if let Some(prompt_id) = effective
            .get(crate::system_prompt::SYSTEM_PROMPT_SETTING)
            .and_then(toml::Value::as_str)
        {
            crate::system_prompt::load_system_prompt(prompt_id, &prompts_dirs)
                .map_err(ConfigError::SystemPrompt)?;
        }
        if let Some(prompt_id) = effective
            .get(crate::compaction::manager::CompactionPromptResolution::SETTING)
            .and_then(toml::Value::as_str)
        {
            crate::prompt::library::load_prompt(
                prompt_id,
                crate::compaction::manager::CompactionPromptResolution::SETTING,
                &prompts_dirs,
                &[crate::prompt::library::UtilityPrompt::Compact],
            )
            .map_err(|error| ConfigError::CompactionPrompt(Box::new(error)))?;
        }

        let mut fingerprints = BTreeMap::from([
            (
                ConfigTarget::User,
                fingerprint_optional(&self.paths.user_config())?,
            ),
            (ConfigTarget::Project, fingerprint_optional(&project_path)?),
        ]);
        if selected_target == ConfigTarget::Ephemeral {
            fingerprints.insert(
                ConfigTarget::Ephemeral,
                Some(sha256_hex(
                    target_values
                        .get(&ConfigTarget::Ephemeral)
                        .map(Table::to_string)
                        .unwrap_or_default()
                        .as_bytes(),
                )),
            );
        }
        let snapshot = ConfigSnapshot {
            effective,
            selected_target,
            selected_path,
            fingerprints,
            target_values,
            layer_values: layers,
            validation_warnings,
            awaiting_experiment_model: self.experiment_model_pending.load(Ordering::Acquire),
        };
        for observer in lock(&self.observers).iter() {
            observer(&snapshot);
        }
        Ok(snapshot)
    }

    fn ephemeral_document(&self) -> Table {
        lock(&self.ephemeral).clone()
    }

    #[must_use]
    pub fn schema() -> JsonValue {
        registry::json_schema()
    }

    #[must_use]
    pub fn schema_version() -> &'static str {
        registry::schema_version()
    }
}

const fn source_of(target: ConfigTarget) -> Option<ConfigSource> {
    match target {
        ConfigTarget::User => Some(ConfigSource::User),
        ConfigTarget::Project => Some(ConfigSource::Project),
        ConfigTarget::Ephemeral => None,
    }
}
