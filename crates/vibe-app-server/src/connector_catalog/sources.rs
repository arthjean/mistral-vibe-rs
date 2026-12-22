use serde_json::{Value, json};

use super::{
    ConnectorAuthAction, ConnectorSelection, ConnectorSetting, ResolvedCatalog, ResolvedConnector,
    SessionConnectors,
};
use crate::vocabulary::{McpSourceKind, McpSourceStatus};

pub(super) fn source_status(
    enabled: bool,
    connected: bool,
    held_by: Option<ConnectorAuthAction>,
) -> McpSourceStatus {
    if !enabled {
        McpSourceStatus::Disabled
    } else if connected {
        McpSourceStatus::Connected
    } else {
        match held_by {
            Some(ConnectorAuthAction::Oauth) => McpSourceStatus::NeedsAuth,
            Some(ConnectorAuthAction::CredentialsSetup) => McpSourceStatus::NeedsSetup,
            _ => McpSourceStatus::Unavailable,
        }
    }
}

fn legacy_status(connector: &ResolvedConnector, selection: &ConnectorSelection) -> McpSourceStatus {
    source_status(
        selection.source_enabled(&connector.alias),
        connector.ready
            && connector.auth_action != ConnectorAuthAction::Unknown
            && !connector.tools.is_empty(),
        (!connector.ready).then_some(connector.auth_action),
    )
}

impl SessionConnectors {
    fn route_revision_text(&self) -> String {
        format!("legacy-connector-routes:{}", self.route_revision)
    }

    pub(crate) fn view(&self) -> Value {
        let Some((catalog, selection)) = &self.accepted else {
            return json!({
                "acceptedCatalogRevision": "",
                "acceptedSelectionRevision": "",
                "routeRevision": self.route_revision_text(),
                "sources": [],
            });
        };
        let sources = catalog
            .connectors
            .iter()
            .map(|connector| {
                json!({
                    "alias": connector.alias,
                    "displayName": connector.display_name,
                    "status": legacy_status(connector, selection),
                    "tools": connector.tools.iter().map(|tool| json!({
                        "name": tool.raw_name,
                        "description": tool.description,
                        "enabled": selection.tool_enabled(&connector.alias, &tool.raw_name),
                    })).collect::<Vec<_>>(),
                    "error": connector.diagnostic(),
                })
            })
            .collect::<Vec<_>>();
        json!({
            "acceptedCatalogRevision": catalog.revision,
            "acceptedSelectionRevision": selection.revision,
            "routeRevision": self.route_revision_text(),
            "sources": sources,
        })
    }

    pub(crate) fn source(&self, alias: &str) -> Option<(&ResolvedConnector, McpSourceStatus)> {
        let (catalog, selection) = self.accepted.as_ref()?;
        let connector = catalog
            .connectors
            .iter()
            .find(|connector| connector.alias == alias)?;
        Some((connector, legacy_status(connector, selection)))
    }

    pub(crate) fn runtime_counts(&self) -> Value {
        let mut counts = self.counts();
        if !self.registry {
            counts["total"] = Value::Null;
        }
        counts
    }

    pub(crate) fn counts(&self) -> Value {
        let (connected, total) = self
            .accepted
            .as_ref()
            .map_or((0, 0), |(catalog, selection)| {
                (
                    catalog
                        .connectors
                        .iter()
                        .filter(|connector| {
                            legacy_status(connector, selection) == McpSourceStatus::Connected
                        })
                        .count(),
                    catalog.connectors.len(),
                )
            });
        json!({"connected": connected, "total": total})
    }

    pub(crate) fn unified_sources(&self) -> (Vec<Value>, Value) {
        let Some((catalog, selection)) = &self.accepted else {
            return (Vec::new(), json!({"connected": 0, "total": 0}));
        };
        let mut connectors = catalog.connectors.iter().collect::<Vec<_>>();
        connectors
            .sort_by(|left, right| (&left.alias, &left.raw_id).cmp(&(&right.alias, &right.raw_id)));
        let mut rows = Vec::with_capacity(connectors.len());
        let mut connected = 0;
        for connector in connectors {
            let status = source_status(
                selection.source_enabled(&connector.alias),
                connector.ready,
                Some(connector.auth_action),
            );
            connected += usize::from(status == McpSourceStatus::Connected);
            let mut tools = connector.tools.iter().collect::<Vec<_>>();
            tools.sort_by(|left, right| left.raw_name.cmp(&right.raw_name));
            let tools = tools
                .into_iter()
                .map(|tool| {
                    json!({
                        "name": tool.raw_name,
                        "description": tool
                            .description
                            .clone()
                            .filter(|description| !description.is_empty())
                            .unwrap_or_else(|| format!("Connector tool {}.", tool.raw_name)),
                        "enabled": status == McpSourceStatus::Connected
                            && selection.tool_enabled(&connector.alias, &tool.raw_name),
                    })
                })
                .collect::<Vec<_>>();
            rows.push(json!({
                "name": connector.alias,
                "displayName": connector.display_name,
                "kind": McpSourceKind::Connector,
                "transport": "connector",
                "status": status,
                "tools": tools,
                "error": connector.diagnostic(),
                "pluginName": null,
            }));
        }
        let total = rows.len();
        (rows, json!({"connected": connected, "total": total}))
    }

    pub(crate) fn mcp_sources(&self, settings: &[ConnectorSetting]) -> Vec<Value> {
        let empty = Vec::new();
        let (connectors, selection) = self
            .accepted
            .as_ref()
            .map_or((&empty, None), |(catalog, selection)| {
                (&catalog.connectors, Some(selection))
            });
        let mut names = settings
            .iter()
            .map(|setting| setting.alias.as_str())
            .chain(connectors.iter().map(|connector| connector.alias.as_str()))
            .collect::<Vec<_>>();
        names.sort_unstable();
        names.dedup();
        names
            .into_iter()
            .map(|name| {
                let setting = settings.iter().find(|setting| setting.alias == name);
                let connector = connectors.iter().find(|connector| connector.alias == name);
                let connected = connector
                    .is_some_and(|connector| connector.ready && !connector.tools.is_empty());
                let status = source_status(
                    setting.is_some_and(|setting| !setting.disabled),
                    connected,
                    connector.map(|connector| connector.auth_action),
                );
                let mut tools = connector
                    .map(|connector| connector.tools.iter().collect::<Vec<_>>())
                    .unwrap_or_default();
                tools.sort_by(|left, right| left.raw_name.cmp(&right.raw_name));
                let tools = tools
                    .into_iter()
                    .map(|tool| {
                        let (description, enabled) = if connected {
                            let description = tool
                                .description
                                .clone()
                                .unwrap_or_else(|| format!("Connector tool '{}'", tool.raw_name));
                            let first = description
                                .split('\n')
                                .next()
                                .unwrap_or_default()
                                .trim()
                                .to_owned();
                            let enabled = selection
                                .is_some_and(|selection| selection.tool_enabled(name, &tool.raw_name));
                            (first, enabled)
                        } else {
                            (tool.description.clone().unwrap_or_default(), false)
                        };
                        json!({"name": tool.raw_name, "description": description, "enabled": enabled})
                    })
                    .collect::<Vec<_>>();
                json!({
                    "name": name,
                    "displayName": name,
                    "kind": McpSourceKind::Connector,
                    "transport": "connector",
                    "status": status,
                    "tools": tools,
                    "error": connector.and_then(|connector| connector.diagnostic()),
                    "pluginName": null,
                })
            })
            .collect()
    }

    pub(crate) fn accept(
        &mut self,
        catalog: ResolvedCatalog,
        selection: ConnectorSelection,
    ) -> Value {
        self.accepted = Some((catalog, selection));
        self.load_error = None;
        self.route_revision = self.route_revision.saturating_add(1);
        self.view()
    }
}
