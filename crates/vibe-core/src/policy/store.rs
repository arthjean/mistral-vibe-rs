use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock as StdRwLock};

use serde_json::Value;
use tokio::sync::{Mutex, RwLock, RwLockReadGuard};

use super::{
    ApprovalAgent, ApprovalDecision, ApprovalRequest, GrantLifetime, PathGrantScope,
    PermissionContext, PermissionMode, PermissionOutcome, PermissionRequirement, PermissionRule,
    PolicyError, PolicyResolution, TrustDecision, TrustRootKind, approval_path_scope,
    scope_required_permissions,
};
use crate::observability::{self, LogLevel};
use crate::sync::{read, write};
use crate::tools::config::{SharedToolConfig, ToolConfigResolver, permission_label};
use crate::tools::{ToolApproval, ToolApprovalSource, ToolApprovalType, ToolVerdict};

pub(super) const SESSION_APPROVAL: &str = "session approval";
pub(super) const PERMANENT_APPROVAL: &str = "permanent approval";

pub type AllowlistPersistence = Arc<dyn Fn(&str, &[String]) -> Result<(), String> + Send + Sync>;

#[derive(Debug, Clone)]
struct TrustRoot {
    canonical_path: PathBuf,
    decision: TrustDecision,
    #[expect(
        dead_code,
        reason = "names the root in the store's `Debug` output; since trust stopped gating \
                  where a tool reaches, no decision reads it"
    )]
    kind: TrustRootKind,
}

impl TrustRoot {
    fn resolve(
        path: &Path,
        decision: TrustDecision,
        kind: TrustRootKind,
    ) -> Result<Self, PolicyError> {
        let canonical_path = canonicalize_for_policy(path)?;
        if canonical_path.parent().is_none() {
            return Err(PolicyError::UnsafeTrustRoot(canonical_path));
        }
        Ok(Self {
            canonical_path,
            decision,
            kind,
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct PolicyState {
    revision: u64,
    rules: Vec<PermissionRule>,
    roots: BTreeMap<PathBuf, TrustRoot>,
    authorized: Vec<PathBuf>,
}

impl PolicyState {
    fn insert_root(&mut self, root: TrustRoot) {
        self.roots.insert(root.canonical_path.clone(), root);
        self.revision = self.revision.saturating_add(1);
    }

    fn reaches(&self, canonical: &Path) -> bool {
        self.authorized
            .iter()
            .any(|root| canonical.starts_with(root))
            || self
                .closest_root(canonical)
                .is_some_and(|root| root.decision != TrustDecision::Untrusted)
    }

    fn closest_root(&self, canonical: &Path) -> Option<&TrustRoot> {
        self.roots
            .values()
            .filter(|root| canonical.starts_with(&root.canonical_path))
            .max_by_key(|root| root.canonical_path.components().count())
    }
}

#[derive(Clone)]
pub struct PermissionStore {
    state: Arc<RwLock<PolicyState>>,
    approvals: Arc<Mutex<()>>,
    tool_permissions: Arc<StdRwLock<BTreeMap<String, PermissionMode>>>,
    tool_config: ToolConfigResolver,
    persist_allowlist: Option<AllowlistPersistence>,
    diagnostics: Arc<StdRwLock<Vec<String>>>,
    workspace_roots: Arc<StdRwLock<Vec<PathBuf>>>,
}

impl std::fmt::Debug for PermissionStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PermissionStore")
            .field("state", &self.state)
            .field("tool_config", &self.tool_config)
            .field("persist_allowlist", &self.persist_allowlist.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for PermissionStore {
    fn default() -> Self {
        Self {
            state: Arc::default(),
            approvals: Arc::default(),
            tool_permissions: Arc::default(),
            tool_config: ToolConfigResolver::new(),
            persist_allowlist: None,
            diagnostics: Arc::default(),
            workspace_roots: Arc::default(),
        }
        .with_tool_config(ToolConfigResolver::new())
    }
}

impl PermissionStore {
    #[must_use]
    pub fn with_allowlist_persistence(mut self, persist: AllowlistPersistence) -> Self {
        self.persist_allowlist = Some(persist);
        self
    }

    #[must_use]
    pub fn diagnostics(&self) -> Vec<String> {
        read(&self.diagnostics).clone()
    }

    #[must_use]
    pub fn with_tool_config(mut self, resolver: ToolConfigResolver) -> Self {
        let permissions = self.tool_permissions.clone();
        self.tool_config = resolver
            .with_session_permissions(Arc::new(move |tool| read(&permissions).get(tool).copied()));
        self
    }

    #[must_use]
    pub fn tool_config(&self) -> ToolConfigResolver {
        self.tool_config.clone()
    }

    pub fn set_tool_permission(&self, tool: &str, mode: PermissionMode) {
        write(&self.tool_permissions).insert(tool.to_owned(), mode);
    }

    #[must_use]
    pub fn tool_permission(&self, tool: &str) -> Option<PermissionMode> {
        read(&self.tool_permissions).get(tool).copied()
    }

    #[must_use]
    pub fn tool_settings(&self, tool: &str) -> SharedToolConfig {
        self.tool_config.view(tool)
    }
    pub async fn add_rule(&self, rule: PermissionRule) {
        let mut state = self.state.write().await;
        state.rules.push(rule);
        state.revision = state.revision.saturating_add(1);
    }

    pub fn try_replace_rules_with_rationale_prefix(
        &self,
        rationale_prefix: &str,
        rules: Vec<PermissionRule>,
    ) -> Result<(), PolicyError> {
        let mut state = self.state.try_write().map_err(|_| PolicyError::Busy)?;
        state
            .rules
            .retain(|rule| !rule.rationale.starts_with(rationale_prefix));
        state.rules.extend(rules);
        state.revision = state.revision.saturating_add(1);
        Ok(())
    }

    pub async fn set_trust(
        &self,
        path: impl AsRef<Path>,
        decision: TrustDecision,
        kind: TrustRootKind,
    ) -> Result<(), PolicyError> {
        let root = TrustRoot::resolve(path.as_ref(), decision, kind)?;
        self.state.write().await.insert_root(root);
        Ok(())
    }

    pub fn try_set_trust(
        &self,
        path: impl AsRef<Path>,
        decision: TrustDecision,
        kind: TrustRootKind,
    ) -> Result<(), PolicyError> {
        let root = TrustRoot::resolve(path.as_ref(), decision, kind)?;
        self.state
            .try_write()
            .map_err(|_| PolicyError::Busy)?
            .insert_root(root);
        Ok(())
    }

    pub fn try_authorize_workspace(
        &self,
        working_directory: &Path,
        listed_roots: &[PathBuf],
    ) -> Result<(), PolicyError> {
        let mut authorized = vec![canonicalize_for_policy(working_directory)?];
        for root in listed_roots {
            let root = canonicalize_for_policy(&working_directory.join(root))?;
            if !authorized.contains(&root) {
                authorized.push(root);
            }
        }
        let mut state = self.state.try_write().map_err(|_| PolicyError::Busy)?;
        state.authorized.clone_from(&authorized);
        state.revision = state.revision.saturating_add(1);
        *write(&self.workspace_roots) = authorized;
        Ok(())
    }

    #[must_use]
    pub fn workspace_roots(&self) -> Vec<PathBuf> {
        read(&self.workspace_roots).clone()
    }

    pub fn try_trust_decision(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<Option<TrustDecision>, PolicyError> {
        let canonical_path = canonicalize_for_policy(path.as_ref())?;
        Ok(self
            .state
            .try_read()
            .map_err(|_| PolicyError::Busy)?
            .closest_root(&canonical_path)
            .map(|root| root.decision))
    }

    pub async fn revoke_trust(&self, path: impl AsRef<Path>) -> Result<(), PolicyError> {
        let root = TrustRoot::resolve(
            path.as_ref(),
            TrustDecision::Untrusted,
            TrustRootKind::Workspace,
        )?;
        self.state.write().await.insert_root(root);
        Ok(())
    }

    pub async fn resolve(
        &self,
        tool: &str,
        context: &PermissionContext,
    ) -> Result<PolicyResolution, PolicyError> {
        let settings = self.tool_settings(tool);
        let state = self.state.read().await;
        resolve_locked(&state, tool, context, &settings)
    }

    pub async fn outcome(
        &self,
        tool: &str,
        context: &PermissionContext,
    ) -> Result<PermissionOutcome, PolicyError> {
        self.resolve(tool, context)
            .await
            .map(PermissionOutcome::from)
    }

    pub async fn grant(
        &self,
        tool: &str,
        requirements: &[PermissionRequirement],
        scope: PathGrantScope,
        lifetime: GrantLifetime<'_>,
    ) {
        let context = PermissionContext::asking(requirements.to_vec());
        let uncovered = match self.outcome(tool, &context).await {
            Ok(PermissionOutcome::Unscoped { .. }) => Vec::new(),
            Ok(PermissionOutcome::Needs { requirements, .. }) => requirements,
            Ok(PermissionOutcome::Refused(_) | PermissionOutcome::Cleared { .. }) | Err(_) => {
                return;
            }
        };
        self.record(tool, &uncovered, scope, lifetime).await;
    }

    pub async fn authorize(
        &self,
        tool: &str,
        input: Value,
        context: PermissionContext,
        approval: &dyn ApprovalAgent,
    ) -> Result<PolicyLease, PolicyError> {
        let settings = Arc::new(self.tool_settings(tool));
        let context = Arc::new(context);
        let attribution = approval.attribution(tool);
        let state = self.state.read().await;
        let outcome = resolve_locked(&state, tool, &context, &settings)?.into();
        let revision = state.revision;
        drop(state);
        if let Settled::Lease(lease) =
            self.settle(outcome, revision, tool, &context, &settings, attribution)?
        {
            return Ok(lease);
        }
        let _approval_guard = self.approvals.lock().await;
        let state = self.state.read().await;
        let outcome = resolve_locked(&state, tool, &context, &settings)?.into();
        let revision = state.revision;
        drop(state);
        let (uncovered, rationale) =
            match self.settle(outcome, revision, tool, &context, &settings, attribution)? {
                Settled::Lease(lease) => return Ok(lease),
                Settled::Asking {
                    uncovered,
                    rationale,
                } => (uncovered, rationale),
            };
        crate::tools::mark_awaiting_approval(true);
        let decision = approval
            .request(ApprovalRequest {
                tool: tool.to_owned(),
                input,
                requirements: uncovered.clone(),
                rationale,
                call_id: context.call_id.clone(),
            })
            .await;
        crate::tools::mark_awaiting_approval(false);
        let decision = decision?;
        let answered = ToolApproval {
            decision: ToolVerdict::Execute,
            approval_type: match attribution {
                ToolApprovalSource::User => ToolApprovalType::Ask,
                _ => ToolApprovalType::Always,
            },
            approval_source: attribution,
        };
        match decision {
            ApprovalDecision::ApproveOnce => {
                let state = self.state.read().await;
                if state.revision != revision {
                    let current = resolve_locked(&state, tool, &context, &settings)?;
                    if current.mode == PermissionMode::Never {
                        return Err(PolicyError::Denied(current.rationale));
                    }
                }
                Ok(self.lease(state.revision, tool, context, settings, answered))
            }
            ApprovalDecision::ApproveForSession(selected)
            | ApprovalDecision::ApprovePermanently(selected) => {
                let lifetime = if matches!(decision, ApprovalDecision::ApprovePermanently(_)) {
                    GrantLifetime::Permanent
                } else {
                    GrantLifetime::Session
                };
                let scope = approval_path_scope(&uncovered, selected)
                    .map_err(|refusal| PolicyError::TurnFailed(refusal.to_string()))?;
                let revision = self.record(tool, &uncovered, scope, lifetime).await;
                Ok(self.lease(revision, tool, context, settings, answered))
            }
            ApprovalDecision::Deny => Err(PolicyError::Skipped {
                reason: format!("<user_cancellation>{tool}</user_cancellation>"),
                cancelled: true,
            }),
            ApprovalDecision::Reject(feedback) => Err(PolicyError::Skipped {
                cancelled: feedback.contains("<user_cancellation>"),
                reason: feedback,
            }),
            ApprovalDecision::CancelTurn => Err(PolicyError::TurnCancelled),
            ApprovalDecision::Fail(message) => Err(PolicyError::TurnFailed(message)),
        }
    }

    fn settle(
        &self,
        outcome: PermissionOutcome,
        revision: u64,
        tool: &str,
        context: &Arc<PermissionContext>,
        settings: &Arc<SharedToolConfig>,
        attribution: ToolApprovalSource,
    ) -> Result<Settled, PolicyError> {
        Ok(match outcome {
            PermissionOutcome::Refused(rationale) => return Err(PolicyError::Denied(rationale)),
            PermissionOutcome::Cleared { covered } => Settled::Lease(self.lease(
                revision,
                tool,
                Arc::clone(context),
                Arc::clone(settings),
                granted_without_asking(covered, attribution),
            )),
            PermissionOutcome::Unscoped { rationale } => Settled::Asking {
                uncovered: Vec::new(),
                rationale,
            },
            PermissionOutcome::Needs {
                requirements,
                rationale,
            } => Settled::Asking {
                uncovered: requirements,
                rationale,
            },
        })
    }

    async fn record(
        &self,
        tool: &str,
        uncovered: &[PermissionRequirement],
        scope: PathGrantScope,
        lifetime: GrantLifetime<'_>,
    ) -> u64 {
        let granted = scope_required_permissions(uncovered, scope);
        if granted.is_empty() {
            self.set_tool_permission(tool, PermissionMode::Always);
        }
        if lifetime != GrantLifetime::Session {
            self.persist_allowlist(tool, &granted, lifetime);
        }
        let mut state = self.state.write().await;
        state.rules.extend(granted.iter().map(|requirement| {
            let rationale = if lifetime.outlives_session(requirement) {
                PERMANENT_APPROVAL
            } else {
                SESSION_APPROVAL
            };
            requirement.approved_rule(tool, rationale)
        }));
        state.revision = state.revision.saturating_add(1);
        state.revision
    }

    fn persist_allowlist(
        &self,
        tool: &str,
        requirements: &[PermissionRequirement],
        lifetime: GrantLifetime<'_>,
    ) {
        let Some(persist) = &self.persist_allowlist else {
            return;
        };
        let (kept, dropped): (Vec<_>, Vec<_>) = requirements
            .iter()
            .partition(|requirement| lifetime.outlives_session(requirement));
        if !dropped.is_empty() {
            observability::log(
                LogLevel::Warning,
                &format!(
                    "the permanent approval for `{tool}` keeps {} of its patterns for this \
                     session only: its allowlist does not read them back",
                    dropped.len()
                ),
            );
            if kept.is_empty() {
                return;
            }
        }
        let mut patterns = kept
            .into_iter()
            .map(|requirement| requirement.session_pattern.clone())
            .collect::<Vec<_>>();
        patterns.sort();
        patterns.dedup();
        if let Err(error) = persist(tool, &patterns) {
            write(&self.diagnostics).push(format!(
                "the permanent approval for `{tool}` was kept for this session only: {error}"
            ));
        }
    }

    fn lease(
        &self,
        revision: u64,
        tool: &str,
        context: Arc<PermissionContext>,
        settings: Arc<SharedToolConfig>,
        approval: ToolApproval,
    ) -> PolicyLease {
        PolicyLease {
            store: self.clone(),
            revision,
            tool: tool.to_owned(),
            context,
            settings,
            approval,
        }
    }
}

#[derive(Clone)]
pub struct PolicyLease {
    store: PermissionStore,
    revision: u64,
    tool: String,
    context: Arc<PermissionContext>,
    settings: Arc<SharedToolConfig>,
    approval: ToolApproval,
}

impl PolicyLease {
    #[must_use]
    pub fn approval(&self) -> ToolApproval {
        self.approval
    }

    pub async fn revalidate(&self) -> Result<(), PolicyError> {
        self.revalidated().await.map(drop)
    }

    pub(super) async fn revalidated(
        &self,
    ) -> Result<RwLockReadGuard<'_, PolicyState>, PolicyError> {
        let state = self.store.state.read().await;
        self.revalidate_locked(&state)?;
        Ok(state)
    }

    fn revalidate_locked(&self, state: &PolicyState) -> Result<(), PolicyError> {
        if state.revision == self.revision {
            return Ok(());
        }
        let resolution = resolve_locked(state, &self.tool, &self.context, &self.settings)?;
        if resolution.mode == PermissionMode::Always {
            Ok(())
        } else {
            Err(PolicyError::StaleApproval)
        }
    }
}

pub(super) fn granted_without_asking(
    covered: bool,
    attribution: ToolApprovalSource,
) -> ToolApproval {
    let approval_source = match attribution {
        ToolApprovalSource::Bypass => ToolApprovalSource::Bypass,
        _ if covered => ToolApprovalSource::Smart,
        _ => ToolApprovalSource::Config,
    };
    ToolApproval {
        decision: ToolVerdict::Execute,
        approval_type: ToolApprovalType::Always,
        approval_source,
    }
}

enum Settled {
    Lease(PolicyLease),
    Asking {
        uncovered: Vec<PermissionRequirement>,
        rationale: String,
    },
}

fn resolve_locked(
    state: &PolicyState,
    tool: &str,
    context: &PermissionContext,
    settings: &SharedToolConfig,
) -> Result<PolicyResolution, PolicyError> {
    let refusal = |rationale: String| PolicyResolution {
        mode: PermissionMode::Never,
        rationale,
        matched_rule: None,
        required_permissions: Vec::new(),
    };
    if settings.permission == PermissionMode::Never {
        return Ok(refusal(format!("`{tool}` is configured to never run")));
    }
    let positioned = context
        .paths
        .iter()
        .map(|path| (path, canonicalize_for_policy(path).ok()))
        .collect::<Vec<_>>();
    if context.permission == Some(PermissionMode::Never) {
        return Ok(refusal(
            context
                .reason
                .clone()
                .unwrap_or_else(|| format!("`{tool}` refused this call")),
        ));
    }
    if context.permission == Some(PermissionMode::Always) && context.requirements.is_empty() {
        return Ok(PolicyResolution {
            mode: PermissionMode::Always,
            rationale: context
                .reason
                .clone()
                .unwrap_or_else(|| format!("`{tool}` granted this call")),
            matched_rule: None,
            required_permissions: Vec::new(),
        });
    }
    let mut requirements = context.requirements.clone();
    for (path, canonical) in &positioned {
        if canonical
            .as_ref()
            .is_some_and(|canonical| state.reaches(canonical))
        {
            continue;
        }
        let named = canonical.as_deref().unwrap_or(path.as_path());
        let requirement = PermissionRequirement::outside_path(named);
        if !requirements.contains(&requirement) {
            requirements.push(requirement);
        }
    }
    let had_requirements = !requirements.is_empty();
    let mut matched_rule = None;
    let mut uncovered = Vec::new();
    let mut refused = None;
    for requirement in requirements {
        let rule = best_rule(&state.rules, tool, &requirement);
        if let Some(rule) = rule {
            matched_rule = Some(rule.clone());
            match rule.mode {
                PermissionMode::Never => {
                    refused.get_or_insert_with(|| rule.rationale.clone());
                    continue;
                }
                PermissionMode::Always => continue,
                PermissionMode::Ask => {}
            }
        }
        uncovered.push(requirement);
    }
    if let Some(rationale) = refused {
        return Ok(refusal(rationale));
    }
    let (mode, rationale) = match (had_requirements, uncovered.is_empty()) {
        (true, true) => (
            PermissionMode::Always,
            format!("every permission `{tool}` requires is already approved"),
        ),
        (true, false) => (
            PermissionMode::Ask,
            context.reason.clone().unwrap_or_else(|| {
                let labels = uncovered
                    .iter()
                    .map(|requirement| requirement.label.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("`{tool}` needs approval for {labels}")
            }),
        ),
        (false, _) => {
            let mode = context.permission.unwrap_or(settings.permission);
            (
                mode,
                context.reason.clone().unwrap_or_else(|| {
                    format!(
                        "`{tool}` declared no permission requirement and is configured to {}",
                        permission_label(mode)
                    )
                }),
            )
        }
    };
    Ok(PolicyResolution {
        mode,
        rationale,
        matched_rule,
        required_permissions: uncovered,
    })
}

fn best_rule<'a>(
    rules: &'a [PermissionRule],
    tool: &str,
    requirement: &PermissionRequirement,
) -> Option<&'a PermissionRule> {
    rules
        .iter()
        .filter(|rule| rule.covers(tool, requirement))
        .max_by_key(|rule| (usize::from(rule.tool == tool), rule.specificity()))
}

pub(crate) fn canonicalize_for_policy(path: &Path) -> Result<PathBuf, PolicyError> {
    if exists_physically(path) {
        return crate::platform::canonicalize(path).map_err(|source| PolicyError::PathResolution {
            path: path.to_path_buf(),
            source,
        });
    }
    let mut remainder = Vec::new();
    let mut cursor = path;
    loop {
        let parent = cursor
            .parent()
            .ok_or_else(|| PolicyError::Denied("path has no parent".to_owned()))?;
        let file_name = cursor
            .file_name()
            .ok_or_else(|| PolicyError::Denied("path has no file name".to_owned()))?;
        remainder.push(file_name.to_os_string());
        if exists_physically(parent) {
            let canonical_parent = crate::platform::canonicalize(parent).map_err(|source| {
                PolicyError::PathResolution {
                    path: parent.to_path_buf(),
                    source,
                }
            })?;
            return Ok(remainder
                .iter()
                .rev()
                .fold(canonical_parent, |resolved, component| {
                    resolved.join(component)
                }));
        }
        cursor = parent;
    }
}

fn exists_physically(path: &Path) -> bool {
    if !cfg!(windows) {
        return path.exists();
    }
    let mut prefix = PathBuf::new();
    for component in path.components() {
        if component == Component::ParentDir && !prefix.is_dir() {
            return false;
        }
        prefix.push(component);
    }
    path.exists()
}
