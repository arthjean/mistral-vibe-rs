use std::fs;
use std::path::{Path, PathBuf};

use super::command_policy::analyze_command_policy;

const FALSE_VALUES: [&str; 5] = ["", "0", "false", "no", "off"];

fn git_config_paths(cwd: &Path) -> Vec<PathBuf> {
    for directory in cwd.ancestors() {
        let marker = directory.join(".git");
        if marker.is_dir() {
            return vec![marker.join("config"), marker.join("config.worktree")];
        }
        if directory.join("HEAD").is_file()
            && directory.join("config").is_file()
            && directory.join("objects").is_dir()
            && directory.join("refs").is_dir()
        {
            return vec![directory.join("config"), directory.join("config.worktree")];
        }
        if !marker.is_file() {
            continue;
        }
        let Ok(contents) = fs::read_to_string(&marker) else {
            return Vec::new();
        };
        let Some((prefix, value)) = contents.trim().split_once(':') else {
            return Vec::new();
        };
        if !prefix.eq_ignore_ascii_case("gitdir") {
            return Vec::new();
        }
        let mut git_dir = crate::platform::expand_home(Path::new(value.trim()));
        if !git_dir.is_absolute() {
            git_dir = directory.join(git_dir);
        }
        let common_dir = match fs::read_to_string(git_dir.join("commondir")) {
            Ok(common) => {
                let common = PathBuf::from(common.trim());
                if common.is_absolute() {
                    common
                } else {
                    git_dir.join(common)
                }
            }
            Err(_) => git_dir.clone(),
        };
        return vec![common_dir.join("config"), git_dir.join("config.worktree")];
    }
    Vec::new()
}

pub(crate) fn git_repository_identity(cwd: &Path) -> Option<String> {
    let paths = git_config_paths(cwd);
    let git_dir = paths.last()?.parent()?.to_path_buf();
    let resolved = crate::platform::resolve_lenient(&git_dir);
    Some(resolved.to_string_lossy().into_owned())
}

type ConfigEntry = (String, String, String);

fn git_config_entries(cwd: &Path) -> Vec<ConfigEntry> {
    let mut entries = Vec::new();
    for path in git_config_paths(cwd) {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let mut section = String::new();
        for raw in crate::pycompat::splitlines(&text, false) {
            let line = raw.trim().trim_start_matches('\u{feff}');
            if line.is_empty() || line.starts_with(['#', ';']) {
                continue;
            }
            if let Some(header) = line.strip_prefix('[')
                && let Some(end) = header.find(']')
            {
                section = header[..end]
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .split('.')
                    .next()
                    .unwrap_or_default()
                    .to_lowercase();
                continue;
            }
            if let Some((key, value)) = config_entry(line) {
                entries.push((section.clone(), key.to_lowercase(), value));
            }
        }
    }
    entries
}

fn config_entry(line: &str) -> Option<(String, String)> {
    let mut characters = line.char_indices();
    let (_, first) = characters.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let key_end = characters
        .find(|(_, character)| !(character.is_ascii_alphanumeric() || *character == '-'))
        .map_or(line.len(), |(index, _)| index);
    let key = &line[..key_end];
    let rest = line[key_end..].trim_start();
    if rest.is_empty() {
        return Some((key.to_owned(), "true".to_owned()));
    }
    let value = match rest.strip_prefix('=')?.trim() {
        "" => "true",
        value => value,
    };
    Some((key.to_owned(), value.trim_matches('"').to_owned()))
}

fn is_active(value: &str) -> bool {
    !FALSE_VALUES.contains(&value.to_lowercase().as_str())
}

pub(crate) fn git_repository_requires_approval(tokens: &[String], cwd: &Path) -> bool {
    let policy = analyze_command_policy(tokens);
    let Some(subcommand) = tokens.get(1).filter(|_| policy.inspect_git_repository) else {
        return false;
    };
    let subcommand = subcommand.to_lowercase();
    let entries = git_config_entries(cwd);
    let active = |section: &str, keys: &[&str]| {
        entries.iter().any(|(entry_section, key, value)| {
            entry_section == section && keys.contains(&key.as_str()) && is_active(value)
        })
    };
    if entries
        .iter()
        .any(|(section, _, _)| section == "include" || section == "includeif")
        || active("core", &["pager"])
        || active("pager", &[subcommand.as_str()])
    {
        return true;
    }
    if (subcommand == "diff" || subcommand == "status")
        && (active("core", &["fsmonitor"]) || active("filter", &["clean", "process"]))
    {
        return true;
    }
    if ["diff", "log", "status"].contains(&subcommand.as_str())
        && active("diff", &["command", "external", "textconv"])
    {
        return true;
    }
    subcommand == "log" && (active("merge", &["driver"]) || active("gpg", &["program"]))
}

#[cfg(test)]
mod repository_tests;
