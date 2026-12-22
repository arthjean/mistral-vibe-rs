use secrecy::SecretString;
use toml::Table;
use url::Url;

use super::{TELEMETRY_DEFAULT_BASE_URL, TELEMETRY_PATH, VERSION};
use crate::llm::mistral::server_url;

const MISTRAL_BACKEND: &str = "mistral";
const USER_AGENT_PRODUCT: &str = "Mistral-Vibe";
const USER_AGENT_MISTRAL_PREFIX: &str = "mistral-client-python/";
#[must_use]
pub fn telemetry_user_agent(backend: Option<&str>) -> String {
    let agent = format!("{USER_AGENT_PRODUCT}/{VERSION}");
    if backend == Some(MISTRAL_BACKEND) {
        return format!("{USER_AGENT_MISTRAL_PREFIX}{agent}");
    }
    agent
}

#[must_use]
pub fn telemetry_endpoint(api_base: &str) -> Option<Url> {
    let base = server_url(api_base).unwrap_or_else(|| TELEMETRY_DEFAULT_BASE_URL.to_owned());
    let endpoint = Url::parse(base.trim_end_matches('/'))
        .ok()?
        .join(TELEMETRY_PATH)
        .ok()?;
    if !crate::text::is_secure_transport(&endpoint)
        || endpoint.host_str().is_none()
        || endpoint.username() != ""
        || endpoint.password().is_some()
    {
        return None;
    }
    Some(endpoint)
}

#[must_use]
pub fn mistral_provider(effective: &Table) -> Option<Table> {
    let providers = provider_entries(effective);
    if let Some(active) = active_provider(effective, &providers)
        && is_mistral(&active)
    {
        return Some(active);
    }
    providers.into_iter().find(is_mistral)
}

fn provider_entries(effective: &Table) -> Vec<Table> {
    effective
        .get("providers")
        .and_then(toml::Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(toml::Value::as_table)
                .cloned()
                .collect()
        })
        .unwrap_or_default()
}

fn active_provider(effective: &Table, providers: &[Table]) -> Option<Table> {
    let alias = crate::config::active_model_alias(effective)?;
    let model = match effective.get("models") {
        Some(toml::Value::Table(models)) => models.get(alias)?.as_table()?.clone(),
        Some(toml::Value::Array(models)) => models
            .iter()
            .filter_map(toml::Value::as_table)
            .find(|entry| {
                ["alias", "name"]
                    .into_iter()
                    .any(|key| entry.get(key).and_then(toml::Value::as_str) == Some(alias))
            })?
            .clone(),
        _ => return None,
    };
    let provider = model.get("provider")?.as_str()?;
    providers
        .iter()
        .find(|entry| entry.get("name").and_then(toml::Value::as_str) == Some(provider))
        .cloned()
}

#[must_use]
pub fn is_active_model_mistral(effective: &Table) -> bool {
    active_provider(effective, &provider_entries(effective))
        .is_some_and(|provider| is_mistral(&provider))
}

fn is_mistral(provider: &Table) -> bool {
    provider.get("backend").and_then(toml::Value::as_str) == Some(MISTRAL_BACKEND)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TelemetryTarget {
    pub endpoint: Url,
    pub user_agent: String,
    pub credential_variable: String,
}

impl TelemetryTarget {
    #[must_use]
    pub fn resolve(effective: &Table) -> Option<Self> {
        let provider = mistral_provider(effective)?;
        let endpoint = telemetry_endpoint(
            provider
                .get("api_base")
                .and_then(toml::Value::as_str)
                .unwrap_or_default(),
        )?;
        let variable = provider
            .get("api_key_env_var")
            .and_then(toml::Value::as_str)
            .unwrap_or_default();
        if variable.is_empty() {
            return None;
        }
        Some(Self {
            endpoint,
            user_agent: telemetry_user_agent(provider.get("backend").and_then(toml::Value::as_str)),
            credential_variable: variable.to_owned(),
        })
    }
}

pub struct TelemetryConfig {
    pub(super) enabled: bool,
    pub(super) target: Option<TelemetryTarget>,
    pub(super) credential: Option<SecretString>,
}

impl TelemetryConfig {
    #[must_use]
    pub fn resolve(effective: &Table, credentials: &dyn Fn(&str) -> Option<String>) -> Self {
        let enabled = effective
            .get("enable_telemetry")
            .and_then(toml::Value::as_bool)
            .unwrap_or(true);
        let target = TelemetryTarget::resolve(effective);
        let credential = target
            .as_ref()
            .and_then(|target| credentials(&target.credential_variable))
            .filter(|value| !value.is_empty())
            .map(SecretString::from);
        Self {
            enabled,
            target,
            credential,
        }
    }

    #[must_use]
    pub const fn disabled() -> Self {
        Self {
            enabled: false,
            target: None,
            credential: None,
        }
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.enabled && self.credential.is_some() && self.target.is_some()
    }

    #[must_use]
    pub fn target(&self) -> Option<&TelemetryTarget> {
        self.target.as_ref()
    }
}
