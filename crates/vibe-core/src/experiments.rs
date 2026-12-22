use std::time::Duration;

use serde_json::{Map, Value};

mod cache;
mod client;
mod manager;
mod models;
mod session;

pub use cache::{EVAL_CACHE_FILE_NAME, EVAL_CACHE_TTL, EvalCache};
pub use client::{EvalPayload, RemoteEvalClient};
pub use manager::{BUCKETING_KEY_LENGTH, ExperimentManager, hash_api_key};
pub use models::{
    EvalResponse, ExperimentAttributes, FeatureDefinition, FeatureRule, TrackData,
    TrackedExperiment, TrackedExperimentResult,
};
pub use session::{
    CredentialSource, EXPERIMENT_IDENTITY_TIMEOUT, ExperimentStateSink, PlanSources,
    build_attributes, hydrate_experiments_from_session, initialize_experiments,
    resolve_plan_attributes,
};

#[cfg(test)]
pub mod recorder;

#[cfg(test)]
mod cache_tests;
#[cfg(test)]
mod client_tests;
#[cfg(test)]
mod experiments_tests;
#[cfg(test)]
mod manager_tests;
#[cfg(test)]
mod models_tests;
#[cfg(test)]
mod session_tests;

pub const EVAL_PATH_TEMPLATE: &str = "/api/eval/{client_key}";

pub const EVAL_REQUEST_TIMEOUT_SECONDS: f64 = 5.0;

pub const EVAL_REQUEST_TIMEOUT: Duration = Duration::from_millis(5_000);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExperimentSurface {
    Legacy,
    Unified,
}

impl ExperimentSurface {
    pub const ALL: [Self; 2] = [Self::Legacy, Self::Unified];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Unified => "unified",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ExperimentName {
    SystemPrompt,
    ManagedShellTools,
    CliModelRouting,
    SmartApprove,
    SmartApproveDefault,
    CliExtraModels,
    RegistrySkills,
    UnifiedHarnessRollout,
    RustTuiRollout,
}

impl ExperimentName {
    pub const ALL: [Self; 9] = [
        Self::SystemPrompt,
        Self::ManagedShellTools,
        Self::CliModelRouting,
        Self::SmartApprove,
        Self::SmartApproveDefault,
        Self::CliExtraModels,
        Self::RegistrySkills,
        Self::UnifiedHarnessRollout,
        Self::RustTuiRollout,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::SystemPrompt => "vibe_cli_system_prompt",
            Self::ManagedShellTools => "vibe_cli_managed_shell_tools",
            Self::CliModelRouting => "vibe_cli_default_routing_model",
            Self::SmartApprove => "vibe_cli_smart_approve",
            Self::SmartApproveDefault => "vibe_cli_smart_approve_default",
            Self::CliExtraModels => "vibe_cli_extra_models",
            Self::RegistrySkills => "vibe_cli_registry_skills",
            Self::UnifiedHarnessRollout => "vibe_cli_unified_harness_rollout",
            Self::RustTuiRollout => "vibe_cli_rust_tui_rollout",
        }
    }

    #[must_use]
    pub fn default_variant(self) -> Value {
        match self {
            Self::SystemPrompt => Value::String("cli".to_owned()),
            Self::RustTuiRollout => Value::String("python".to_owned()),
            Self::ManagedShellTools | Self::UnifiedHarnessRollout => {
                Value::String("legacy".to_owned())
            }
            Self::CliModelRouting | Self::CliExtraModels => Value::Object(Map::new()),
            Self::SmartApprove | Self::SmartApproveDefault | Self::RegistrySkills => {
                Value::Bool(false)
            }
        }
    }

    #[must_use]
    pub const fn surfaces(self) -> &'static [ExperimentSurface] {
        match self {
            Self::ManagedShellTools => &[ExperimentSurface::Legacy],
            Self::SmartApprove | Self::SmartApproveDefault => &[ExperimentSurface::Unified],
            Self::UnifiedHarnessRollout => &[],
            Self::SystemPrompt
            | Self::CliModelRouting
            | Self::CliExtraModels
            | Self::RegistrySkills
            | Self::RustTuiRollout => &ExperimentSurface::ALL,
        }
    }

    #[must_use]
    pub fn is_exposure_eligible(self, surface: ExperimentSurface) -> bool {
        self.surfaces().contains(&surface)
    }

    #[must_use]
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|name| name.key() == key)
    }
}

#[must_use]
pub fn build_eval_url(api_host: &str, client_key: &str) -> Option<String> {
    let api_host = api_host.trim().trim_end_matches('/');
    let client_key = client_key.trim();
    if api_host.is_empty() || client_key.is_empty() {
        return None;
    }
    Some(format!(
        "{api_host}{}",
        EVAL_PATH_TEMPLATE.replace("{client_key}", client_key)
    ))
}
