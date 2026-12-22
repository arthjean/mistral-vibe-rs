use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::child::output_with_deadline;
use crate::platform::BackgroundCommand as _;
use crate::sync;

const MAX_TIMEOUT_SECONDS: f64 = 10.0;

const POLL_INTERVAL: Duration = Duration::from_millis(5);

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectContextSettings {
    pub default_commit_count: i64,
    pub timeout_seconds: f64,
}

impl Default for ProjectContextSettings {
    fn default() -> Self {
        Self {
            default_commit_count: 5,
            timeout_seconds: 2.0,
        }
    }
}

impl ProjectContextSettings {
    #[must_use]
    pub fn from_table(table: Option<&toml::Table>) -> Self {
        let defaults = Self::default();
        let Some(table) = table else {
            return defaults;
        };
        Self {
            default_commit_count: table
                .get("default_commit_count")
                .and_then(toml::Value::as_integer)
                .unwrap_or(defaults.default_commit_count),
            timeout_seconds: table
                .get("timeout_seconds")
                .and_then(|value| {
                    value
                        .as_float()
                        .or_else(|| value.as_integer().map(|integer| integer as f64))
                })
                .unwrap_or(defaults.timeout_seconds),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitContext {
    Repository {
        current_branch: String,
        main_branch: String,
        recent_commits: Vec<String>,
    },
    TimedOut,
    Unavailable,
    Failed(String),
}

impl GitContext {
    #[must_use]
    pub fn render(&self) -> String {
        match self {
            Self::Repository {
                current_branch,
                main_branch,
                recent_commits,
            } => {
                let mut lines = vec![
                    format!("Checked-out branch: {current_branch}"),
                    format!("Default branch (pull requests usually target it): {main_branch}"),
                ];
                if !recent_commits.is_empty() {
                    lines.push("Latest commits:".to_owned());
                    lines.extend(recent_commits.iter().cloned());
                }
                lines.join("\n")
            }
            Self::TimedOut => "Git took too long to answer (a large repository?)".to_owned(),
            Self::Unavailable => "Not inside a Git repository, or Git is unavailable".to_owned(),
            Self::Failed(reason) => format!("Could not read the Git state: {reason}"),
        }
    }
}

#[must_use]
pub fn git_context(root: &Path, settings: ProjectContextSettings) -> GitContext {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, GitContext>>> = OnceLock::new();
    let root = crate::platform::resolve_lenient(root);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(known) = sync::lock(cache).get(&root) {
        return known.clone();
    }
    let answer = fetch_git_context(&root, settings);
    sync::lock(cache).entry(root).or_insert(answer).clone()
}

enum CallOutcome {
    Success(String),
    Refused,
    TimedOut,
    Broken(String),
}

fn fetch_git_context(root: &Path, settings: ProjectContextSettings) -> GitContext {
    let Ok(git) = crate::worktree::git::git_executable(root) else {
        return GitContext::Failed("no trusted Git executable was found".to_owned());
    };
    let timeout =
        Duration::try_from_secs_f64(settings.timeout_seconds.clamp(0.0, MAX_TIMEOUT_SECONDS))
            .unwrap_or(Duration::ZERO);
    let log_count = format!("-{}", settings.default_commit_count);
    let (branch, remote, log) = std::thread::scope(|scope| {
        let branch = scope.spawn(|| run_git(&git, root, &["branch", "--show-current"], timeout));
        let remote = scope.spawn(|| run_git(&git, root, &["branch", "-r"], timeout));
        let log = scope.spawn(|| {
            run_git(
                &git,
                root,
                &["log", "--oneline", log_count.as_str(), "--decorate"],
                timeout,
            )
        });
        (
            branch
                .join()
                .unwrap_or_else(|_| CallOutcome::Broken(String::new())),
            remote
                .join()
                .unwrap_or_else(|_| CallOutcome::Broken(String::new())),
            log.join()
                .unwrap_or_else(|_| CallOutcome::Broken(String::new())),
        )
    });
    let current_branch = match branch {
        CallOutcome::Success(output) => crate::pycompat::strip(&output).to_owned(),
        other => return failure(other),
    };
    let main_branch = match remote {
        CallOutcome::Success(output) if output.contains("origin/master") => "master",
        CallOutcome::Broken(reason) => return GitContext::Failed(reason),
        _ => "main",
    }
    .to_owned();
    let recent_commits = match log {
        CallOutcome::Success(output) => parse_git_log(crate::pycompat::strip(&output)),
        other => return failure(other),
    };
    GitContext::Repository {
        current_branch,
        main_branch,
        recent_commits,
    }
}

fn failure(outcome: CallOutcome) -> GitContext {
    match outcome {
        CallOutcome::TimedOut => GitContext::TimedOut,
        CallOutcome::Broken(reason) => GitContext::Failed(reason),
        CallOutcome::Refused | CallOutcome::Success(_) => GitContext::Unavailable,
    }
}

#[must_use]
pub fn parse_git_log(output: &str) -> Vec<String> {
    let mut commits = Vec::new();
    for line in output.split('\n') {
        let line = crate::pycompat::strip(line);
        if line.is_empty() {
            continue;
        }
        match line.split_once(' ') {
            Some((hash, subject)) => {
                let subject = match subject.rfind('(') {
                    Some(index) if index > 0 && subject.contains(')') => {
                        crate::pycompat::strip(&subject[..index])
                    }
                    _ => subject,
                };
                commits.push(format!("{hash} {subject}"));
            }
            None => commits.push(line.to_owned()),
        }
    }
    commits
}

fn run_git(git: &Path, root: &Path, arguments: &[&str], timeout: Duration) -> CallOutcome {
    let mut command = Command::new(git);
    command
        .in_background()
        .args(["-c", "core.fsmonitor=", "--no-optional-locks"])
        .args(arguments)
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let output = match output_with_deadline(&mut command, timeout, POLL_INTERVAL) {
        Ok(Some(output)) => output,
        Ok(None) => return CallOutcome::TimedOut,
        Err(error) => return CallOutcome::Broken(error.to_string()),
    };
    if output.status.success() {
        let text = String::from_utf8_lossy(&output.stdout)
            .replace("\r\n", "\n")
            .replace('\r', "\n");
        CallOutcome::Success(text)
    } else {
        CallOutcome::Refused
    }
}
