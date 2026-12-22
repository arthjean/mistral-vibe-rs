use std::path::{Component, Path, PathBuf};

use super::git::GitRepo;
use super::{ManagedRoot, WorktreeError, managed_bucket_name};
use crate::platform::resolve_lenient;
use crate::pycompat;

const INVALID_NAME_CHARACTERS: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

const RESERVED_DEVICE_NAMES: [&str; 25] = [
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$", "COM1", "COM2", "COM3", "COM4",
    "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7",
    "LPT8", "LPT9",
];

#[cfg(test)]
pub(super) fn managed_worktree_root(
    vibe_home: &Path,
    repo_root: &Path,
    common_git_dir: &Path,
) -> Result<PathBuf, WorktreeError> {
    managed_worktree_root_in(
        &ManagedRoot::for_vibe_home(vibe_home),
        repo_root,
        common_git_dir,
    )
}

pub(super) fn managed_worktree_root_in(
    managed: &ManagedRoot,
    repo_root: &Path,
    common_git_dir: &Path,
) -> Result<PathBuf, WorktreeError> {
    let bucket = managed_bucket_name(repo_root, common_git_dir);
    let target = resolve_lenient(&managed.path.join(bucket));
    if target.starts_with(&managed.path) {
        Ok(target)
    } else {
        Err(WorktreeError::ManagedRootEscape {
            target,
            managed_root: managed.path.clone(),
        })
    }
}

pub(super) fn target_cwd(
    root: &Path,
    relative_base: &Path,
    name: &str,
) -> Result<PathBuf, WorktreeError> {
    let root = resolve_lenient(root);
    let path = root.join(relative_base);
    let resolved = crate::platform::canonicalize(&path).map_err(|_| {
        WorktreeError::failed(
            name,
            format!(
                "worktree path `{}` does not exist after checkout",
                path.display()
            ),
        )
    })?;
    if !resolved.is_dir() {
        return Err(WorktreeError::failed(
            name,
            format!("worktree path `{}` is not a directory", path.display()),
        ));
    }
    if !resolved.starts_with(&root) {
        return Err(WorktreeError::failed(
            name,
            format!(
                "worktree path `{}` resolves outside worktree `{}`",
                path.display(),
                root.display()
            ),
        ));
    }
    if resolved != normalized(&path) {
        return Err(WorktreeError::failed(
            name,
            format!(
                "worktree path `{}` is reached through a symbolic link to `{}`",
                path.display(),
                resolved.display()
            ),
        ));
    }
    let mut current = resolved.clone();
    while current != root {
        let marker = current.join(".git");
        if marker.exists() || marker.is_symlink() {
            return Err(WorktreeError::failed(
                name,
                format!(
                    "worktree path `{}` belongs to a different git repository",
                    resolved.display()
                ),
            ));
        }
        let Some(parent) = current.parent().map(Path::to_path_buf) else {
            break;
        };
        current = parent;
    }
    Ok(resolved)
}

fn normalized(path: &Path) -> PathBuf {
    path.components()
        .filter(|component| !matches!(component, Component::CurDir))
        .collect()
}

pub(super) fn has_linked_path_component(path: &Path) -> bool {
    let mut current = PathBuf::new();
    let mut anchored = false;
    let mut skipped_first = false;
    for component in path.components() {
        if matches!(component, Component::Prefix(_) | Component::RootDir) {
            anchored = true;
            current.push(component.as_os_str());
            continue;
        }
        current.push(component.as_os_str());
        if anchored && !skipped_first {
            skipped_first = true;
            continue;
        }
        if current.is_symlink() {
            return true;
        }
    }
    false
}

pub(super) fn validate_existing_worktree(
    target: &Path,
    expected_branch: &str,
    expected_common_git_dir: &Path,
) -> Result<(), WorktreeError> {
    validate_listed_worktree(target)?;
    let name = target
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    let repo = GitRepo::at(target)?;
    let inspect = |error: WorktreeError| {
        WorktreeError::failed(
            &name,
            format!("failed to inspect `{}`: {error}", target.display()),
        )
    };
    let actual_common = repo.resolve_git_dir(
        &repo
            .stdout(["rev-parse", "--git-common-dir"], &name)
            .map_err(inspect)?,
    )?;
    if actual_common != expected_common_git_dir {
        return Err(WorktreeError::failed(
            &name,
            format!(
                "path `{}` belongs to a different git repository",
                target.display()
            ),
        ));
    }
    let actual_branch = repo
        .stdout(["rev-parse", "--abbrev-ref", "HEAD"], &name)
        .map_err(inspect)?;
    if actual_branch == "HEAD" || actual_branch != expected_branch {
        let actual = if actual_branch == "HEAD" {
            "detached HEAD"
        } else {
            actual_branch.as_str()
        };
        return Err(WorktreeError::failed(
            &name,
            format!(
                "path `{}` is checked out on `{actual}`, expected `{expected_branch}`",
                target.display()
            ),
        ));
    }
    Ok(())
}

pub(super) fn validate_listed_worktree(target: &Path) -> Result<(), WorktreeError> {
    let name = target
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    if has_linked_path_component(target) {
        return Err(WorktreeError::failed(
            &name,
            format!(
                "path `{}` crosses a symbolic link, which is not a stable git worktree path",
                target.display()
            ),
        ));
    }
    if !target.join(".git").is_file() {
        return Err(WorktreeError::failed(
            &name,
            format!(
                "`{}` is already present and is no git worktree",
                target.display()
            ),
        ));
    }
    Ok(())
}

pub(super) fn validate_worktree_name(name: &str) -> Result<(), WorktreeError> {
    if is_portable_worktree_name(name) {
        Ok(())
    } else {
        Err(WorktreeError::InvalidName)
    }
}

#[must_use]
pub fn is_portable_worktree_name(name: &str) -> bool {
    if name.is_empty() || matches!(name, "." | "..") {
        return false;
    }
    if name.ends_with(' ') || name.ends_with('.') || !name.chars().all(pycompat::isprintable) {
        return false;
    }
    if name.contains(INVALID_NAME_CHARACTERS) {
        return false;
    }
    let device = name.split('.').next().unwrap_or(name).to_uppercase();
    if RESERVED_DEVICE_NAMES.contains(&device.as_str()) {
        return false;
    }
    Path::new(name).components().count() == 1
}

#[cfg(test)]
pub(super) fn validate_branch_name(directory: &Path, branch: &str) -> Result<(), WorktreeError> {
    GitRepo::at(directory)?.validate_branch(branch)
}

pub(super) fn path_text(path: &Path) -> Result<&str, WorktreeError> {
    path.to_str().ok_or_else(|| {
        WorktreeError::failed(
            "path",
            format!("path `{}` is not valid UTF-8", path.display()),
        )
    })
}
