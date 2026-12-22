use serde_json::{Value, json};
use vibe_core::plugins::PluginConfigIssue;

use super::SessionPlugins;

const RELOAD_NOTICE_CODES: [&str; 3] = [
    "plugin.mcp.connection_failed",
    "plugin.connector.unavailable",
    "plugin.connector.runtime_unavailable",
];

#[must_use]
pub fn plugin_issues(plugins: &SessionPlugins) -> Vec<Value> {
    sorted_issues(plugins.issues())
}

#[must_use]
pub fn runtime_plugin_issues(plugins: &SessionPlugins) -> Vec<Value> {
    sorted_issues(&plugins.installed_issues)
}

fn sorted_issues(issues: &[PluginConfigIssue]) -> Vec<Value> {
    let mut issues: Vec<&PluginConfigIssue> = issues.iter().collect();
    issues.sort_by(|left, right| {
        (
            left.file.as_os_str(),
            left.code.as_deref().unwrap_or(""),
            &left.message,
        )
            .cmp(&(
                right.file.as_os_str(),
                right.code.as_deref().unwrap_or(""),
                &right.message,
            ))
    });
    issues
        .into_iter()
        .map(|issue| json!({"file": issue.file.to_string_lossy(), "message": issue.message}))
        .collect()
}

#[must_use]
pub fn plugin_reload_notices(plugins: &SessionPlugins) -> Vec<String> {
    let mut issues: Vec<&PluginConfigIssue> = plugins.issues().iter().collect();
    issues.sort_by(|left, right| left.message.cmp(&right.message));
    let mut notices: Vec<String> = issues
        .into_iter()
        .filter(|issue| {
            issue
                .code
                .as_deref()
                .is_some_and(|code| RELOAD_NOTICE_CODES.contains(&code))
        })
        .map(|issue| issue.message.clone())
        .collect();
    let mut unavailable: Vec<String> = plugins
        .routes
        .iter()
        .filter(|(_, status)| **status == "unavailable")
        .map(|((group, function), _)| format!("{group}.{function}"))
        .collect();
    unavailable.sort();
    if !unavailable.is_empty() {
        notices.push(format!(
            "Their source stopped offering these plugin tools, so any call to one fails: {}.",
            unavailable.join(", ")
        ));
    }
    notices
}
