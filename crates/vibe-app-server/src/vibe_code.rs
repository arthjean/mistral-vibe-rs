use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use vibe_core::events::ModelMessage;
use vibe_core::provider::AssistantMessage;
use vibe_core::telemetry::TelemetryRecord;
use vibe_protocol::ProtocolErrorCode;

pub(crate) mod git;
pub(crate) mod http;
mod picker;
mod teleport;

use git::normalize_repo_url;
use http::{Project, ProjectClient};

const DEFAULT_BASE_URL: &str = "https://chat.mistral.ai";

const DEFAULT_API_TIMEOUT_SECONDS: f64 = 720.0;

pub(crate) type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Refusal {
    pub(crate) code: ProtocolErrorCode,
    pub(crate) message: String,
}

impl Refusal {
    pub(crate) fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: ProtocolErrorCode::InvalidParams,
            message: message.into(),
        }
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self {
            code: ProtocolErrorCode::Conflict,
            message: message.into(),
        }
    }

    fn forbidden(message: impl Into<String>) -> Self {
        Self {
            code: ProtocolErrorCode::Forbidden,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SavedLink {
    pub(crate) repo_root: String,
    pub(crate) repo_url: String,
    pub(crate) project_id: String,
    pub(crate) project_name: String,
}

pub(crate) trait Host: Send + Sync + 'static {
    fn require_idle(&self) -> Result<(), Refusal>;
    fn begin_teleport(&self, operation_id: &str) -> Result<(), Refusal>;
    fn finish_teleport(&self, operation_id: &str);
    fn config(&self) -> toml::Table;
    fn cwd(&self) -> PathBuf;
    fn session_id(&self) -> String;
    fn messages(&self) -> Vec<ModelMessage>;
    fn read_account(&self) -> HostFuture<'_, Value>;
    fn credential(&self, variable: &str) -> Option<String>;
    fn summarize(
        &self,
        messages: Vec<ModelMessage>,
    ) -> HostFuture<'_, Result<AssistantMessage, String>>;
    fn record(&self, record: &TelemetryRecord);
    fn notify(&self, event: Value);
    fn launch(&self) -> (String, Option<String>);
    fn saved_link(&self, repo_root: &str) -> Option<SavedLink>;
    fn save_link(&self, link: &SavedLink) -> Result<(), String>;
    fn delete_link(&self, repo_root: &str);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    Configure,
    Teleport,
}

impl Purpose {
    pub(crate) fn parse(value: Option<&str>) -> Self {
        match value {
            Some("teleport") => Self::Teleport,
            _ => Self::Configure,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Service {
    base_url: String,
    api_key: String,
    timeout: Duration,
}

impl Service {
    pub(crate) fn from_config(
        config: &toml::Table,
        credential: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        let api_key = configured_api_key(config, credential)?;
        let timeout = config
            .get("api_timeout")
            .and_then(|value| {
                value
                    .as_float()
                    .or_else(|| value.as_integer().map(|value| value as f64))
            })
            .filter(|seconds| *seconds > 0.0)
            .unwrap_or(DEFAULT_API_TIMEOUT_SECONDS);
        Some(Self {
            base_url: config_text(config, "vibe_code_sessions_base_url", DEFAULT_BASE_URL),
            api_key,
            timeout: Duration::from_secs_f64(timeout),
        })
    }

    pub(crate) fn client(&self) -> Result<ProjectClient, String> {
        ProjectClient::new(&self.base_url, &self.api_key, self.timeout)
    }

    pub(crate) async fn page(&self, cursor: Option<&str>) -> Result<http::Page, String> {
        self.client()?.list(cursor).await
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StartParams {
    pub(crate) picker_id: String,
    pub(crate) operation_id: String,
    pub(crate) prompt: Option<String>,
    pub(crate) project_id: String,
}

#[derive(Default)]
pub(crate) struct VibeCodeController {
    picker: tokio::sync::Mutex<Option<picker::Picker>>,
    runs: Arc<Mutex<teleport::Runs>>,
}

impl std::fmt::Debug for VibeCodeController {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("VibeCodeController")
    }
}

type Answer = Result<Value, Refusal>;

fn configured_api_key(
    config: &toml::Table,
    credential: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let provider = vibe_core::telemetry::mistral_provider(config)?;
    credential(provider.get("api_key_env_var")?.as_str()?)
}

fn config_text(config: &toml::Table, key: &str, default: &str) -> String {
    config
        .get(key)
        .and_then(toml::Value::as_str)
        .unwrap_or(default)
        .to_owned()
}

fn message_count(messages: &[ModelMessage]) -> u64 {
    let system = usize::from(matches!(
        messages.first(),
        Some(ModelMessage::System { .. })
    ));
    messages.len().saturating_sub(system) as u64
}

pub(crate) fn is_project_linked_to_repo(project: &Project, repo_url: &str) -> bool {
    let current = normalize_repo_url(repo_url);
    project
        .repositories
        .iter()
        .any(|repository| normalize_repo_url(&repository.repo_url) == current)
}
