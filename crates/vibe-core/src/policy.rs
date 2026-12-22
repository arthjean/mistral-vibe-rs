use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

use crate::matching::fnmatch;
use crate::tools::ToolApprovalSource;

pub mod arity;
mod guard;
mod path_grants;
mod store;
mod tool_rules;

pub use guard::{PolicyGuardedTool, RequirementResolver, ToolGuard};
pub use path_grants::{
    PathGrantScope, PathScopeRefusal, approval_path_scope, available_path_scopes,
    path_grant_pattern, path_grant_pattern_matches, path_pattern_matches, path_scope_root,
    path_scope_target, scope_required_permissions,
};
pub(crate) use store::canonicalize_for_policy;
pub use store::{AllowlistPersistence, PermissionStore, PolicyLease};
pub use tool_rules::{
    matches_sensitive_pattern, resolve_file_tool_permission, resolve_task_tool_permission,
};

pub type ApprovalFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ApprovalDecision, PolicyError>> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PermissionMode {
    Never,
    Ask,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustDecision {
    Trusted,
    SessionTrusted,
    Untrusted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrustRootKind {
    Workspace,
    AddDirectory,
    Ancestor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    CommandPattern,
    OutsideDirectory,
    FilePattern,
    UrlPattern,
}

impl PermissionScope {
    pub const ALL: [Self; 4] = [
        Self::CommandPattern,
        Self::OutsideDirectory,
        Self::FilePattern,
        Self::UrlPattern,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PermissionRequirement {
    pub scope: PermissionScope,
    pub invocation_pattern: String,
    pub session_pattern: String,
    pub label: String,
    #[serde(default, skip_serializing)]
    pub literal: bool,
    #[serde(default)]
    pub path_scope_root: Option<String>,
}

impl PermissionRequirement {
    #[must_use]
    pub fn command(segment: &str) -> Self {
        let tokens = segment.split_whitespace().collect::<Vec<_>>();
        let session_pattern = arity::build_session_pattern(&tokens);
        Self {
            scope: PermissionScope::CommandPattern,
            invocation_pattern: segment.to_owned(),
            session_pattern: session_pattern.clone(),
            label: session_pattern,
            literal: false,
            path_scope_root: None,
        }
    }

    #[must_use]
    pub fn exact_command(segment: &str) -> Self {
        Self {
            scope: PermissionScope::CommandPattern,
            invocation_pattern: segment.to_owned(),
            session_pattern: segment.to_owned(),
            label: segment.to_owned(),
            literal: true,
            path_scope_root: None,
        }
    }

    #[must_use]
    pub fn outside_path(resolved: &Path) -> Self {
        let path = resolved.display().to_string();
        Self {
            scope: PermissionScope::OutsideDirectory,
            session_pattern: path_grant_pattern(&path, PathGrantScope::Exact),
            label: format!("outside workdir ({path})"),
            literal: false,
            path_scope_root: path_scope_root(resolved),
            invocation_pattern: path,
        }
    }

    #[must_use]
    pub fn sensitive_file(resolved: &str, tool: &str) -> Self {
        Self {
            scope: PermissionScope::FilePattern,
            invocation_pattern: resolved.to_owned(),
            session_pattern: glob_escape(resolved),
            label: format!("accessing sensitive files ({tool})"),
            literal: false,
            path_scope_root: None,
        }
    }

    #[must_use]
    pub fn url_pattern(scope: &str) -> Self {
        Self {
            scope: PermissionScope::UrlPattern,
            invocation_pattern: scope.to_owned(),
            session_pattern: scope.to_owned(),
            label: format!("fetching from {scope}"),
            literal: false,
            path_scope_root: None,
        }
    }

    #[must_use]
    pub fn approved_rule(&self, tool: &str, rationale: &str) -> PermissionRule {
        PermissionRule {
            tool: tool.to_owned(),
            scope: Some(self.scope),
            pattern: self.session_pattern.clone(),
            mode: PermissionMode::Always,
            rationale: rationale.to_owned(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PermissionContext {
    pub permission: Option<PermissionMode>,
    pub requirements: Vec<PermissionRequirement>,
    pub paths: Vec<PathBuf>,
    pub reason: Option<String>,
    pub call_id: Option<String>,
}

impl PermissionContext {
    #[must_use]
    pub fn deferred() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn settled(permission: PermissionMode) -> Self {
        Self {
            permission: Some(permission),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn asking(requirements: Vec<PermissionRequirement>) -> Self {
        Self {
            permission: Some(PermissionMode::Ask),
            requirements,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn because(mut self, reason: impl Into<String>) -> Self {
        self.reason = Some(reason.into());
        self
    }

    #[must_use]
    pub fn over_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.paths = paths;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRule {
    pub tool: String,
    #[serde(default)]
    pub scope: Option<PermissionScope>,
    pub pattern: String,
    pub mode: PermissionMode,
    pub rationale: String,
}

impl PermissionRule {
    #[must_use]
    pub fn covers(&self, tool: &str, requirement: &PermissionRequirement) -> bool {
        (self.tool == tool || self.tool == "*")
            && self.scope.is_none_or(|scope| scope == requirement.scope)
            && if self.scope == Some(PermissionScope::OutsideDirectory) {
                path_pattern_matches(&requirement.invocation_pattern, &self.pattern)
            } else if requirement.literal && self.scope.is_some() {
                self.pattern == requirement.invocation_pattern
            } else {
                wildcard_match(&requirement.invocation_pattern, &self.pattern)
            }
    }

    fn specificity(&self) -> (usize, usize) {
        (
            usize::from(self.scope.is_some()),
            self.pattern.trim_end_matches(" *").len(),
        )
    }
}

#[must_use]
pub fn glob_escape(text: &str) -> String {
    let drive = if cfg!(windows) {
        match Path::new(text).components().next() {
            Some(std::path::Component::Prefix(prefix)) => {
                prefix.as_os_str().to_string_lossy().len()
            }
            _ => 0,
        }
    } else {
        0
    };
    let (drive, rest) = text.split_at(drive.min(text.len()));
    let mut escaped = drive.to_owned();
    for character in rest.chars() {
        if matches!(character, '*' | '?' | '[') {
            escaped.push('[');
            escaped.push(character);
            escaped.push(']');
        } else {
            escaped.push(character);
        }
    }
    escaped
}

#[must_use]
pub fn wildcard_match(text: &str, pattern: &str) -> bool {
    if fnmatch(pattern, text) {
        return true;
    }
    pattern
        .strip_suffix(" *")
        .is_some_and(|prefix| fnmatch(prefix, text))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyResolution {
    pub mode: PermissionMode,
    pub rationale: String,
    pub matched_rule: Option<PermissionRule>,
    pub required_permissions: Vec<PermissionRequirement>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionOutcome {
    Refused(String),
    Cleared {
        covered: bool,
    },
    Unscoped {
        rationale: String,
    },
    Needs {
        requirements: Vec<PermissionRequirement>,
        rationale: String,
    },
}

impl From<PolicyResolution> for PermissionOutcome {
    fn from(resolution: PolicyResolution) -> Self {
        let PolicyResolution {
            mode,
            rationale,
            matched_rule,
            required_permissions,
        } = resolution;
        match mode {
            PermissionMode::Never => Self::Refused(rationale),
            PermissionMode::Always => Self::Cleared {
                covered: matched_rule.is_some(),
            },
            PermissionMode::Ask if required_permissions.is_empty() => Self::Unscoped { rationale },
            PermissionMode::Ask => Self::Needs {
                requirements: required_permissions,
                rationale,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantLifetime<'a> {
    Session,
    Permanent,
    PermanentWithin(&'a [PermissionScope]),
}

impl GrantLifetime<'_> {
    fn outlives_session(self, requirement: &PermissionRequirement) -> bool {
        match self {
            Self::Session => false,
            Self::Permanent => true,
            Self::PermanentWithin(scopes) => {
                !requirement.session_pattern.trim().is_empty()
                    && scopes.contains(&requirement.scope)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub tool: String,
    pub input: Value,
    pub requirements: Vec<PermissionRequirement>,
    pub rationale: String,
    pub call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalDecision {
    ApproveOnce,
    ApproveForSession(Option<PathGrantScope>),
    ApprovePermanently(Option<PathGrantScope>),
    Deny,
    Reject(String),
    CancelTurn,
    Fail(String),
}

pub trait ApprovalAgent: Send + Sync {
    fn request<'a>(&'a self, request: ApprovalRequest) -> ApprovalFuture<'a>;

    fn attribution(&self, _tool: &str) -> ToolApprovalSource {
        ToolApprovalSource::User
    }
}

pub const DENIAL_PREFIX: &str = "permission denied: ";

#[derive(Debug, Error)]
pub enum PolicyError {
    #[error("permission denied: {0}")]
    Denied(String),
    #[error("approval became stale before the side effect")]
    StaleApproval,
    #[error("turn cancelled during approval")]
    TurnCancelled,
    #[error("{0}")]
    TurnFailed(String),
    #[error("cannot trust filesystem root `{0}`")]
    UnsafeTrustRoot(PathBuf),
    #[error("cannot resolve policy path `{path}`: {source}")]
    PathResolution {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("approval failed: {0}")]
    Approval(String),
    #[error("{reason}")]
    Skipped { reason: String, cancelled: bool },
    #[error("permission state is busy with an active side effect")]
    Busy,
}

#[cfg(test)]
mod permission_parity_tests;
#[cfg(test)]
mod policy_tests;
