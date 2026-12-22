use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value as JsonValue, json};
use toml::{Table, Value};

use super::integrations::{IntegrationCollection, config_array};
use super::mcp::decode_mcp_server;
use super::{ConfigError, ConfigLayer, ConfigTarget, active_model_alias, registry};
use crate::mcp::McpServerConfig;
use crate::redaction::{is_sensitive_key, redact_table, redact_value};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSnapshot {
    pub effective: Table,
    pub selected_target: ConfigTarget,
    pub selected_path: PathBuf,
    pub fingerprints: BTreeMap<ConfigTarget, Option<String>>,
    pub target_values: BTreeMap<ConfigTarget, Table>,
    pub layer_values: Vec<ConfigLayer>,
    pub validation_warnings: Vec<String>,
    pub awaiting_experiment_model: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IntegrationPreference {
    pub enabled: bool,
    pub disabled_tools: BTreeSet<String>,
}

impl ConfigSnapshot {
    #[must_use]
    pub fn active_model_alias(&self) -> Option<&str> {
        active_model_alias(&self.effective)
    }

    #[must_use]
    pub fn public_view(&self) -> JsonValue {
        json!({
            "config": redact_table(&self.effective),
            "selectedTarget": self.selected_target,
            "selectedPath": self.selected_path,
            "fingerprints": self.fingerprints,
            "targetValues": self.target_values.iter().map(|(target, values)| {
                (target, redact_table(values))
            }).collect::<BTreeMap<_, _>>(),
            "layers": self.layer_values.iter().map(|layer| layer.kind).collect::<Vec<_>>(),
            "layerValues": self.layer_values.iter().map(|layer| json!({
                "layer": layer.kind,
                "values": redact_table(&layer.values),
            })).collect::<Vec<_>>(),
            "validationWarnings": self.validation_warnings,
        })
    }

    #[must_use]
    pub fn public_value(&self, key: &str) -> JsonValue {
        self.effective
            .get(key)
            .map(|value| {
                if is_sensitive_key(key) {
                    JsonValue::String("[redacted]".to_owned())
                } else {
                    redact_value(value)
                }
            })
            .unwrap_or(JsonValue::Null)
    }

    #[must_use]
    pub fn unregistered_keys(&self) -> Vec<&str> {
        self.effective
            .keys()
            .map(String::as_str)
            .filter(|key| registry::field(key).is_none())
            .collect()
    }

    #[must_use]
    pub fn enabled_tools(&self) -> Vec<String> {
        self.string_array("enabled_tools")
    }

    #[must_use]
    pub fn disabled_tools(&self) -> Vec<String> {
        self.string_array("disabled_tools")
    }

    #[must_use]
    pub fn tool_paths(&self) -> Vec<String> {
        self.string_array("tool_paths")
    }

    #[must_use]
    pub fn skill_paths(&self) -> Vec<String> {
        self.string_array("skill_paths")
    }

    #[must_use]
    pub fn enabled_skills(&self) -> Vec<String> {
        self.string_array("enabled_skills")
    }

    #[must_use]
    pub fn disabled_skills(&self) -> Vec<String> {
        self.string_array("disabled_skills")
    }

    #[must_use]
    pub fn registry_skills_enabled(&self) -> bool {
        self.effective
            .get("experimental_enable_registry_skills")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn string_array(&self, key: &str) -> Vec<String> {
        self.effective
            .get(key)
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| entry.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn mcp_servers(
        &self,
        working_directory: &Path,
    ) -> Result<Vec<McpServerConfig>, ConfigError> {
        let Some(value) = self.effective.get("mcp_servers") else {
            return Ok(Vec::new());
        };
        let entries = value.as_array().ok_or_else(|| {
            ConfigError::InvalidMcp("mcp_servers must be an array of tables".to_owned())
        })?;
        let mut aliases = BTreeSet::new();
        let mut servers = Vec::new();
        for entry in entries {
            let table = entry.as_table().ok_or_else(|| {
                ConfigError::InvalidMcp("each mcp_servers entry must be a table".to_owned())
            })?;
            let server = decode_mcp_server(table, working_directory)?;
            if !aliases.insert(server.alias.clone()) {
                return Err(ConfigError::InvalidMcp(
                    "MCP server names must be unique".to_owned(),
                ));
            }
            servers.push(server);
        }
        Ok(servers)
    }

    pub fn mcp_aliases(&self) -> Result<BTreeSet<String>, ConfigError> {
        config_array(&self.effective, IntegrationCollection::McpServers)?
            .into_iter()
            .map(|entry| {
                entry
                    .as_table()
                    .and_then(|entry| IntegrationCollection::McpServers.identity_key(entry))
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| {
                        ConfigError::InvalidMcp(
                            "each effective mcp_servers entry requires a non-empty name".to_owned(),
                        )
                    })
            })
            .collect()
    }
}
