use std::path::Path;

use super::store::canonicalize_for_policy;
use super::{PermissionContext, PermissionMode, PermissionRequirement, path_pattern_matches};
use crate::matching::{fnmatch, pattern_matches};
use crate::scratchpad::is_scratchpad_path;
use crate::tools::config::SharedToolConfig;

#[must_use]
pub fn resolve_file_tool_permission(
    path: &Path,
    tool: &str,
    settings: &SharedToolConfig,
    scratchpad: Option<&Path>,
) -> PermissionContext {
    if is_scratchpad_path(path, scratchpad) {
        return PermissionContext::settled(PermissionMode::Always)
            .because(format!("`{tool}` may always reach its own scratchpad"));
    }
    let resolved = canonicalize_for_policy(path).unwrap_or_else(|_| path.to_path_buf());
    let subject = resolved.display().to_string();
    if let Some(pattern) = matched_pattern(&settings.denylist, &subject) {
        return PermissionContext::settled(PermissionMode::Never).because(format!(
            "`{subject}` matches the `{tool}` denylist entry `{pattern}`"
        ));
    }
    if let Some(pattern) = settings
        .allowlist
        .iter()
        .find(|pattern| path_pattern_matches(&subject, pattern))
    {
        return PermissionContext::settled(PermissionMode::Always).because(format!(
            "`{subject}` matches the `{tool}` allowlist entry `{pattern}`"
        ));
    }
    let mut context = PermissionContext::deferred().over_paths(vec![path.to_path_buf()]);
    if let Some(pattern) = matched_path_pattern(&settings.sensitive_patterns, &subject) {
        context.permission = Some(PermissionMode::Ask);
        context.reason = Some(format!(
            "`{subject}` matches the `{tool}` sensitive pattern `{pattern}`"
        ));
        context
            .requirements
            .push(PermissionRequirement::sensitive_file(&subject, tool));
    }
    context
}

#[must_use]
pub fn resolve_task_tool_permission(agent: &str, settings: &SharedToolConfig) -> PermissionContext {
    if let Some(pattern) = matched_pattern(&settings.denylist, agent) {
        return PermissionContext::settled(PermissionMode::Never).because(format!(
            "subagent `{agent}` matches the `task` denylist entry `{pattern}`"
        ));
    }
    if let Some(pattern) = matched_pattern(&settings.allowlist, agent) {
        return PermissionContext::settled(PermissionMode::Always).because(format!(
            "subagent `{agent}` matches the `task` allowlist entry `{pattern}`"
        ));
    }
    PermissionContext::deferred()
}

fn matched_pattern<'a>(patterns: &'a [String], subject: &str) -> Option<&'a String> {
    patterns.iter().find(|pattern| fnmatch(pattern, subject))
}

pub(super) fn matched_path_pattern<'a>(
    patterns: &'a [String],
    subject: &str,
) -> Option<&'a String> {
    let flavor = PathFlavor::host();
    let subject = subject.to_lowercase();
    patterns
        .iter()
        .find(|pattern| flavor.pure_path_match(&pattern.to_lowercase(), &subject))
}

#[must_use]
pub fn matches_sensitive_pattern(patterns: &[String], resolved: &Path) -> bool {
    matched_path_pattern(patterns, &resolved.display().to_string()).is_some()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathFlavor {
    Posix,
    Windows,
}

impl PathFlavor {
    fn host() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else {
            Self::Posix
        }
    }

    fn pure_path_match(self, pattern: &str, subject: &str) -> bool {
        let (pattern, subject) = match self {
            Self::Posix => (pattern.to_owned(), subject.to_owned()),
            Self::Windows => {
                let fold = |value: &str| value.replace('\\', "/").to_lowercase();
                (fold(pattern), fold(subject))
            }
        };
        let expected = self.components(&pattern);
        let Some(width) = (!expected.is_empty()).then_some(expected.len()) else {
            return false;
        };
        let found = self.components(&subject);
        if self.is_anchored(&pattern) {
            return found.len() == width && components_match(&expected, &found);
        }
        let Some(tail) = found
            .len()
            .checked_sub(width)
            .and_then(|start| found.get(start..))
        else {
            return false;
        };
        components_match(&expected, tail)
    }

    fn is_anchored(self, pattern: &str) -> bool {
        pattern.starts_with('/') || (self == Self::Windows && pattern.chars().nth(1) == Some(':'))
    }

    fn components(self, value: &str) -> Vec<&str> {
        let mut components = Vec::new();
        if self == Self::Windows && value.starts_with("//") {
            components.extend(["", ""]);
        } else if value.starts_with('/') {
            components.push("");
        }
        components.extend(
            value
                .split('/')
                .filter(|component| !component.is_empty() && *component != "."),
        );
        components
    }
}

pub(super) fn pure_path_match(pattern: &str, subject: &str) -> bool {
    PathFlavor::Posix.pure_path_match(pattern, subject)
}

fn components_match(expected: &[&str], found: &[&str]) -> bool {
    expected
        .iter()
        .zip(found)
        .all(|(pattern, component)| component_matches(pattern, component))
}

fn component_matches(pattern: &str, component: &str) -> bool {
    match pattern {
        "**" => true,
        "*" => !component.is_empty(),
        _ => pattern_matches(pattern, component),
    }
}
