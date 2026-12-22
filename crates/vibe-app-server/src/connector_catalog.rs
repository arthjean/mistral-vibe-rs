use serde::Serialize;
use serde_json::{Map, Value, json};
use toml::Value as TomlValue;
use vibe_core::config::ConfigSnapshot;
use vibe_core::pycompat::{self, Dumps};
use vibe_core::text::sha256_hex;

mod bootstrap;
mod cache;
mod selection;
mod sources;
mod tools;

use crate::vocabulary::McpSourceStatus;
pub(crate) use bootstrap::{fetch_bootstrap, resolve_catalog};
pub(crate) use cache::{CACHE_FILE, read_cache, write_cache};
pub(crate) use selection::{
    ConnectorSelection, ConnectorSetting, catalog_sources, connector_settings, resolve_selection,
    selections_view, toggled_selection, validate_toggle,
};
use sources::source_status;

const DEFAULT_BASE_URL: &str = "https://api.mistral.ai";
const MAX_PUBLIC_NAME_CHARACTERS: usize = 256;

#[derive(Debug, Clone)]
pub(crate) struct CatalogProvider {
    pub(crate) fingerprint: String,
    pub(crate) base_url: String,
    pub(crate) api_key: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedTool {
    pub(crate) raw_name: String,
    pub(crate) description: Option<String>,
    pub(crate) input_schema: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConnectorAuthAction {
    None,
    Oauth,
    CredentialsSetup,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedConnector {
    pub(crate) raw_id: String,
    pub(crate) alias: String,
    pub(crate) display_name: String,
    pub(crate) ready: bool,
    pub(crate) auth_action: ConnectorAuthAction,
    pub(crate) tools: Vec<ResolvedTool>,
    pub(crate) diagnostics: Vec<String>,
}

impl ResolvedConnector {
    fn diagnostic(&self) -> Option<String> {
        (!self.diagnostics.is_empty()).then(|| self.diagnostics.join("; "))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ResolvedCatalog {
    pub(crate) fingerprint: String,
    pub(crate) revision: String,
    pub(crate) connectors: Vec<ResolvedConnector>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SessionConnectors {
    pub(crate) accepted: Option<(ResolvedCatalog, ConnectorSelection)>,
    pub(crate) route_revision: u64,
    pub(crate) opened: bool,
    pub(crate) registry: bool,
    pub(crate) account: Option<CatalogProvider>,
    pub(crate) pending: Option<(ResolvedCatalog, ConnectorSelection)>,
    pub(crate) load_error: Option<String>,
    pub(crate) announce: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Disposition {
    Memory,
    FreshCache,
    NotLoaded,
}

impl Disposition {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::FreshCache => "fresh_cache",
            Self::NotLoaded => "not_loaded",
        }
    }
}

fn canonical_json(value: &Value) -> String {
    pycompat::dumps(
        value,
        Dumps {
            ensure_ascii: false,
            sort_keys: true,
            separators: Some((",", ":")),
            ..Dumps::DEFAULT
        },
    )
}

pub(crate) fn normalize_connector_alias(name: &str) -> String {
    let normalized = name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || character == '_' || character == '-' {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let trimmed = normalized
        .trim_matches(|character| character == '_' || character == '-')
        .chars()
        .take(MAX_PUBLIC_NAME_CHARACTERS)
        .collect::<String>();
    if trimmed.is_empty() {
        "unnamed".to_owned()
    } else {
        trimmed
    }
}

fn is_mistral(provider: &toml::Table) -> bool {
    provider
        .get("backend")
        .and_then(TomlValue::as_str)
        .unwrap_or("mistral")
        == "mistral"
}

fn mistral_provider(snapshot: &ConfigSnapshot) -> Option<toml::Table> {
    snapshot
        .active_provider()
        .filter(is_mistral)
        .or_else(|| snapshot.entries("providers").into_iter().find(is_mistral))
}

pub(crate) fn connector_api_base(snapshot: &ConfigSnapshot) -> Option<String> {
    mistral_provider(snapshot)?
        .get("api_base")
        .and_then(TomlValue::as_str)
        .map(str::to_owned)
}

pub(crate) fn connectors_enabled(snapshot: &ConfigSnapshot) -> bool {
    snapshot
        .effective
        .get("enable_connectors")
        .and_then(TomlValue::as_bool)
        .unwrap_or(true)
}

pub(crate) fn resolve_provider(
    snapshot: &ConfigSnapshot,
    resolve_key: impl Fn(&str) -> Option<String>,
) -> Option<CatalogProvider> {
    connectors_enabled(snapshot)
        .then(|| mistral_account(snapshot, resolve_key))
        .flatten()
}

pub(crate) fn mistral_account(
    snapshot: &ConfigSnapshot,
    resolve_key: impl Fn(&str) -> Option<String>,
) -> Option<CatalogProvider> {
    let provider = mistral_provider(snapshot)?;
    let variable = provider
        .get("api_key_env_var")
        .and_then(TomlValue::as_str)
        .filter(|variable| !variable.is_empty())
        .unwrap_or("MISTRAL_API_KEY");
    let api_key = resolve_key(variable).filter(|key| !key.is_empty())?;
    let api_base = provider
        .get("api_base")
        .and_then(TomlValue::as_str)
        .unwrap_or_default();
    let base_url = vibe_core::llm::mistral::server_url(api_base)
        .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned())
        .trim_end_matches('/')
        .to_owned();
    Some(CatalogProvider {
        fingerprint: sha256_hex(format!("{base_url}\0{api_key}").as_bytes()),
        base_url,
        api_key,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CatalogError(pub(crate) String);

fn readiness(connector: &ResolvedConnector) -> Value {
    match source_status(true, connector.ready, Some(connector.auth_action)) {
        McpSourceStatus::Connected => json!("ready"),
        status => json!(status),
    }
}

pub(crate) fn catalog_view(catalog: Option<&ResolvedCatalog>, disposition: Disposition) -> Value {
    json!({
        "disposition": disposition.as_str(),
        "catalogRevision": catalog.map(|catalog| catalog.revision.clone()),
        "connectors": catalog.map(|catalog| catalog.connectors.iter().map(|connector| json!({
            "alias": connector.alias,
            "displayName": connector.display_name,
            "readiness": readiness(connector),
            "authAction": connector.auth_action,
            "tools": connector.tools.iter().map(|tool| json!({
                "name": tool.raw_name,
                "description": tool.description,
            })).collect::<Vec<_>>(),
            "diagnostic": connector.diagnostic(),
        })).collect::<Vec<_>>()).unwrap_or_default(),
    })
}

#[cfg(test)]
mod connector_catalog_tests;
