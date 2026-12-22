use std::collections::BTreeSet;

use crate::tools::{ToolAvailability, ToolRegistry, ToolSource};

const MAX_CONNECTOR_ALIAS: usize = 256;

#[must_use]
pub(crate) fn normalize_alias(value: &str) -> String {
    let normalized = value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let trimmed = normalized
        .trim_matches(|character| matches!(character, '_' | '-'))
        .chars()
        .take(MAX_CONNECTOR_ALIAS)
        .collect::<String>();
    if trimmed.is_empty() {
        "unnamed".to_owned()
    } else {
        trimmed
    }
}

#[must_use]
pub(crate) fn sanitize_mcp_name(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '_' | '-' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

#[must_use]
pub(crate) fn public_tool_name(source: ToolSource, alias: &str, tool: &str) -> String {
    match source {
        ToolSource::Mcp => format!("{}_{}", sanitize_mcp_name(alias), sanitize_mcp_name(tool)),
        ToolSource::Connector => format!("connector_{}_{}", normalize_alias(alias), tool),
        ToolSource::BuiltIn => tool.to_owned(),
    }
}

#[must_use]
pub(crate) fn tool_availability(
    provider_enabled: bool,
    disabled_tools: &BTreeSet<String>,
    tool: &str,
) -> ToolAvailability {
    if !provider_enabled || disabled_tools.contains(tool) {
        ToolAvailability::Disabled
    } else {
        ToolAvailability::Available
    }
}

pub(crate) fn set_all(
    tools: &ToolRegistry,
    source: ToolSource,
    names: &[String],
    availability: ToolAvailability,
) -> bool {
    let updates = names
        .iter()
        .cloned()
        .map(|name| (name, availability))
        .collect::<Vec<_>>();
    tools.set_availabilities(source, &updates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_names_keep_each_source_naming_rule() {
        assert_eq!(
            public_tool_name(ToolSource::Mcp, "serena", "find_symbol"),
            "serena_find_symbol"
        );
        assert_eq!(
            public_tool_name(ToolSource::Mcp, "docs-v2.1", "search/files"),
            "docs-v2.1_search_files"
        );
        assert_eq!(
            public_tool_name(ToolSource::Connector, "GitHub-Enterprise", "listRepos"),
            "connector_GitHub-Enterprise_listRepos"
        );
        assert_eq!(
            public_tool_name(ToolSource::Connector, "  ??  ", "read"),
            "connector_unnamed_read"
        );
    }

    #[test]
    fn a_disabled_provider_or_tool_is_disabled() {
        let disabled = BTreeSet::from(["mcp_docs_read".to_owned()]);
        assert_eq!(
            tool_availability(true, &disabled, "mcp_docs_read"),
            ToolAvailability::Disabled
        );
        assert_eq!(
            tool_availability(false, &BTreeSet::new(), "mcp_docs_list"),
            ToolAvailability::Disabled
        );
        assert_eq!(
            tool_availability(true, &BTreeSet::new(), "mcp_docs_list"),
            ToolAvailability::Available
        );
    }
}
