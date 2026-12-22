use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};
use vibe_core::worktree::lifecycle::{
    LifecycleError, ResolvedWorktree, SessionWorktrees, WorktreeRequest,
};
use vibe_core::worktree::{
    LinkedWorktree, ManagedRoot, ManagedWorktree, PendingSessionHold, PreparedWorktree,
    WorktreeError, WorktreeRelease, WorktreeRepository,
};

use crate::host::expand_home;

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum WorktreeInput {
    #[serde(rename = "existing")]
    Existing { cwd: String },
    #[serde(rename = "create")]
    Create { branch: String, name: String },
    #[serde(rename = "auto")]
    Auto {
        #[serde(default)]
        prompt: Option<String>,
    },
}

impl WorktreeInput {
    pub(crate) fn request(&self) -> Result<WorktreeRequest, String> {
        let required = |field: &str, value: &str| {
            if value.is_empty() {
                Err(format!("worktree.{field} must not be empty"))
            } else {
                Ok(())
            }
        };
        match self {
            Self::Existing { cwd } => {
                required("cwd", cwd)?;
                Ok(WorktreeRequest::UseExisting {
                    cwd: PathBuf::from(cwd),
                })
            }
            Self::Create { branch, name } => {
                required("branch", branch)?;
                required("name", name)?;
                Ok(WorktreeRequest::CreateNamed {
                    name: name.clone(),
                    branch: Some(branch.clone()),
                })
            }
            Self::Auto { prompt } => Ok(WorktreeRequest::CreateForPrompt {
                prompt: prompt.clone(),
            }),
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct WorktreeResolution {
    pub(crate) cwd: Option<String>,
    pub(crate) prepared: Option<PreparedWorktree>,
    pub(crate) pending_hold: Option<PendingSessionHold>,
}

impl WorktreeResolution {
    pub(crate) fn created(&self) -> Option<&PreparedWorktree> {
        self.prepared.as_ref().filter(|worktree| worktree.created)
    }
}

pub(crate) fn resolve(
    input: Option<&WorktreeInput>,
    requested: Option<&str>,
    lifecycle: &SessionWorktrees,
    suggest: impl FnOnce(Option<&str>) -> Option<String>,
) -> Result<WorktreeResolution, SelectionError> {
    let base = resolve_request_path(Path::new(requested.unwrap_or(".")));
    let Some(input) = input else {
        return Ok(WorktreeResolution {
            pending_hold: lifecycle.hold_for_attachment(&base),
            ..WorktreeResolution::default()
        });
    };
    let request = input.request().map_err(SelectionError::Invalid)?;
    let suggested = match &request {
        WorktreeRequest::CreateForPrompt { prompt } => suggest(prompt.as_deref()),
        _ => None,
    };
    let ResolvedWorktree {
        cwd,
        prepared,
        pending_hold,
    } = lifecycle.resolve(&request, &base, suggested.as_deref())?;
    Ok(WorktreeResolution {
        cwd: Some(path_string(&cwd)),
        prepared,
        pending_hold,
    })
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SelectionError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Lifecycle(#[from] LifecycleError),
}

pub(crate) fn moved_roots(cwd: &str, previous: Option<&str>, roots: &[String]) -> Vec<String> {
    let previous = resolve_request_path(Path::new(previous.unwrap_or(".")));
    let moved = resolve_request_path(Path::new(cwd));
    let mut kept = vec![cwd.to_owned()];
    for root in roots {
        let resolved = resolve_request_path(Path::new(root));
        let spelled = path_string(&expand_home(Path::new(root)));
        if resolved != previous && resolved != moved && !kept.contains(&spelled) {
            kept.push(spelled);
        }
    }
    kept
}

pub(crate) const REOPEN_REFUSAL: &str =
    "a worktree can be requested only when a session is started, not when one is reopened";

pub(crate) const WORKTREE_LABEL: &str = "worktree";

pub(crate) fn list_response(
    cwd: &Path,
    include_details: bool,
    managed: &ManagedRoot,
) -> Result<Value, WorktreeError> {
    let cwd = resolve_request_path(cwd);
    let mapping =
        ManagedWorktree::at(managed, &cwd).and_then(|held| held.retained_repository_mapping(&cwd));
    let listing_cwd = mapping
        .as_ref()
        .map_or_else(|| cwd.clone(), |mapping| mapping.cwd.clone());
    let opened = match &mapping {
        Some(mapping) => WorktreeRepository::open_at(&mapping.cwd, Some(&mapping.root), managed),
        None => WorktreeRepository::open(&cwd, managed),
    };
    let listed = swallow_missing_checkout(opened.and_then(|repository| {
        let worktrees = repository.linked()?;
        let counterpart = repository.repository_counterpart();
        let mapped = repository.repository_mapped_cwd()?;
        let root = repository.root()?;
        Ok(Some((worktrees, counterpart, mapped, root)))
    }))?;
    let (worktrees, counterpart, mapped, root) = match listed {
        Some(listed) => (listed.0, listed.1, Some(listed.2), Some(listed.3)),
        None => (Vec::new(), None, None, None),
    };

    let details = (include_details && !worktrees.is_empty())
        .then(|| details(&listing_cwd, &worktrees, managed));
    let entries = worktrees
        .iter()
        .map(|worktree| {
            let changes = details
                .as_ref()
                .and_then(|details| {
                    details
                        .changes
                        .iter()
                        .find(|(branch, _)| *branch == worktree.branch)
                })
                .and_then(|(_, changes)| changes.clone());
            json!({
                "name": worktree.name,
                "branch": worktree.branch,
                "cwd": path_string(&worktree.path),
                "root": path_string(&worktree.root),
                "repoRoot": path_string(&worktree.repo_root),
                "branchChanges": changes,
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "worktrees": entries,
        "repositoryBranch": details.and_then(|details| details.repository_branch),
        "repositoryCwd": counterpart.as_deref().map(path_string),
        "repositoryMappedCwd": mapped.as_deref().map(path_string),
        "repositoryRoot": root.as_deref().map(path_string),
    }))
}

struct Details {
    repository_branch: Option<String>,
    changes: Vec<(String, Option<Value>)>,
}

fn details(cwd: &Path, worktrees: &[LinkedWorktree], managed: &ManagedRoot) -> Details {
    let Ok(checkout) = WorktreeRepository::open(cwd, managed) else {
        return Details {
            repository_branch: None,
            changes: Vec::new(),
        };
    };
    let changes = worktrees
        .iter()
        .map(|worktree| {
            let counted = checkout.changes_on(&worktree.branch).map(
                |changes| json!({"additions": changes.additions, "deletions": changes.deletions}),
            );
            (worktree.branch.clone(), counted)
        })
        .collect();
    let repository_branch = worktrees
        .first()
        .and_then(|first| WorktreeRepository::open(&first.repo_root, managed).ok())
        .and_then(|repository| repository.branch());
    Details {
        repository_branch,
        changes,
    }
}

pub(crate) struct RemoveRequest<'a> {
    pub(crate) force: bool,
    pub(crate) delete_branch: Option<bool>,
    pub(crate) session_id: Option<&'a str>,
    pub(crate) inspect: bool,
}

pub(crate) fn remove_response(cwd: &Path, managed: &ManagedRoot, request: &RemoveRequest) -> Value {
    let cwd = resolve_request_path(cwd);
    let Some(held) = ManagedWorktree::at(managed, &cwd) else {
        return removal(&WorktreeRelease::kept_unmanaged(), None, None);
    };
    let branch_created = held.claim().read().map(|record| record.branch_created);
    let holders = held.holders_excluding(request.session_id).len();
    let released = if request.inspect {
        held.probe_release(request.session_id)
    } else if request.force {
        held.force_release(request.session_id, request.delete_branch)
    } else {
        held.release(None)
    };
    match released {
        Ok(release) => removal(&release, branch_created, Some(holders)),
        Err(error) => {
            let doing = if request.inspect { "probe" } else { "remove" };
            vibe_core::observability::log(
                vibe_core::observability::LogLevel::Warning,
                &format!("Failed to {doing} worktree cwd={}: {error}", cwd.display()),
            );
            let mut answer = kept_error(&error);
            answer["branchCreated"] = json!(branch_created);
            answer["holders"] = json!(holders);
            answer
        }
    }
}

pub(crate) fn reap_response(
    cwd: &Path,
    managed: &ManagedRoot,
    request: Option<(&str, &str)>,
) -> Value {
    let cwd = resolve_request_path(cwd);
    let Some(held) = ManagedWorktree::at(managed, &cwd) else {
        return reaped(&WorktreeRelease::kept_unmanaged());
    };
    match held.reap(request) {
        Ok(release) => reaped(&release),
        Err(error) => {
            vibe_core::observability::log(
                vibe_core::observability::LogLevel::Warning,
                &format!("Failed to reap worktree cwd={}: {error}", cwd.display()),
            );
            kept_error(&error)
        }
    }
}

pub(crate) fn cancel_reap(
    cwd: &Path,
    managed: &ManagedRoot,
    requester_id: Option<&str>,
    request_id: Option<&str>,
) -> Result<(), WorktreeError> {
    match ManagedWorktree::at(managed, &resolve_request_path(cwd)) {
        Some(held) => held.cancel_reap(requester_id, request_id),
        None => Ok(()),
    }
}

fn reaped(release: &WorktreeRelease) -> Value {
    json!({
        "outcome": release.outcome.as_str(),
        "root": release.root.as_deref().map(path_string),
        "branch": release.branch,
        "branchDeleted": release.branch_deleted,
        "reasons": release.reasons,
    })
}

fn removal(
    release: &WorktreeRelease,
    branch_created: Option<bool>,
    holders: Option<usize>,
) -> Value {
    let mut answer = reaped(release);
    answer["branchCreated"] = json!(branch_created);
    answer["holders"] = json!(holders);
    answer
}

fn kept_error(error: &WorktreeError) -> Value {
    json!({
        "outcome": "kept_error",
        "root": null,
        "branch": null,
        "branchDeleted": false,
        "reasons": [error.to_string()],
    })
}

pub(crate) fn checkouts_response(
    repo_local_paths: &[String],
    session_cwd: Option<&Path>,
    managed: &ManagedRoot,
) -> Value {
    let mut opened = Vec::new();
    for repo_local_path in repo_local_paths {
        let read =
            WorktreeRepository::open(Path::new(repo_local_path), managed).and_then(|repository| {
                let linked = repository.linked()?;
                let checkouts = repository.checkouts()?;
                Ok((repository, linked, checkouts))
            });
        match read {
            Err(WorktreeError::RepositoryRequired) => {}
            other => opened.push((
                repo_local_path.as_str(),
                other.map_err(|error| error.to_string()),
            )),
        }
    }
    let session_cwd = session_cwd.map(resolve_request_path);
    let home = session_cwd.as_deref().and_then(|cwd| {
        let mut holder = None;
        let mut depth = None;
        for (repo_local_path, read) in &opened {
            let roots = read
                .as_ref()
                .map(|(_, _, checkouts)| {
                    checkouts
                        .iter()
                        .map(|(root, _)| root.clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            for root in
                std::iter::once(resolve_request_path(Path::new(repo_local_path))).chain(roots)
            {
                let length = root.to_string_lossy().len();
                if cwd.starts_with(&root) && depth.is_none_or(|depth| length > depth) {
                    holder = Some(*repo_local_path);
                    depth = Some(length);
                }
            }
        }
        holder
    });
    let checkouts = opened
        .iter()
        .map(|(repo_local_path, read)| {
            let is_primary = home == Some(*repo_local_path);
            let (repository, linked, checkouts) = match read {
                Ok(read) => read,
                Err(message) => {
                    return json!({
                        "repoLocalPath": repo_local_path,
                        "ok": false,
                        "isPrimary": is_primary,
                        "repoUrl": null,
                        "root": null,
                        "worktree": null,
                        "branch": null,
                        "baseBranch": null,
                        "message": message,
                    });
                }
            };
            let probe = if is_primary {
                session_cwd.clone()
            } else {
                None
            }
            .unwrap_or_else(|| resolve_request_path(Path::new(repo_local_path)));
            let status = repository.status();
            let holding = checkouts
                .iter()
                .filter(|(root, _)| probe.starts_with(root))
                .max_by_key(|(root, _)| root.to_string_lossy().len());
            let worktree = linked
                .iter()
                .find(|worktree| probe.starts_with(&worktree.root))
                .map(|worktree| worktree.name.clone());
            json!({
                "repoLocalPath": repo_local_path,
                "ok": true,
                "isPrimary": is_primary,
                "repoUrl": status.repo_url,
                "root": path_string(holding.map_or(&status.root, |(root, _)| root)),
                "worktree": worktree,
                "branch": holding.map_or(status.branch.clone(), |(_, branch)| branch.clone()),
                "baseBranch": status.base_branch,
                "message": null,
            })
        })
        .collect::<Vec<_>>();
    json!({"checkouts": checkouts})
}

pub(crate) fn swallow_missing_checkout<T>(
    listing: Result<Option<T>, WorktreeError>,
) -> Result<Option<T>, WorktreeError> {
    match listing {
        Err(WorktreeError::RepositoryRequired | WorktreeError::GitUnavailable(_)) => Ok(None),
        other => other,
    }
}

fn resolve_request_path(path: &Path) -> PathBuf {
    let expanded = expand_home(path);
    vibe_core::platform::canonicalize(&expanded).unwrap_or(expanded)
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
