use vibe_core::worktree::{ManagedRoot, ManagedWorktree};

use super::*;

const MAX_WORKTREE_LIMIT: i64 = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ListParams {
    cwd: String,
    #[serde(default)]
    include_details: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CheckoutsParams {
    repo_local_paths: Vec<String>,
    #[serde(default)]
    session_cwd: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct LimitUpdateParams {
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PruneParams {}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RemoveParams {
    cwd: String,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    delete_branch: Option<bool>,
    #[serde(default)]
    inspect: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReapParams {
    cwd: String,
    #[serde(default)]
    requester_id: Option<String>,
    #[serde(default)]
    request_id: Option<String>,
}

fn connection_root(params: &BTreeMap<String, Value>) -> (BTreeMap<String, Value>, Option<String>) {
    let mut params = params.clone();
    let root = params
        .remove(crate::server::CONNECTION_ROOT_PARAM)
        .and_then(|root| root.as_str().map(ToOwned::to_owned));
    (params, root)
}

fn required_path(cwd: &str) -> Result<&Path, WorkspaceServiceError> {
    if cwd.is_empty() {
        return Err(WorkspaceServiceError::InvalidParams(
            "cwd must not be empty".to_owned(),
        ));
    }
    Ok(Path::new(cwd))
}

fn git_refusal(error: impl std::fmt::Display) -> WorkspaceServiceError {
    WorkspaceServiceError::InvalidParams(error.to_string())
}

impl WorkspaceService {
    #[must_use]
    pub fn managed_worktrees(&self) -> ManagedRoot {
        ManagedRoot::for_vibe_home(&self.paths.vibe_home)
    }

    pub(super) fn git_checkouts(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let params: CheckoutsParams = parse_params(params)?;
        let answer = crate::worktrees::checkouts_response(
            &params.repo_local_paths,
            params.session_cwd.as_deref().map(Path::new),
            &self.managed_worktrees(),
        );
        Ok(WorkspaceDispatch::result(
            answer.as_object().cloned().unwrap_or_default(),
        ))
    }

    pub(crate) fn worktree_limit(&self) -> Result<usize, WorkspaceServiceError> {
        Ok(self.config.load().map_err(config_error)?.worktree_limit())
    }

    pub(super) fn worktrees_list(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let params: ListParams = parse_params(params)?;
        let listing = crate::worktrees::list_response(
            required_path(&params.cwd)?,
            params.include_details,
            &self.managed_worktrees(),
        )
        .map_err(git_refusal)?;
        Ok(WorkspaceDispatch::result(
            listing.as_object().cloned().unwrap_or_default(),
        ))
    }

    pub(super) fn worktrees_limit_update(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let params: LimitUpdateParams = parse_params(params)?;
        if !(0..=MAX_WORKTREE_LIMIT).contains(&params.limit) {
            return Err(WorkspaceServiceError::InvalidParams(format!(
                "limit must be between 0 and {MAX_WORKTREE_LIMIT}"
            )));
        }
        let operation = ConfigPatchOp {
            mutation: ConfigMutation::set(["worktree_limit"], TomlValue::Integer(params.limit)),
            target: None,
        };
        let failures = match self
            .config
            .apply_patch(&[operation], "desktop worktree retention setting")
        {
            Ok(outcome) => outcome.failures,
            Err(vibe_core::config::ConfigError::PatchRejected(reason)) => vec![reason],
            Err(error) => return Err(config_error(error)),
        };
        Ok(WorkspaceDispatch::result([
            ("limit", json!(self.worktree_limit()?)),
            ("failures", json!(failures)),
        ]))
    }

    pub(super) fn worktrees_prune(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let PruneParams {} = parse_params(params)?;
        let removed = ManagedWorktree::prune(&self.managed_worktrees(), self.worktree_limit()?)
            .map_err(git_refusal)?;
        Ok(WorkspaceDispatch::result([("removed", json!(removed))]))
    }

    pub(super) fn worktrees_remove(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let (params, session_id) = connection_root(params);
        let params: RemoveParams = parse_params(&params)?;
        let answer = crate::worktrees::remove_response(
            required_path(&params.cwd)?,
            &self.managed_worktrees(),
            &crate::worktrees::RemoveRequest {
                force: params.force,
                delete_branch: params.delete_branch,
                session_id: session_id.as_deref(),
                inspect: params.inspect,
            },
        );
        Ok(WorkspaceDispatch::result(
            answer.as_object().cloned().unwrap_or_default(),
        ))
    }

    pub(super) fn worktrees_reap(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let (params, _) = connection_root(params);
        let params: ReapParams = parse_params(&params)?;
        let request = params
            .requester_id
            .as_deref()
            .zip(params.request_id.as_deref());
        let answer = crate::worktrees::reap_response(
            required_path(&params.cwd)?,
            &self.managed_worktrees(),
            request,
        );
        Ok(WorkspaceDispatch::result(
            answer.as_object().cloned().unwrap_or_default(),
        ))
    }

    pub(super) fn worktrees_reap_cancel(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        let (params, _) = connection_root(params);
        let params: ReapParams = parse_params(&params)?;
        crate::worktrees::cancel_reap(
            required_path(&params.cwd)?,
            &self.managed_worktrees(),
            params.requester_id.as_deref(),
            params.request_id.as_deref(),
        )
        .map_err(git_refusal)?;
        Ok(WorkspaceDispatch::result(
            std::iter::empty::<(&str, Value)>(),
        ))
    }
}
