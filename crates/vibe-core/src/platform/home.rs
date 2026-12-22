use std::ffi::OsString;
use std::path::{Path, PathBuf};

use thiserror::Error;

#[cfg(test)]
mod home_tests;

pub const VIBE_HOME_ENV_VAR: &str = "VIBE_HOME";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error(
    "cannot locate the vibe home: neither USERPROFILE nor HOMEDRIVE and HOMEPATH is set; set \
     VIBE_HOME to the directory vibe should keep its state in"
)]
pub struct HomeNotFound;

type Environment<'a> = &'a dyn Fn(&str) -> Option<OsString>;

fn process_environment(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

#[must_use]
pub fn user_home() -> Option<PathBuf> {
    user_home_in(&process_environment, cfg!(windows))
}

fn user_home_in(environment: Environment<'_>, windows: bool) -> Option<PathBuf> {
    let set = |name: &str| environment(name).filter(|value| !value.is_empty());
    if windows {
        set("USERPROFILE").map(PathBuf::from).or_else(|| {
            let mut home = set("HOMEDRIVE")?;
            home.push(set("HOMEPATH")?);
            Some(PathBuf::from(home))
        })
    } else {
        set("HOME").map(PathBuf::from)
    }
}

#[must_use]
pub fn expand_home(path: &Path) -> PathBuf {
    expand_home_with(path, user_home().as_deref(), cfg!(windows))
}

#[must_use]
pub fn expand_home_against(path: &Path, home: Option<&Path>) -> Option<PathBuf> {
    if home.is_none() && home_relative_tail(path, cfg!(windows)).is_some() {
        return None;
    }
    Some(expand_home_with(path, home, cfg!(windows)))
}

fn home_relative_tail(path: &Path, windows: bool) -> Option<&str> {
    let separators: &[char] = if windows { &['/', '\\'] } else { &['/'] };
    let rest = path.to_str()?.strip_prefix('~')?;
    (rest.is_empty() || rest.starts_with(separators)).then(|| rest.trim_start_matches(separators))
}

fn expand_home_with(path: &Path, home: Option<&Path>, windows: bool) -> PathBuf {
    match (home_relative_tail(path, windows), home) {
        (Some(tail), Some(home)) => {
            let mut expanded = home.to_path_buf();
            expanded.extend(Path::new(tail).components());
            expanded
        }
        _ => path.to_path_buf(),
    }
}

pub fn vibe_home(working_directory: &Path) -> Result<PathBuf, HomeNotFound> {
    vibe_home_in(&process_environment, cfg!(windows), working_directory)
}

#[must_use]
pub fn vibe_home_or_local(working_directory: &Path) -> PathBuf {
    vibe_home(working_directory).unwrap_or_else(|_| working_directory.join(".vibe"))
}

fn vibe_home_in(
    environment: Environment<'_>,
    windows: bool,
    working_directory: &Path,
) -> Result<PathBuf, HomeNotFound> {
    let home = user_home_in(environment, windows);
    if let Some(value) = environment(VIBE_HOME_ENV_VAR).filter(|value| !value.is_empty()) {
        let named = PathBuf::from(value);
        if windows && home.is_none() && home_relative_tail(&named, windows).is_some() {
            return Err(HomeNotFound);
        }
        return Ok(expand_home_with(&named, home.as_deref(), windows));
    }
    match home {
        Some(home) => Ok(home.join(".vibe")),
        None if windows => Err(HomeNotFound),
        None => Ok(working_directory.join(".vibe")),
    }
}
