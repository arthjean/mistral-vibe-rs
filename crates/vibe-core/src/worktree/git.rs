use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use super::WorktreeError;
use crate::platform::BackgroundCommand as _;

#[cfg(test)]
mod git_tests;

pub(crate) const NO_HOOKS_PATH: &str = "/nonexistent-vibe-disabled-git-hooks";

pub(crate) const GIT_USAGE_ERROR_STATUS: i32 = 129;

pub(crate) const DEFAULT_REMOTE: &str = "origin";

const GIT_EXECUTABLE_ENV: &str = "GIT_PYTHON_GIT_EXECUTABLE";

const CONVENTIONAL_BASE_BRANCHES: [&str; 3] = ["main", "master", "develop"];

const GIT_UNAVAILABLE: &str = "no trusted git executable was found; put git on PATH or point GIT_PYTHON_GIT_EXECUTABLE at one";

pub(crate) fn git_executable(cwd: &Path) -> Result<PathBuf, WorktreeError> {
    if let Some(configured) = std::env::var_os(GIT_EXECUTABLE_ENV).filter(|value| !value.is_empty())
    {
        let configured = PathBuf::from(configured);
        return configured
            .is_absolute()
            .then(|| resolved_executable(&configured))
            .flatten()
            .ok_or_else(|| WorktreeError::GitUnavailable(GIT_UNAVAILABLE.to_owned()));
    }
    search_trusted_path("git", cwd)
        .ok_or_else(|| WorktreeError::GitUnavailable(GIT_UNAVAILABLE.to_owned()))
}

pub(crate) fn search_trusted_path(name: &str, cwd: &Path) -> Option<PathBuf> {
    let project = crate::platform::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    crate::platform::path_candidates(name)
        .into_iter()
        .filter(|candidate| candidate.is_absolute())
        .filter_map(|candidate| resolved_executable(&candidate))
        .find(|candidate| !is_untrusted_project_executable(candidate, &project))
}

fn resolved_executable(candidate: &Path) -> Option<PathBuf> {
    crate::platform::canonicalize(candidate)
        .ok()
        .filter(|resolved| crate::platform::is_executable_file(resolved))
}

fn is_untrusted_project_executable(candidate: &Path, project: &Path) -> bool {
    let plain = |path: &Path| {
        PathBuf::from(crate::platform::strip_verbatim_prefix(
            &path.to_string_lossy(),
        ))
    };
    let (candidate, project) = (plain(candidate), plain(project));
    if !candidate.starts_with(&project) {
        return false;
    }
    let overbroad = project.parent().is_none()
        || crate::platform::user_home()
            .and_then(|home| crate::platform::canonicalize(home).ok())
            .is_some_and(|home| plain(&home) == project);
    if overbroad {
        candidate.parent() == Some(project.as_path())
    } else {
        true
    }
}

pub(crate) fn output<'a>(
    executable: &Path,
    directory: &Path,
    arguments: impl IntoIterator<Item = &'a str>,
    name: &str,
) -> Result<Output, WorktreeError> {
    command(executable, directory)
        .args(arguments)
        .output()
        .map_err(|error| spawn_failure(name, &error))
}

pub(crate) fn command(executable: &Path, directory: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .in_background()
        .arg("-C")
        .arg(directory)
        .args(["-c", "core.fsmonitor="])
        .arg("-c")
        .arg(format!("core.hooksPath={NO_HOOKS_PATH}"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never");
    command
}

pub(crate) fn spawn_failure(name: &str, error: &std::io::Error) -> WorktreeError {
    if error.kind() == std::io::ErrorKind::NotFound {
        WorktreeError::GitUnavailable(error.to_string())
    } else {
        WorktreeError::failed(name, error.to_string())
    }
}

pub(crate) fn message(output: &Output) -> String {
    let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
    if message.is_empty() {
        format!("git exited with {}", output.status)
    } else {
        message
    }
}

#[derive(Debug, Clone)]
pub(crate) struct GitRepo {
    executable: PathBuf,
    working_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepoPaths {
    pub(crate) repo_root: PathBuf,
    pub(crate) common_git_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorktreeListing {
    pub(crate) root: PathBuf,
    pub(crate) branch: Option<String>,
    pub(crate) prunable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchChanges {
    pub additions: u64,
    pub deletions: u64,
}

impl GitRepo {
    pub(crate) fn open(base: &Path) -> Result<Self, WorktreeError> {
        let executable = git_executable(base)?;
        if !base.is_dir() {
            return Err(WorktreeError::RepositoryRequired);
        }
        let output = output(&executable, base, ["rev-parse", "--show-toplevel"], "open")?;
        if !output.status.success() {
            return Err(WorktreeError::RepositoryRequired);
        }
        let reported = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        if reported.is_empty() {
            return Err(WorktreeError::RepositoryRequired);
        }
        let working_dir = crate::platform::canonicalize(&reported)
            .map_err(|_| WorktreeError::RepositoryRequired)?;
        Ok(Self {
            executable,
            working_dir,
        })
    }

    pub(crate) fn at(target: &Path) -> Result<Self, WorktreeError> {
        let executable = git_executable(target)?;
        Ok(Self {
            executable,
            working_dir: target.to_path_buf(),
        })
    }

    pub(crate) fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    pub(crate) fn executable(&self) -> &Path {
        &self.executable
    }

    pub(crate) fn output<'a>(
        &self,
        arguments: impl IntoIterator<Item = &'a str>,
        name: &str,
    ) -> Result<Output, WorktreeError> {
        output(&self.executable, &self.working_dir, arguments, name)
    }

    pub(crate) fn stdout<'a>(
        &self,
        arguments: impl IntoIterator<Item = &'a str>,
        name: &str,
    ) -> Result<String, WorktreeError> {
        let output = self.output(arguments, name)?;
        if output.status.success() {
            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        } else {
            Err(WorktreeError::git(message(&output)))
        }
    }

    pub(crate) fn checked<'a>(
        &self,
        arguments: impl IntoIterator<Item = &'a str>,
        name: &str,
    ) -> Result<(), WorktreeError> {
        self.stdout(arguments, name).map(|_| ())
    }

    pub(crate) fn paths(&self) -> Result<RepoPaths, WorktreeError> {
        let common_git_dir =
            self.resolve_git_dir(&self.stdout(["rev-parse", "--git-common-dir"], "paths")?)?;
        let git_dir = self.resolve_git_dir(&self.stdout(["rev-parse", "--git-dir"], "paths")?)?;
        let repo_root = if git_dir == common_git_dir {
            self.working_dir.clone()
        } else if common_git_dir
            .file_name()
            .is_some_and(|value| value == ".git")
        {
            common_git_dir
                .parent()
                .map(Path::to_path_buf)
                .ok_or_else(|| WorktreeError::git("the git common directory has no parent"))?
        } else {
            return Err(WorktreeError::git(
                "the primary checkout cannot be determined from a linked worktree of a \
                 repository using a separate git directory",
            ));
        };
        Ok(RepoPaths {
            repo_root,
            common_git_dir,
        })
    }

    pub(crate) fn resolve_git_dir(&self, value: &str) -> Result<PathBuf, WorktreeError> {
        let path = PathBuf::from(value);
        let path = if path.is_absolute() {
            path
        } else {
            self.working_dir.join(path)
        };
        crate::platform::canonicalize(&path).map_err(|source| WorktreeError::Io { path, source })
    }

    pub(crate) fn relative_base(&self, base: &Path) -> Result<PathBuf, WorktreeError> {
        let resolved = crate::platform::resolve_lenient(base);
        resolved
            .strip_prefix(&self.working_dir)
            .map(Path::to_path_buf)
            .map_err(|_| {
                WorktreeError::git(format!(
                    "path `{}` is outside git repository `{}`",
                    resolved.display(),
                    self.working_dir.display()
                ))
            })
    }

    pub(crate) fn validate_branch(&self, branch: &str) -> Result<(), WorktreeError> {
        let output = self.output(["check-ref-format", "--branch", branch], branch)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(WorktreeError::InvalidBranch {
                branch: branch.to_owned(),
            })
        }
    }

    pub(crate) fn branch_exists(&self, branch: &str) -> Result<bool, WorktreeError> {
        let reference = format!("refs/heads/{branch}");
        let output = self.output(
            ["show-ref", "--verify", "--quiet", reference.as_str()],
            branch,
        )?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(WorktreeError::git(format!(
                "failed to inspect branch `{branch}`: {}",
                message(&output)
            ))),
        }
    }

    pub(crate) fn delete_branch(&self, branch: &str, force: bool) -> Result<(), WorktreeError> {
        let flag = if force { "-D" } else { "-d" };
        self.checked(["branch", flag, branch], branch)
    }

    pub(crate) fn remote_default_branch_ref(&self, remote: &str) -> Option<String> {
        let symbolic = format!("refs/remotes/{remote}/HEAD");
        let output = self
            .output(["symbolic-ref", "--quiet", symbolic.as_str()], remote)
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8_lossy(&output.stdout)
            .trim()
            .strip_prefix("refs/remotes/")
            .map(str::to_owned)
    }

    pub(crate) fn add_worktree(
        &self,
        target: &Path,
        branch: &str,
        branch_created: bool,
        start_point: Option<&str>,
    ) -> Result<(), WorktreeError> {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|source| WorktreeError::io(parent, source))?;
        }
        let target_text = super::path_text(target)?;
        let mut arguments = vec!["worktree", "add"];
        if branch_created {
            arguments.extend(["-b", branch, target_text]);
            arguments.extend(start_point);
        } else {
            arguments.extend([target_text, branch]);
        }
        let output = self.output(arguments, branch)?;
        if output.status.success() {
            Ok(())
        } else {
            Err(WorktreeError::git(format!(
                "failed to create worktree `{}` at {target_text} for branch `{branch}`: {}",
                target
                    .file_name()
                    .map(|value| value.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                message(&output)
            )))
        }
    }

    pub(crate) fn remove_worktree(&self, target: &Path) -> Result<(), WorktreeError> {
        let target_text = super::path_text(target)?;
        self.checked(["worktree", "remove", "--force", target_text], "remove")
    }

    pub(crate) fn records(&self) -> Result<Vec<WorktreeListing>, WorktreeError> {
        let terminated = self.output(["worktree", "list", "--porcelain", "-z"], "list")?;
        if terminated.status.success() {
            return Ok(parse_worktree_records(
                &String::from_utf8_lossy(&terminated.stdout),
                '\0',
            ));
        }
        if terminated.status.code() != Some(GIT_USAGE_ERROR_STATUS) {
            return Err(WorktreeError::ListFailed {
                message: message(&terminated),
            });
        }
        let plain = self.output(["worktree", "list", "--porcelain"], "list")?;
        if !plain.status.success() {
            return Err(WorktreeError::ListFailed {
                message: message(&plain),
            });
        }
        Ok(parse_worktree_records(
            &String::from_utf8_lossy(&plain.stdout),
            '\n',
        ))
    }

    pub(crate) fn head_commit(&self) -> Result<String, WorktreeError> {
        let output = self.output(
            ["rev-parse", "--verify", "--quiet", "HEAD^{commit}"],
            "HEAD",
        );
        let name = self
            .working_dir
            .file_name()
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default();
        match output {
            Ok(output) if output.status.success() => {
                let commit = String::from_utf8_lossy(&output.stdout).trim().to_owned();
                if commit.is_empty() {
                    Err(WorktreeError::git(format!(
                        "failed to inspect HEAD for `{name}`: HEAD names no commit"
                    )))
                } else {
                    Ok(commit)
                }
            }
            Ok(output) => Err(WorktreeError::git(format!(
                "failed to inspect HEAD for `{name}`: {}",
                message(&output)
            ))),
            Err(error @ WorktreeError::GitUnavailable(_)) => Err(error),
            Err(error) => Err(WorktreeError::git(format!(
                "failed to inspect HEAD for `{name}`: {error}"
            ))),
        }
    }

    pub(crate) fn branch(&self) -> Option<String> {
        let output = self
            .output(["symbolic-ref", "--quiet", "--short", "HEAD"], "HEAD")
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!branch.is_empty()).then_some(branch)
    }

    pub(crate) fn remote_url(&self) -> Option<String> {
        let remotes = self.stdout(["remote"], "remote").ok()?;
        remotes
            .lines()
            .map(str::trim)
            .filter(|remote| !remote.is_empty())
            .find_map(|remote| {
                let key = format!("remote.{remote}.url");
                let urls = self
                    .stdout(["config", "--get-all", key.as_str()], "remote")
                    .ok()?;
                urls.lines().find_map(normalize_remote_url)
            })
    }

    pub(crate) fn base_branch(&self) -> Option<String> {
        self.origin_head_branch()
            .or_else(|| self.configured_default_branch())
            .or_else(|| {
                CONVENTIONAL_BASE_BRANCHES
                    .iter()
                    .find(|branch| self.has_branch(branch))
                    .map(|branch| (*branch).to_owned())
            })
    }

    fn origin_head_branch(&self) -> Option<String> {
        let output = self
            .output(
                ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
                "origin",
            )
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let reference = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let branch = reference
            .strip_prefix("origin/")
            .unwrap_or(&reference)
            .to_owned();
        (!branch.is_empty()).then_some(branch)
    }

    fn configured_default_branch(&self) -> Option<String> {
        let output = self
            .output(["config", "--get", "init.defaultBranch"], "config")
            .ok()?;
        let branch = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        (!branch.is_empty() && self.has_branch(&branch)).then_some(branch)
    }

    fn has_branch(&self, branch: &str) -> bool {
        [
            format!("refs/remotes/origin/{branch}"),
            format!("refs/heads/{branch}"),
        ]
        .iter()
        .any(|reference| self.has_ref(reference))
    }

    fn has_ref(&self, reference: &str) -> bool {
        self.output(["show-ref", "--verify", "--quiet", reference], reference)
            .is_ok_and(|output| output.status.success())
    }

    pub(crate) fn changes_on(&self, reference: &str) -> Option<BranchChanges> {
        let base = self.base_branch()?;
        let base_ref = [
            format!("refs/remotes/origin/{base}"),
            format!("refs/heads/{base}"),
        ]
        .into_iter()
        .find(|candidate| self.has_ref(candidate))?;
        let merge_base = self
            .stdout(["merge-base", reference, base_ref.as_str()], reference)
            .ok()?;
        if merge_base.is_empty() {
            return None;
        }
        let range = format!("{merge_base}..{reference}");
        let numstat = self
            .stdout(["diff", "--numstat", range.as_str()], reference)
            .ok()?;
        Some(sum_numstat(&numstat))
    }
}

pub(crate) fn sum_numstat(numstat: &str) -> BranchChanges {
    let mut changes = BranchChanges {
        additions: 0,
        deletions: 0,
    };
    for line in numstat.lines() {
        let fields = line.split('\t').collect::<Vec<_>>();
        if fields.len() < 3 {
            continue;
        }
        if let Ok(added) = fields[0].parse::<u64>() {
            changes.additions += added;
        }
        if let Ok(removed) = fields[1].parse::<u64>() {
            changes.deletions += removed;
        }
    }
    changes
}

pub(crate) fn parse_worktree_records(output: &str, separator: char) -> Vec<WorktreeListing> {
    let mut records = Vec::new();
    let mut current: Option<WorktreeListing> = None;
    for token in output.split(separator) {
        if token.is_empty() {
            records.extend(current.take());
            continue;
        }
        let (field, value) = token.split_once(' ').unwrap_or((token, ""));
        match field {
            "worktree" => {
                records.extend(current.take());
                current = Some(WorktreeListing {
                    root: PathBuf::from(value),
                    branch: None,
                    prunable: false,
                });
            }
            "branch" => {
                if let Some(record) = current.as_mut() {
                    record.branch = Some(
                        value
                            .strip_prefix("refs/heads/")
                            .unwrap_or(value)
                            .to_owned(),
                    );
                }
            }
            "prunable" => {
                if let Some(record) = current.as_mut() {
                    record.prunable = true;
                }
            }
            _ => {}
        }
    }
    records.extend(current);
    records
}

pub(crate) fn normalize_remote_url(url: &str) -> Option<String> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let (authority, path) = rest.split_once('/')?;
        let host = authority
            .rsplit_once('@')
            .map_or(authority, |(_, host)| host);
        (host.split(':').next().unwrap_or_default(), path)
    } else {
        let (authority, path) = url.split_once(':')?;
        if authority.contains('/') {
            return None;
        }
        (
            authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host),
            path,
        )
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    if host.is_empty() || segments.len() < 2 {
        return None;
    }
    Some(format!("https://{host}/{}.git", segments.join("/")))
}
