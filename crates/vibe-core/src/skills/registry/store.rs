use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::models::RegistrySkillItem;
use crate::skills::parser::{implicit_tag, parse_skill_markdown};

const REGISTRY_SOURCE: &str = "ai-registry";

const DISABLE_MODEL_INVOCATION: &str = "disable-model-invocation";

#[must_use]
pub fn cache_dir(vibe_home: &Path) -> PathBuf {
    vibe_home.join("skills-registry-cache")
}

#[must_use]
pub fn store_root(vibe_home: &Path) -> PathBuf {
    cache_dir(vibe_home).join("store")
}

#[must_use]
pub fn is_materialized(root: &Path, skill_id: &str, version: i64) -> bool {
    skill_dir(root, skill_id, version).is_ok_and(|directory| directory.join("SKILL.md").is_file())
}

const RESERVED_ENTRYPOINTS: [&str; 2] = ["skill.md", "skills.md"];

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("the registry skill id {0:?} is not a plain path component")]
    UnsafeId(String),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn skill_root(root: &Path, skill_id: &str) -> Result<PathBuf, StoreError> {
    if !is_plain_component(skill_id) {
        return Err(StoreError::UnsafeId(skill_id.to_owned()));
    }
    let resolved = crate::platform::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    Ok(resolved.join(skill_id))
}

pub(crate) fn is_plain_component(id: &str) -> bool {
    if id.is_empty() || id == "." || id == ".." {
        return false;
    }
    let mut components = Path::new(id).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(first)), None) if first == OsStr::new(id)
    )
}

pub fn skill_dir(root: &Path, skill_id: &str, version: i64) -> Result<PathBuf, StoreError> {
    Ok(skill_root(root, skill_id)?.join(version.to_string()))
}

pub fn latest_materialized(root: &Path, skill_id: &str) -> Result<Option<i64>, StoreError> {
    let id_dir = skill_root(root, skill_id)?;
    if !id_dir.is_dir() {
        return Ok(None);
    }
    let mut latest = None;
    for entry in id_dir.read_dir()?.flatten() {
        if !entry.path().join("SKILL.md").is_file() {
            continue;
        }
        let Ok(version) = entry.file_name().to_string_lossy().parse::<i64>() else {
            continue;
        };
        latest = Some(latest.map_or(version, |known: i64| known.max(version)));
    }
    Ok(latest)
}

pub fn materialize(
    root: &Path,
    item: &RegistrySkillItem,
    name: &str,
) -> Result<Option<PathBuf>, StoreError> {
    materialize_with(root, item, name, &write_assets)
}

pub(crate) fn materialize_with(
    root: &Path,
    item: &RegistrySkillItem,
    name: &str,
    write_assets_fn: &dyn Fn(&Path, &RegistrySkillItem) -> io::Result<()>,
) -> Result<Option<PathBuf>, StoreError> {
    let dest = skill_dir(root, &item.skill_id, item.version)?;
    let body = strip_frontmatter(&item.skill.skill_body).trim().to_owned();
    if body.is_empty() {
        let _ = fs::remove_dir_all(&dest);
        return Ok(None);
    }

    let parent = dest
        .parent()
        .ok_or_else(|| io::Error::other("the version directory has a parent"))?;
    fs::create_dir_all(parent)?;
    let suffix = crate::session_id::generate_session_id(None);
    let dest_name = dest.file_name().unwrap_or_default().to_string_lossy();
    let staging = parent.join(format!(".{dest_name}.tmp-{suffix}"));
    let backup = parent.join(format!(".{dest_name}.bak-{suffix}"));
    fs::create_dir(&staging)?;
    let built = fs::write(
        staging.join("SKILL.md"),
        build_skill_markdown(name, item, &body),
    )
    .and_then(|()| write_assets_fn(&staging, item));
    if let Err(error) = built {
        let _ = fs::remove_dir_all(&staging);
        return Err(error.into());
    }

    let had_previous = dest.exists();
    if had_previous {
        fs::rename(&dest, &backup)?;
    }
    if let Err(error) = fs::rename(&staging, &dest) {
        let _ = fs::remove_dir_all(&staging);
        if had_previous {
            let _ = fs::rename(&backup, &dest);
        }
        return Err(error.into());
    }
    if had_previous {
        let _ = fs::remove_dir_all(&backup);
    }
    Ok(Some(dest))
}

pub(crate) fn fallback_description(name: &str) -> String {
    format!("Registry skill '{name}' published without a description.")
}

fn build_skill_markdown(name: &str, item: &RegistrySkillItem, body: &str) -> String {
    let resolved = item.resolved_description();
    let description = if resolved.is_empty() {
        fallback_description(name)
    } else {
        resolved
    };
    let policy = parse_skill_markdown(&item.skill.skill_body)
        .ok()
        .and_then(|(frontmatter, _)| invocation_policy(&frontmatter))
        .unwrap_or_default();
    format!(
        "---\nname: {}\ndescription: {}\nmetadata:\n  source: {}\n  skill_id: {}\n  version: {}\n{policy}---\n\n{body}\n",
        yaml_scalar(name),
        yaml_scalar(&description),
        yaml_scalar(REGISTRY_SOURCE),
        yaml_scalar(&item.skill_id),
        yaml_scalar(&item.version.to_string()),
    )
}

fn invocation_policy(frontmatter: &serde_json::Map<String, serde_json::Value>) -> Option<String> {
    frontmatter
        .get(DISABLE_MODEL_INVOCATION)
        .and_then(serde_json::Value::as_bool)
        .map(|disabled| format!("{DISABLE_MODEL_INVOCATION}: {disabled}\n"))
}

fn strip_frontmatter(body: &str) -> String {
    if !body.trim_start().starts_with("---") {
        return body.to_owned();
    }
    match parse_skill_markdown(body) {
        Ok((_frontmatter, markdown)) => markdown,
        Err(_) => body.to_owned(),
    }
}

fn write_assets(dest: &Path, item: &RegistrySkillItem) -> io::Result<()> {
    let base = crate::platform::canonicalize(dest).unwrap_or_else(|_| dest.to_path_buf());
    for (raw_path, asset) in &item.skill.skill_assets {
        let Some(target) = safe_dest(&base, raw_path) else {
            continue;
        };
        let Some(content) = asset.to_bytes() else {
            continue;
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, content)?;
        #[cfg(unix)]
        if asset.is_executable {
            use std::os::unix::fs::PermissionsExt as _;
            let mut permissions = fs::metadata(&target)?.permissions();
            permissions.set_mode(permissions.mode() | 0o100);
            fs::set_permissions(&target, permissions)?;
        }
    }
    Ok(())
}

fn safe_dest(base: &Path, raw_path: &str) -> Option<PathBuf> {
    let cleaned = raw_path.trim();
    if cleaned.is_empty() {
        return None;
    }
    let target = normalize(&base.join(cleaned));
    if target == base || !target.starts_with(base) {
        return None;
    }
    if target.parent() == Some(base)
        && target.file_name().is_some_and(|name| {
            let folded = name.to_string_lossy().to_lowercase();
            RESERVED_ENTRYPOINTS.contains(&folded.as_str())
        })
    {
        return None;
    }
    Some(target)
}

fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                normalized.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

pub fn export_local(
    root: &Path,
    skill_id: &str,
    version: i64,
    target: &Path,
) -> Result<(), StoreError> {
    copy_tree(&skill_dir(root, skill_id, version)?, target)?;
    let skill_file = target.join("SKILL.md");
    let text = fs::read_to_string(&skill_file)?;
    let Ok((frontmatter, body)) = parse_skill_markdown(&text) else {
        return Ok(());
    };
    let name = frontmatter
        .get("name")
        .and_then(serde_json::Value::as_str)
        .filter(|name| !name.is_empty())
        .map_or_else(
            || {
                target
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            },
            ToOwned::to_owned,
        );
    let description = frontmatter
        .get("description")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    let policy = invocation_policy(&frontmatter).unwrap_or_default();
    fs::write(
        &skill_file,
        format!(
            "---\nname: {}\ndescription: {}\n{policy}---\n\n{}\n",
            yaml_scalar(&name),
            yaml_scalar(description),
            body.trim(),
        ),
    )?;
    Ok(())
}

fn copy_tree(source: &Path, target: &Path) -> io::Result<()> {
    fs::create_dir_all(target)?;
    for entry in source.read_dir()?.flatten() {
        let destination = target.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &destination)?;
        } else {
            fs::copy(entry.path(), &destination)?;
        }
    }
    Ok(())
}

pub fn prune(
    root: &Path,
    active: &BTreeSet<(String, i64)>,
    recheck: Option<&dyn Fn() -> BTreeSet<(String, i64)>>,
) -> Result<(), StoreError> {
    if !root.is_dir() {
        return Ok(());
    }
    let active_ids = active
        .iter()
        .map(|(id, _)| id.as_str())
        .collect::<BTreeSet<_>>();
    let mut claimed: Option<BTreeSet<(String, i64)>> = None;
    let mut is_claimed = |target: &(String, i64)| match recheck {
        None => false,
        Some(recheck) => claimed.get_or_insert_with(recheck).contains(target),
    };
    for id_entry in root.read_dir()?.flatten() {
        let id_dir = id_entry.path();
        let id = id_entry.file_name().to_string_lossy().into_owned();
        if !id_dir.is_dir() || !active_ids.contains(id.as_str()) {
            continue;
        }
        for version_entry in id_dir.read_dir()?.flatten() {
            let version_dir = version_entry.path();
            if !version_dir.is_dir() {
                continue;
            }
            let Ok(version) = version_entry.file_name().to_string_lossy().parse::<i64>() else {
                continue;
            };
            let target = (id.clone(), version);
            if !active.contains(&target) && !is_claimed(&target) {
                let _ = fs::remove_dir_all(&version_dir);
            }
        }
        if id_dir
            .read_dir()
            .is_ok_and(|mut entries| entries.next().is_none())
        {
            let _ = fs::remove_dir(&id_dir);
        }
    }
    Ok(())
}

fn yaml_scalar(value: &str) -> String {
    if value.is_empty() {
        return "''".to_owned();
    }
    if value.chars().any(|character| character.is_control()) {
        let mut quoted = String::from('"');
        for character in value.chars() {
            match character {
                '"' => quoted.push_str("\\\""),
                '\\' => quoted.push_str("\\\\"),
                '\n' => quoted.push_str("\\n"),
                '\t' => quoted.push_str("\\t"),
                '\r' => quoted.push_str("\\r"),
                other if other.is_control() => {
                    quoted.push_str(&format!("\\x{:02x}", other as u32));
                }
                other => quoted.push(other),
            }
        }
        quoted.push('"');
        return quoted;
    }
    if is_plain_safe(value) {
        return value.to_owned();
    }
    format!("'{}'", value.replace('\'', "''"))
}

fn is_plain_safe(value: &str) -> bool {
    let first = value.chars().next().unwrap_or_default();
    let last = value.chars().last().unwrap_or_default();
    if first.is_whitespace() || last.is_whitespace() {
        return false;
    }
    if "?:,[]{}#&*!|>'\"%@`".contains(first) {
        return false;
    }
    if first == '-' && value.chars().nth(1).is_none_or(char::is_whitespace) {
        return false;
    }
    if value.contains(": ") || value.ends_with(':') || value.contains(" #") {
        return false;
    }
    implicit_tag(value).is_none()
}

#[cfg(test)]
mod store_tests;
