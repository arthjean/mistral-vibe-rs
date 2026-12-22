use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{PermissionRequirement, PermissionScope};
use crate::matching::{fnmatch, pattern_matches};
use crate::pycompat::path::{posix_normpath, windows_normpath, windows_splitroot};

const PATH_GRANT_PREFIX: &str = "vibe-path";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathGrantScope {
    Exact,
    DirectoryRecursive,
}

impl PathGrantScope {
    pub const ALL: [Self; 2] = [Self::Exact, Self::DirectoryRecursive];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::DirectoryRecursive => "directory_recursive",
        }
    }

    fn from_label(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.label() == value)
    }
}

#[must_use]
pub fn path_grant_pattern(path: &str, scope: PathGrantScope) -> String {
    format!(
        "{PATH_GRANT_PREFIX}:{}:{}",
        scope.label(),
        normalized_path(path)
    )
}

#[must_use]
pub fn path_pattern_matches(path: &str, pattern: &str) -> bool {
    let normalized = normalized_path(path);
    if let Some((scope, granted)) = parse_path_grant_pattern(pattern) {
        return match scope {
            PathGrantScope::Exact => normalized == granted,
            PathGrantScope::DirectoryRecursive => {
                let separator = if is_windows_path(&granted) { '\\' } else { '/' };
                normalized == granted
                    || normalized.starts_with(&format!(
                        "{}{separator}",
                        granted.trim_end_matches(separator)
                    ))
            }
        };
    }
    let windows = is_windows_path(path) || is_windows_path(pattern);
    if windows {
        if is_windows_absolute(pattern) {
            return windows_components_match(pattern, &normalized);
        }
        return pattern_matches(&windows_normcase(pattern), &normalized);
    }
    if pattern.starts_with('/') {
        return super::tool_rules::pure_path_match(pattern, &normalized);
    }
    fnmatch(pattern, &normalized)
}

#[must_use]
pub fn path_grant_pattern_matches(path: &str, pattern: &str) -> bool {
    (parse_path_grant_pattern(pattern).is_some() || is_legacy_path_grant_pattern(pattern))
        && path_pattern_matches(path, pattern)
}

fn is_legacy_path_grant_pattern(pattern: &str) -> bool {
    if !pattern.contains(['*', '?', '[']) {
        return false;
    }
    if is_windows_path(pattern) {
        is_windows_absolute(pattern)
    } else {
        pattern.starts_with('/')
    }
}

#[must_use]
pub fn path_scope_root(path: &Path) -> Option<String> {
    (path.is_dir() && traversable(path)).then(|| path.display().to_string())
}

#[cfg(unix)]
fn traversable(path: &Path) -> bool {
    use nix::unistd::{AccessFlags, access};
    access(path, AccessFlags::R_OK | AccessFlags::X_OK).is_ok()
}

#[cfg(not(unix))]
fn traversable(_path: &Path) -> bool {
    true
}

#[must_use]
pub fn available_path_scopes(requirements: &[PermissionRequirement]) -> Vec<PathGrantScope> {
    let mut outside = requirements
        .iter()
        .filter(|requirement| requirement.scope == PermissionScope::OutsideDirectory)
        .peekable();
    if outside.peek().is_none() {
        return Vec::new();
    }
    let recursive = outside.all(|requirement| {
        requirement.path_scope_root.as_deref().is_some_and(|root| {
            path_pattern_matches(
                root,
                &path_grant_pattern(&requirement.invocation_pattern, PathGrantScope::Exact),
            )
        })
    });
    vec![if recursive {
        PathGrantScope::DirectoryRecursive
    } else {
        PathGrantScope::Exact
    }]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PathScopeRefusal {
    #[error("no path outside the workdir was asked about, so no path scope can be chosen")]
    WithoutPaths,
    #[error("the approval did not offer the `{}` path scope", .0.label())]
    NotOffered(PathGrantScope),
}

pub fn approval_path_scope(
    requirements: &[PermissionRequirement],
    selected: Option<PathGrantScope>,
) -> Result<PathGrantScope, PathScopeRefusal> {
    let offered = available_path_scopes(requirements);
    match selected {
        Some(_) if offered.is_empty() => Err(PathScopeRefusal::WithoutPaths),
        None => Ok(PathGrantScope::Exact),
        Some(scope) if offered.contains(&scope) => Ok(scope),
        Some(scope) => Err(PathScopeRefusal::NotOffered(scope)),
    }
}

#[must_use]
pub fn scope_required_permissions(
    requirements: &[PermissionRequirement],
    scope: PathGrantScope,
) -> Vec<PermissionRequirement> {
    requirements
        .iter()
        .map(|requirement| {
            if requirement.scope != PermissionScope::OutsideDirectory {
                return requirement.clone();
            }
            let root = match scope {
                PathGrantScope::Exact => &requirement.invocation_pattern,
                PathGrantScope::DirectoryRecursive => requirement
                    .path_scope_root
                    .as_ref()
                    .unwrap_or(&requirement.invocation_pattern),
            };
            PermissionRequirement {
                session_pattern: path_grant_pattern(root, scope),
                ..requirement.clone()
            }
        })
        .collect()
}

#[must_use]
pub fn path_scope_target(
    requirements: &[PermissionRequirement],
    scope: PathGrantScope,
    for_session: bool,
) -> &'static str {
    let several = requirements
        .iter()
        .filter(|requirement| requirement.scope == PermissionScope::OutsideDirectory)
        .nth(1)
        .is_some();
    match (scope, several, for_session) {
        (PathGrantScope::DirectoryRecursive, true, _) => "these folders and their contents",
        (PathGrantScope::DirectoryRecursive, false, _) => "this folder and its contents",
        (PathGrantScope::Exact, true, true) => "only these paths",
        (PathGrantScope::Exact, false, true) => "only this file",
        (PathGrantScope::Exact, true, false) => "these paths",
        (PathGrantScope::Exact, false, false) => "this file",
    }
}

fn parse_path_grant_pattern(pattern: &str) -> Option<(PathGrantScope, String)> {
    let (prefix, remainder) = pattern.split_once(':')?;
    if prefix != PATH_GRANT_PREFIX {
        return None;
    }
    let (scope, path) = remainder.split_once(':')?;
    Some((PathGrantScope::from_label(scope)?, normalized_path(path)))
}

fn normalized_path(path: &str) -> String {
    if is_windows_path(path) {
        windows_normcase(&windows_normpath(path))
    } else {
        posix_normpath(path)
    }
}

fn is_windows_path(path: &str) -> bool {
    path.contains('\\')
        || path.chars().nth(1) == Some(':')
        || path.replace('\\', "/").starts_with("//")
}

fn is_windows_absolute(pattern: &str) -> bool {
    let pattern = pattern.replace('/', "\\");
    let (drive, root, _) = windows_splitroot(&pattern);
    !drive.is_empty() && (!root.is_empty() || drive.starts_with('\\'))
}

fn windows_components_match(pattern: &str, path: &str) -> bool {
    let components = |value: &str| {
        windows_normcase(value)
            .split('\\')
            .filter(|component| !component.is_empty() && *component != ".")
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>()
    };
    let expected = components(pattern);
    let found = components(path);
    expected.len() == found.len()
        && expected
            .iter()
            .zip(&found)
            .all(|(pattern, component)| pattern_matches(pattern, component))
}

fn windows_normcase(path: &str) -> String {
    path.replace('/', "\\").to_lowercase()
}
