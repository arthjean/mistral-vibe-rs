use std::fs;
use std::io;
use std::path::Path;

use crate::atomic_file::{FileMode, write_atomically};

fn declares(line: &str, key: &str) -> bool {
    let trimmed = line.trim();
    let candidate = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
    candidate
        .split_once('=')
        .is_some_and(|(name, _)| name.trim() == key)
}

fn render(key: &str, value: &str) -> String {
    format!("{key}='{}'", value.replace('\'', "\\'"))
}

fn write_contents(path: &Path, contents: &str) -> io::Result<()> {
    let original_mode = original_mode(path);
    write_atomically(path, "vibe-env", contents.as_bytes(), FileMode::Private)
        .map_err(|error| error.source)?;
    restore_mode(path, original_mode)
}

#[cfg(unix)]
fn original_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = fs::symlink_metadata(path).ok()?;
    metadata
        .is_file()
        .then(|| metadata.permissions().mode() & 0o777)
}

#[cfg(not(unix))]
fn original_mode(_path: &Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn restore_mode(path: &Path, mode: Option<u32>) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    match mode {
        Some(mode) => fs::set_permissions(path, fs::Permissions::from_mode(mode)),
        None => Ok(()),
    }
}

#[cfg(not(unix))]
fn restore_mode(_path: &Path, _mode: Option<u32>) -> io::Result<()> {
    Ok(())
}

pub fn write_env_file_key(path: &Path, key: &str, value: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let mut lines: Vec<String> = existing.lines().map(str::to_owned).collect();
    let mut replaced = false;
    for line in &mut lines {
        if declares(line, key) {
            *line = render(key, value);
            replaced = true;
            break;
        }
    }
    if !replaced {
        lines.push(render(key, value));
    }
    let mut contents = lines.join("\n");
    contents.push('\n');
    write_contents(path, &contents)
}

pub fn remove_env_file_key(path: &Path, key: &str) -> io::Result<()> {
    let existing = match fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let retained: Vec<&str> = existing
        .lines()
        .filter(|line| !declares(line, key))
        .collect();
    if retained.len() == existing.lines().count() {
        return Ok(());
    }
    let mut contents = retained.join("\n");
    if !contents.is_empty() {
        contents.push('\n');
    }
    write_contents(path, &contents)
}
