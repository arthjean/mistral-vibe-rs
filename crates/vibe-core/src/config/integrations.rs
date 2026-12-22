use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use toml::{Table, Value};
use url::Url;

use super::mcp::{self, mcp_server_table, preflight_mcp_add};
use super::{
    ConfigError, ConfigMutation, ConfigSnapshot, ConfigTarget, ConfigWrite, IntegrationPreference,
    JsonPointer, LayeredConfig, patch,
};
use crate::mcp::{McpAuthConfig, McpServerConfig, McpTransportConfig};

pub(super) fn config_array(
    table: &Table,
    collection: IntegrationCollection,
) -> Result<Vec<Value>, ConfigError> {
    match table.get(collection.key()) {
        None => Ok(Vec::new()),
        Some(Value::Array(entries)) => Ok(entries.clone()),
        Some(_) => {
            Err(collection.invalid(&format!("{} must be an array of tables", collection.key())))
        }
    }
}

pub(super) fn config_array_for_target(
    snapshot: &ConfigSnapshot,
    target: ConfigTarget,
    collection: IntegrationCollection,
) -> Result<Vec<Value>, ConfigError> {
    snapshot
        .target_values
        .get(&target)
        .map_or_else(|| Ok(Vec::new()), |table| config_array(table, collection))
}

pub(super) fn required_mcp_string<'a>(table: &'a Table, key: &str) -> Result<&'a str, ConfigError> {
    optional_mcp_string(table, key)?
        .ok_or_else(|| ConfigError::InvalidMcp(format!("MCP server field `{key}` is required")))
}

pub(super) fn optional_mcp_string<'a>(
    table: &'a Table,
    key: &str,
) -> Result<Option<&'a str>, ConfigError> {
    match table.get(key) {
        Some(Value::String(value)) if !value.is_empty() => Ok(Some(value)),
        Some(_) => Err(ConfigError::InvalidMcp(format!(
            "MCP server field `{key}` must be a non-empty string"
        ))),
        None => Ok(None),
    }
}

pub(super) fn optional_mcp_bool(table: &Table, key: &str) -> Result<Option<bool>, ConfigError> {
    match table.get(key) {
        Some(Value::Boolean(value)) => Ok(Some(*value)),
        Some(_) => Err(ConfigError::InvalidMcp(format!(
            "MCP server field `{key}` must be a boolean"
        ))),
        None => Ok(None),
    }
}

pub(super) fn optional_mcp_strings(table: &Table, key: &str) -> Result<Vec<String>, ConfigError> {
    match table.get(key) {
        Some(Value::Array(values)) => values
            .iter()
            .map(|value| {
                value.as_str().map(str::to_owned).ok_or_else(|| {
                    ConfigError::InvalidMcp(format!(
                        "MCP server field `{key}` must contain only strings"
                    ))
                })
            })
            .collect(),
        Some(_) => Err(ConfigError::InvalidMcp(format!(
            "MCP server field `{key}` must be an array"
        ))),
        None => Ok(Vec::new()),
    }
}

pub(super) fn optional_mcp_environment_at(
    table: &Table,
    key: &str,
) -> Result<BTreeMap<String, String>, ConfigError> {
    match table.get(key) {
        Some(Value::Table(values)) => values
            .iter()
            .map(|(name, value)| {
                value
                    .as_str()
                    .map(|value| (name.clone(), value.to_owned()))
                    .ok_or_else(|| {
                        ConfigError::InvalidMcp(format!(
                            "MCP server field `{key}` must contain only strings"
                        ))
                    })
            })
            .collect(),
        Some(_) => Err(ConfigError::InvalidMcp(format!(
            "MCP server field `{key}` must be a table"
        ))),
        None => Ok(BTreeMap::new()),
    }
}

pub(super) fn optional_mcp_timeout(
    table: &Table,
    key: &str,
    default_ms: u64,
) -> Result<u64, ConfigError> {
    let Some(value) = table.get(key) else {
        return Ok(default_ms);
    };
    let seconds = match value {
        Value::Integer(value) => *value as f64,
        Value::Float(value) => *value,
        _ => {
            return Err(ConfigError::InvalidMcp(format!(
                "MCP server field `{key}` must be numeric"
            )));
        }
    };
    let milliseconds = seconds * 1_000.0;
    if !milliseconds.is_finite()
        || !(1.0..=600_000.0).contains(&milliseconds)
        || milliseconds.fract() != 0.0
    {
        return Err(ConfigError::InvalidMcp(format!(
            "MCP server field `{key}` must resolve to 1 through 600000 milliseconds"
        )));
    }
    Ok(milliseconds as u64)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum IntegrationCollection {
    McpServers,
    Connectors,
}

impl IntegrationCollection {
    pub(super) const fn key(self) -> &'static str {
        match self {
            Self::McpServers => "mcp_servers",
            Self::Connectors => "connectors",
        }
    }

    pub(super) fn identity(self, table: &Table) -> Option<&str> {
        match self {
            Self::McpServers => table.get("name"),
            Self::Connectors => table.get("name").or_else(|| table.get("id")),
        }
        .and_then(Value::as_str)
    }

    pub(super) fn identity_key(self, table: &Table) -> Option<String> {
        let identity = self.identity(table)?;
        Some(match self {
            Self::McpServers => mcp::normalize_mcp_server_name(identity),
            Self::Connectors => identity.to_owned(),
        })
    }

    const fn field_label(self) -> &'static str {
        match self {
            Self::McpServers => "MCP server field",
            Self::Connectors => "connector field",
        }
    }

    pub(super) fn preference(self, entry: &Table) -> Result<IntegrationPreference, ConfigError> {
        let label = self.field_label();
        let enabled = match entry.get("disabled") {
            None => true,
            Some(Value::Boolean(disabled)) => !disabled,
            Some(_) => return Err(self.invalid(&format!("{label} `disabled` must be a boolean"))),
        };
        let disabled_tools = match entry.get("disabled_tools") {
            None => BTreeSet::new(),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| {
                    value.as_str().map(str::to_owned).ok_or_else(|| {
                        self.invalid(&format!("{label} `disabled_tools` must contain strings"))
                    })
                })
                .collect::<Result<_, _>>()?,
            Some(_) => {
                return Err(self.invalid(&format!("{label} `disabled_tools` must be an array")));
            }
        };
        Ok(IntegrationPreference {
            enabled,
            disabled_tools,
        })
    }

    pub(super) fn invalid(self, message: &str) -> ConfigError {
        match self {
            Self::McpServers => ConfigError::InvalidMcp(message.to_owned()),
            Self::Connectors => ConfigError::InvalidIntegration(message.to_owned()),
        }
    }
}

impl LayeredConfig {
    pub fn preflight_mcp_add(&self, config: &McpServerConfig) -> Result<(), ConfigError> {
        let snapshot = self.load()?;
        preflight_mcp_add(&snapshot.effective, config)
    }

    pub fn persist_mcp_add(&self, config: &McpServerConfig) -> Result<ConfigSnapshot, ConfigError> {
        let snapshot = self.load()?;
        preflight_mcp_add(&snapshot.effective, config)?;
        let collection = IntegrationCollection::McpServers;
        let target = snapshot.selected_target;
        config_array_for_target(&snapshot, target, collection)?;
        let mutation = patch::resolve_upsert(
            snapshot
                .target_values
                .get(&target)
                .and_then(|values| values.get(collection.key())),
            &JsonPointer::from_segments([collection.key()]),
            "name",
            mcp_server_table(config),
        );
        self.batch_write(&[ConfigWrite {
            target,
            expected_fingerprint: snapshot.fingerprints.get(&target).cloned().flatten(),
            mutations: vec![mutation],
        }])
    }

    pub fn persist_mcp_server(
        &self,
        config: &McpServerConfig,
    ) -> Result<mcp::McpAddition, ConfigError> {
        let snapshot = self.load()?;
        let collection = IntegrationCollection::McpServers;
        let entries = config_array(&snapshot.effective, collection)?;
        let requested = match mcp::decide_mcp_add(&entries, config, &self.paths.working_directory)?
        {
            mcp::McpAddDecision::AlreadyConfigured(server) => {
                return Ok(mcp::McpAddition {
                    server,
                    created: false,
                });
            }
            mcp::McpAddDecision::Append(requested) => requested,
        };
        let target = snapshot.selected_target;
        config_array_for_target(&snapshot, target, collection)?;
        let mutation = patch::resolve_upsert(
            snapshot
                .target_values
                .get(&target)
                .and_then(|values| values.get(collection.key())),
            &JsonPointer::from_segments([collection.key()]),
            "name",
            mcp_server_table(config),
        );
        self.batch_write(&[ConfigWrite {
            target,
            expected_fingerprint: snapshot.fingerprints.get(&target).cloned().flatten(),
            mutations: vec![mutation],
        }])?;
        Ok(mcp::McpAddition {
            server: requested,
            created: true,
        })
    }

    pub fn persist_oauth_mcp_server(
        &self,
        request: &mcp::McpOAuthAddition<'_>,
    ) -> Result<mcp::McpOAuthAdded, ConfigError> {
        let normalized_url =
            mcp::normalize_mcp_server_url_with(request.url, request.allow_insecure_http)?;
        let requested_name = request.name.map(mcp::normalize_mcp_server_name);
        if requested_name.as_deref() == Some("") {
            return Err(ConfigError::InvalidMcp(
                "MCP server name needs at least one letter or digit".to_owned(),
            ));
        }
        let snapshot = self.load()?;
        let active = snapshot.mcp_servers(&self.paths.working_directory)?;
        let key = mcp::mcp_server_url_key(&normalized_url);
        if let Some(existing) = active.iter().find(|server| {
            crate::mcp::transport_url(&server.transport).is_some()
                && mcp::mcp_server_url_key(&server.declared_url()) == key
        }) {
            if !matches!(existing.auth, McpAuthConfig::Oauth(_)) {
                return Err(ConfigError::InvalidMcp(format!(
                    "the MCP server `{}` already uses this URL and authenticates \
                     statically; only OAuth servers can be added here",
                    existing.alias
                )));
            }
            if requested_name
                .as_deref()
                .is_some_and(|requested| requested != existing.alias)
            {
                return Err(ConfigError::InvalidMcp(format!(
                    "the MCP server `{}` already uses this URL",
                    existing.alias
                )));
            }
            let url = existing.declared_url();
            return Ok(mcp::McpOAuthAdded {
                name: existing.alias.clone(),
                url,
                created: false,
            });
        }
        let existing = active
            .iter()
            .map(|server| server.alias.clone())
            .collect::<BTreeSet<_>>();
        let name = mcp::resolve_new_mcp_server_name(
            requested_name.as_deref(),
            &normalized_url,
            &existing,
        )?;
        let url = Url::parse(&normalized_url).map_err(|_| {
            ConfigError::InvalidMcp("MCP server URL must be a valid URL".to_owned())
        })?;
        let transport = if request.legacy_http {
            McpTransportConfig::Http {
                url,
                headers: BTreeMap::new(),
            }
        } else {
            McpTransportConfig::StreamableHttp {
                url,
                headers: BTreeMap::new(),
            }
        };
        let config = McpServerConfig {
            alias: name.clone(),
            transport,
            enabled: true,
            disabled_tools: BTreeSet::new(),
            startup_timeout_ms: crate::mcp::DEFAULT_MCP_STARTUP_TIMEOUT_MS,
            tool_timeout_ms: crate::mcp::DEFAULT_MCP_TOOL_TIMEOUT_MS,
            auth: McpAuthConfig::Oauth(crate::mcp::McpOAuthConfig {
                scopes: request.scopes.to_vec(),
                ..crate::mcp::McpOAuthConfig::default()
            }),
            prompt: None,
            sampling_enabled: true,
            declared: Some(crate::mcp::McpDeclared {
                url: Some(normalized_url.clone()),
                ..crate::mcp::McpDeclared::default()
            }),
        };
        let added = self.persist_mcp_server(&config)?;
        Ok(mcp::McpOAuthAdded {
            name: added.server.alias,
            url: normalized_url,
            created: added.created,
        })
    }

    pub fn persist_mcp_toggle(
        &self,
        name: &str,
        disabled: bool,
        tool_name: Option<&str>,
    ) -> Result<(), ConfigError> {
        let snapshot = self.load()?;
        let collection = IntegrationCollection::McpServers;
        let target = snapshot.selected_target;
        let mut entries = config_array_for_target(&snapshot, target, collection)?;
        let Some(entry) = entries
            .iter_mut()
            .filter_map(Value::as_table_mut)
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
        else {
            return Ok(());
        };
        apply_toggle(entry, disabled, tool_name);
        self.replace_array_cas(
            target,
            snapshot.fingerprints.get(&target).cloned().flatten(),
            collection.key(),
            entries,
        )?;
        Ok(())
    }

    pub fn persist_connector_toggle(
        &self,
        name: &str,
        disabled: bool,
        tool_name: Option<&str>,
    ) -> Result<ConfigSnapshot, ConfigError> {
        let snapshot = self.load()?;
        let collection = IntegrationCollection::Connectors;
        let target = snapshot.selected_target;
        let mut entries = config_array_for_target(&snapshot, target, collection)?;
        let named = |entry: &Table| entry.get("name").and_then(Value::as_str) == Some(name);
        if !entries.iter().filter_map(Value::as_table).any(named) {
            let mut entry = Table::new();
            entry.insert("name".to_owned(), Value::String(name.to_owned()));
            entries.push(Value::Table(entry));
        }
        if let Some(entry) = entries
            .iter_mut()
            .filter_map(Value::as_table_mut)
            .find(|entry| named(entry))
        {
            apply_toggle(entry, disabled, tool_name);
        }
        self.replace_array_cas(
            target,
            snapshot.fingerprints.get(&target).cloned().flatten(),
            collection.key(),
            entries,
        )
    }

    pub fn persist_skill_toggle(
        &self,
        name: &str,
        enabled: bool,
    ) -> Result<ConfigSnapshot, ConfigError> {
        let snapshot = self.load()?;
        let target = snapshot.selected_target;
        let mut names = snapshot
            .target_values
            .get(&target)
            .and_then(|table| table.get("disabled_skills"))
            .and_then(Value::as_array)
            .map(|names| {
                names
                    .iter()
                    .map(|name| {
                        name.as_str()
                            .map_or_else(|| name.to_string(), str::to_owned)
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if enabled {
            names.retain(|existing| existing != name);
        } else if !names.iter().any(|existing| existing == name) {
            names.push(name.to_owned());
        }
        self.replace_array_cas(
            target,
            snapshot.fingerprints.get(&target).cloned().flatten(),
            "disabled_skills",
            names.into_iter().map(Value::String).collect(),
        )
    }

    pub fn persist_mcp_remove(&self, name: &str) -> Result<mcp::McpRemoval, ConfigError> {
        let name = mcp::normalize_mcp_server_name(name);
        if name.is_empty() {
            return Err(ConfigError::InvalidMcp(
                "MCP server name needs at least one letter or digit".to_owned(),
            ));
        }
        let snapshot = self.load()?;
        let collection = IntegrationCollection::McpServers;
        let target = snapshot.selected_target;
        let entries = config_array_for_target(&snapshot, target, collection)?;
        let retained = entries
            .iter()
            .filter(|entry| {
                entry
                    .as_table()
                    .and_then(|entry| collection.identity(entry))
                    .map(mcp::normalize_mcp_server_name)
                    .as_deref()
                    != Some(name.as_str())
            })
            .cloned()
            .collect::<Vec<_>>();
        if retained.len() == entries.len() {
            return Ok(mcp::McpRemoval {
                name,
                removed: false,
            });
        }
        self.replace_array_cas(
            target,
            snapshot.fingerprints.get(&target).cloned().flatten(),
            collection.key(),
            retained,
        )?;
        Ok(mcp::McpRemoval {
            name,
            removed: true,
        })
    }

    #[must_use]
    pub fn persisted_oauth_mcp_server(&self, name: &str, working_directory: &Path) -> Option<Url> {
        let name = mcp::normalize_mcp_server_name(name);
        if name.is_empty() {
            return None;
        }
        let snapshot = self.load().ok()?;
        let collection = IntegrationCollection::McpServers;
        let entries =
            config_array_for_target(&snapshot, snapshot.selected_target, collection).ok()?;
        let entry = entries.iter().find_map(|entry| {
            let entry = entry.as_table()?;
            (collection.identity_key(entry)? == name).then_some(entry)
        })?;
        let server = mcp::decode_mcp_server(entry, working_directory).ok()?;
        matches!(server.auth, McpAuthConfig::Oauth(_))
            .then(|| crate::mcp::transport_url(&server.transport).cloned())
            .flatten()
    }

    pub fn persist_mcp_state(
        &self,
        alias: &str,
        enabled: bool,
        disabled_tools: &BTreeSet<String>,
    ) -> Result<ConfigSnapshot, ConfigError> {
        self.persist_integration_state(
            IntegrationCollection::McpServers,
            alias,
            enabled,
            disabled_tools,
        )
    }

    pub fn persist_mcp_state_cas(
        &self,
        alias: &str,
        enabled: bool,
        disabled_tools: &BTreeSet<String>,
        target: ConfigTarget,
        expected_fingerprint: Option<String>,
    ) -> Result<ConfigSnapshot, ConfigError> {
        self.persist_integration_state_cas(
            IntegrationCollection::McpServers,
            alias,
            enabled,
            disabled_tools,
            target,
            expected_fingerprint,
        )
    }

    fn persist_integration_state(
        &self,
        collection: IntegrationCollection,
        name: &str,
        enabled: bool,
        disabled_tools: &BTreeSet<String>,
    ) -> Result<ConfigSnapshot, ConfigError> {
        let snapshot = self.load()?;
        let target = snapshot.selected_target;
        let expected_fingerprint = snapshot.fingerprints.get(&target).cloned().flatten();
        let entries =
            integration_entries(&snapshot, collection, name, enabled, disabled_tools, target)?;
        self.replace_array_cas(target, expected_fingerprint, collection.key(), entries)
    }

    fn persist_integration_state_cas(
        &self,
        collection: IntegrationCollection,
        name: &str,
        enabled: bool,
        disabled_tools: &BTreeSet<String>,
        target: ConfigTarget,
        expected_fingerprint: Option<String>,
    ) -> Result<ConfigSnapshot, ConfigError> {
        let snapshot = self.load()?;
        let entries =
            integration_entries(&snapshot, collection, name, enabled, disabled_tools, target)?;
        self.replace_array_cas(target, expected_fingerprint, collection.key(), entries)
    }

    fn replace_array_cas(
        &self,
        target: ConfigTarget,
        expected_fingerprint: Option<String>,
        key: &str,
        entries: Vec<Value>,
    ) -> Result<ConfigSnapshot, ConfigError> {
        self.batch_write(&[ConfigWrite {
            target,
            expected_fingerprint,
            mutations: vec![ConfigMutation::set([key], Value::Array(entries))],
        }])
    }
}

fn apply_toggle(entry: &mut Table, disabled: bool, tool_name: Option<&str>) {
    let Some(tool_name) = tool_name else {
        entry.insert("disabled".to_owned(), Value::Boolean(disabled));
        return;
    };
    let mut tools = entry
        .get("disabled_tools")
        .and_then(Value::as_array)
        .map(|tools| {
            tools
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if disabled {
        if !tools.iter().any(|tool| tool == tool_name) {
            tools.push(tool_name.to_owned());
        }
    } else {
        tools.retain(|tool| tool != tool_name);
    }
    entry.insert(
        "disabled_tools".to_owned(),
        Value::Array(tools.into_iter().map(Value::String).collect()),
    );
}

fn integration_entries(
    snapshot: &ConfigSnapshot,
    collection: IntegrationCollection,
    name: &str,
    enabled: bool,
    disabled_tools: &BTreeSet<String>,
    target: ConfigTarget,
) -> Result<Vec<Value>, ConfigError> {
    if collection == IntegrationCollection::McpServers
        && !config_array(&snapshot.effective, collection)?
            .iter()
            .filter_map(Value::as_table)
            .any(|entry| collection.identity_key(entry).as_deref() == Some(name))
    {
        return Err(collection.invalid(&format!("unknown MCP server `{name}`")));
    }
    let mut entries = config_array_for_target(snapshot, target, collection)?;
    let position = entries
        .iter()
        .position(|entry| {
            entry
                .as_table()
                .and_then(|entry| collection.identity_key(entry))
                .as_deref()
                == Some(name)
        })
        .unwrap_or_else(|| {
            let mut entry = Table::new();
            entry.insert("name".to_owned(), Value::String(name.to_owned()));
            entries.push(Value::Table(entry));
            entries.len().saturating_sub(1)
        });
    let entry = entries
        .get_mut(position)
        .and_then(Value::as_table_mut)
        .ok_or_else(|| {
            collection.invalid(&format!("{} entry must be a table", collection.key()))
        })?;
    entry.insert("disabled".to_owned(), Value::Boolean(!enabled));
    entry.insert(
        "disabled_tools".to_owned(),
        Value::Array(disabled_tools.iter().cloned().map(Value::String).collect()),
    );
    Ok(entries)
}
