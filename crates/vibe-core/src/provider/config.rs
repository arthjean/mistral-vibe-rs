use std::collections::BTreeMap;
use std::time::Duration;

use toml::{Table, Value};

use crate::matching::NameFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    Mistral,
    Generic,
}

impl BackendKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mistral => "mistral",
            Self::Generic => "generic",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderConfig {
    pub name: String,
    pub api_base: String,
    pub api_key_env_var: String,
    pub api_style: String,
    pub backend: BackendKind,
    pub reasoning_field_name: String,
    pub emits_finish_reason: bool,
    pub project_id: String,
    pub region: String,
    pub extra_headers: BTreeMap<String, String>,
}

impl ProviderConfig {
    #[must_use]
    pub fn new(name: impl Into<String>, api_base: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            api_base: api_base.into(),
            api_key_env_var: String::new(),
            api_style: "openai".to_owned(),
            backend: BackendKind::Generic,
            reasoning_field_name: "reasoning_content".to_owned(),
            emits_finish_reason: true,
            project_id: String::new(),
            region: String::new(),
            extra_headers: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn for_style(style: &str, api_base: &str, api_key_env_var: &str) -> Option<Self> {
        let mut provider = Self::new(style, api_base);
        provider.api_key_env_var = api_key_env_var.to_owned();
        match style {
            "mistral" => provider.backend = BackendKind::Mistral,
            "openai" | "reasoning" | "anthropic" | "openai-responses" | "vertex-anthropic" => {
                provider.api_style = style.to_owned();
            }
            _ => return None,
        }
        Some(provider)
    }

    #[must_use]
    pub fn from_table(table: &Table) -> Option<Self> {
        let name = table.get("name")?.as_str()?.to_owned();
        let api_base = table.get("api_base")?.as_str()?.to_owned();
        let mut provider = Self::new(name, api_base);
        if let Some(value) = string(table, "api_key_env_var") {
            provider.api_key_env_var = value;
        }
        if let Some(value) = string(table, "api_style") {
            provider.api_style = value;
        }
        if let Some(value) = string(table, "backend") {
            provider.backend = if value == "mistral" {
                BackendKind::Mistral
            } else {
                BackendKind::Generic
            };
        }
        if let Some(value) = string(table, "reasoning_field_name") {
            provider.reasoning_field_name = value;
        }
        if let Some(value) = table.get("emits_finish_reason").and_then(Value::as_bool) {
            provider.emits_finish_reason = value;
        }
        if let Some(value) = string(table, "project_id") {
            provider.project_id = value;
        }
        if let Some(value) = string(table, "region") {
            provider.region = value;
        }
        if let Some(headers) = table.get("extra_headers").and_then(Value::as_table) {
            provider.extra_headers = headers
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
                .collect();
        }
        Some(provider)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThinkingLevel {
    #[default]
    Off,
    Low,
    Medium,
    High,
    Max,
}

impl ThinkingLevel {
    pub const ALL: [Self; 5] = [Self::Off, Self::Low, Self::Medium, Self::High, Self::Max];

    pub const NAMES: [&'static str; 5] = {
        let mut names = [""; 5];
        let mut index = 0;
        while index < names.len() {
            names[index] = Self::ALL[index].as_str();
            index += 1;
        }
        names
    };

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.as_str() == value)
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelConfig {
    pub name: String,
    pub provider: String,
    pub alias: String,
    pub temperature: f64,
    pub thinking: ThinkingLevel,
    pub supports_images: bool,
}

impl ModelConfig {
    #[must_use]
    pub fn new(name: impl Into<String>, provider: impl Into<String>) -> Self {
        let name = name.into();
        Self {
            alias: name.clone(),
            name,
            provider: provider.into(),
            temperature: 0.2,
            thinking: ThinkingLevel::Off,
            supports_images: false,
        }
    }

    #[must_use]
    pub fn from_table(table: &Table, fallback_alias: Option<&str>) -> Option<Self> {
        let name = table.get("name")?.as_str()?.to_owned();
        let provider = table.get("provider")?.as_str()?.to_owned();
        let mut model = Self::new(name, provider);
        if let Some(alias) = string(table, "alias").or_else(|| fallback_alias.map(str::to_owned)) {
            model.alias = alias;
        }
        if let Some(value) = table.get("temperature").and_then(float) {
            model.temperature = value;
        }
        if let Some(level) = table
            .get("thinking")
            .and_then(Value::as_str)
            .and_then(ThinkingLevel::parse)
        {
            model.thinking = level;
        }
        if let Some(value) = table.get("supports_images").and_then(Value::as_bool) {
            model.supports_images = value;
        }
        Some(model)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ApiSettings {
    pub timeout: Duration,
    pub retry_max_elapsed_time: Duration,
    pub connect_timeout: Duration,
    pub write_timeout: Duration,
    pub pool_timeout: Duration,
}

impl Default for ApiSettings {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(720),
            retry_max_elapsed_time: Duration::from_secs(300),
            connect_timeout: Duration::from_secs(10),
            write_timeout: Duration::from_secs(30),
            pool_timeout: Duration::from_secs(10),
        }
    }
}

impl ApiSettings {
    #[must_use]
    pub fn from_table(table: &Table) -> Self {
        let defaults = Self::default();
        let read = |key: &str, fallback: Duration| {
            table
                .get(key)
                .and_then(float)
                .filter(|value| value.is_finite() && *value >= 0.0)
                .map_or(fallback, Duration::from_secs_f64)
        };
        Self {
            timeout: read("api_timeout", defaults.timeout),
            retry_max_elapsed_time: read(
                "api_retry_max_elapsed_time",
                defaults.retry_max_elapsed_time,
            ),
            connect_timeout: read("api_connect_timeout", defaults.connect_timeout),
            write_timeout: read("api_write_timeout", defaults.write_timeout),
            pool_timeout: read("api_pool_timeout", defaults.pool_timeout),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtilityFeature {
    Title,
    SmartApprove,
}

impl UtilityFeature {
    pub const ALL: [Self; 2] = [Self::Title, Self::SmartApprove];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::SmartApprove => "smart_approve",
        }
    }
}

pub const ACTIVE_MODEL_SELECTOR: &str = "active";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UtilityModels {
    pub title: String,
    pub smart_approve: String,
}

impl UtilityModels {
    #[must_use]
    pub fn from_table(table: Option<&Table>) -> Self {
        let read = |key: &str| {
            table
                .and_then(|table| string(table, key))
                .unwrap_or_default()
        };
        Self {
            title: read(UtilityFeature::Title.key()),
            smart_approve: read(UtilityFeature::SmartApprove.key()),
        }
    }

    #[must_use]
    pub fn alias_for(&self, feature: UtilityFeature) -> &str {
        match feature {
            UtilityFeature::Title => self.title.trim(),
            UtilityFeature::SmartApprove => self.smart_approve.trim(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ModelRouting {
    pub providers: Vec<ProviderConfig>,
    pub models: Vec<ModelConfig>,
    pub active_alias: Option<String>,
    pub allowed_models: Vec<String>,
    pub api: ApiSettings,
    pub utility_models: UtilityModels,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RoutingError {
    #[error("Active model '{0}' not found in configuration.")]
    UnknownModel(String),
    #[error("Provider '{provider}' for model '{model}' not found in configuration.")]
    UnknownProvider { provider: String, model: String },
}

impl ModelRouting {
    #[must_use]
    pub fn from_effective(effective: &Table, active_alias: Option<&str>) -> Self {
        let providers = effective
            .get("providers")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(Value::as_table)
                    .filter_map(ProviderConfig::from_table)
                    .collect()
            })
            .unwrap_or_default();
        let models = match effective.get("models") {
            Some(Value::Table(models)) => models
                .iter()
                .filter_map(|(alias, entry)| {
                    ModelConfig::from_table(entry.as_table()?, Some(alias))
                })
                .collect(),
            Some(Value::Array(models)) => models
                .iter()
                .filter_map(Value::as_table)
                .filter_map(|entry| ModelConfig::from_table(entry, None))
                .collect(),
            _ => Vec::new(),
        };
        let allowed_models = effective
            .get("allowed_models")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            providers,
            models,
            active_alias: active_alias.map(str::to_owned),
            allowed_models,
            api: ApiSettings::from_table(effective),
            utility_models: UtilityModels::from_table(
                effective.get("utility_models").and_then(Value::as_table),
            ),
        }
    }

    #[must_use]
    pub fn available_models(&self) -> Vec<&ModelConfig> {
        if self.allowed_models.is_empty() {
            return self.models.iter().collect();
        }
        let filter = NameFilter::new(&self.allowed_models);
        let allowed: Vec<&ModelConfig> = self
            .models
            .iter()
            .filter(|model| filter.matches(&model.name))
            .collect();
        if allowed.is_empty() {
            self.models.iter().collect()
        } else {
            allowed
        }
    }

    pub fn utility_model(
        &self,
        feature: UtilityFeature,
    ) -> Result<Option<ModelConfig>, RoutingError> {
        let alias = self.utility_models.alias_for(feature);
        if alias.is_empty() {
            return Ok(None);
        }
        if let Some(model) = self
            .available_models()
            .into_iter()
            .find(|model| model.alias == alias)
        {
            return Ok(Some(model.clone()));
        }
        if alias == ACTIVE_MODEL_SELECTOR && !self.models.iter().any(|model| model.alias == alias) {
            return self.model(None).map(Some);
        }
        Ok(None)
    }

    pub fn model(&self, requested: Option<&str>) -> Result<ModelConfig, RoutingError> {
        let wanted = requested
            .or(self.active_alias.as_deref())
            .unwrap_or_default();
        self.models
            .iter()
            .find(|model| model.alias == wanted)
            .or_else(|| self.models.iter().find(|model| model.name == wanted))
            .cloned()
            .ok_or_else(|| RoutingError::UnknownModel(wanted.to_owned()))
    }

    pub fn provider_for(&self, model: &ModelConfig) -> Result<ProviderConfig, RoutingError> {
        self.providers
            .iter()
            .find(|provider| provider.name == model.provider)
            .cloned()
            .ok_or_else(|| RoutingError::UnknownProvider {
                provider: model.provider.clone(),
                model: model.name.clone(),
            })
    }

    #[must_use]
    pub fn mistral_provider(&self) -> Option<ProviderConfig> {
        if let Ok(active) = self.model(None)
            && let Ok(provider) = self.provider_for(&active)
            && provider.backend == BackendKind::Mistral
        {
            return Some(provider);
        }
        self.providers
            .iter()
            .find(|provider| provider.backend == BackendKind::Mistral)
            .cloned()
    }

    #[must_use]
    pub fn launch_provider(
        &self,
        style: &str,
        api_base: &str,
        api_key_env_var: &str,
    ) -> Option<ProviderConfig> {
        let mut provider = ProviderConfig::for_style(style, api_base, api_key_env_var)?;
        let configured = self
            .model(None)
            .ok()
            .and_then(|model| self.provider_for(&model).ok())
            .filter(|entry| {
                entry.backend == provider.backend
                    && (entry.backend == BackendKind::Mistral
                        || entry.api_style == provider.api_style)
            });
        if let Some(entry) = configured {
            provider.name = entry.name;
            provider.extra_headers = entry.extra_headers;
            provider.emits_finish_reason = entry.emits_finish_reason;
            provider.reasoning_field_name = entry.reasoning_field_name;
            provider.project_id = entry.project_id;
            provider.region = entry.region;
        }
        Some(provider)
    }
}

fn string(table: &Table, key: &str) -> Option<String> {
    table.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn float(value: &Value) -> Option<f64> {
    match value {
        Value::Float(value) => Some(*value),
        #[allow(clippy::cast_precision_loss)]
        Value::Integer(value) => Some(*value as f64),
        _ => None,
    }
}
