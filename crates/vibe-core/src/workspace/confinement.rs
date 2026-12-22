use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use cap_std::ambient_authority;
use cap_std::fs::Dir;

use super::{Workspace, WorkspaceError};
use crate::platform::{expand_home, resolve_lenient};

impl Workspace {
    pub(crate) fn located(
        &self,
        requested: &Path,
        must_exist: bool,
    ) -> Result<PathBuf, WorkspaceError> {
        let expanded = expand_home(requested);
        let absolute = if expanded.is_absolute() {
            expanded
        } else {
            self.canonical_root.join(expanded)
        };
        let resolved = resolve_lenient(&absolute);
        if must_exist && let Err(source) = std::fs::metadata(&resolved) {
            return Err(WorkspaceError::Io {
                path: requested.to_path_buf(),
                source,
            });
        }
        Ok(match resolved.strip_prefix(&self.canonical_root) {
            Ok(inside) if inside.as_os_str().is_empty() => PathBuf::from("."),
            Ok(inside) => inside.to_path_buf(),
            Err(_) => resolved,
        })
    }

    pub(super) fn dir_for(&self, located: &Path) -> Result<(Arc<Dir>, PathBuf), WorkspaceError> {
        if !located.is_absolute() {
            return Ok((self.directory.clone(), located.to_path_buf()));
        }
        let mut anchor = PathBuf::new();
        let mut below = PathBuf::new();
        for component in located.components() {
            match component {
                Component::Prefix(_) | Component::RootDir => anchor.push(component.as_os_str()),
                other => below.push(other.as_os_str()),
            }
        }
        let directory = Dir::open_ambient_dir(&anchor, ambient_authority()).map_err(|source| {
            WorkspaceError::Io {
                path: anchor.clone(),
                source,
            }
        })?;
        if below.as_os_str().is_empty() {
            below.push(".");
        }
        Ok((Arc::new(directory), below))
    }

    pub(super) fn confined(
        &self,
        requested: &Path,
        must_exist: bool,
    ) -> Result<PathBuf, WorkspaceError> {
        let lexical = if requested.is_absolute() {
            requested
                .strip_prefix(&self.canonical_root)
                .map_err(|_| WorkspaceError::OutsideRoot(requested.to_path_buf()))?
                .to_path_buf()
        } else {
            requested.to_path_buf()
        };
        if lexical.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(WorkspaceError::OutsideRoot(requested.to_path_buf()));
        }
        let relative = if must_exist || self.directory.metadata(&lexical).is_ok() {
            self.directory
                .canonicalize(&lexical)
                .map_err(|source| WorkspaceError::Io {
                    path: lexical.clone(),
                    source,
                })?
        } else {
            let mut remainder = Vec::new();
            let mut cursor = lexical.as_path();
            loop {
                let parent = match cursor.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => parent,
                    _ => Path::new("."),
                };
                let file_name = cursor
                    .file_name()
                    .ok_or_else(|| WorkspaceError::OutsideRoot(requested.to_path_buf()))?;
                remainder.push(file_name.to_os_string());
                if parent == Path::new(".") || self.directory.metadata(parent).is_ok() {
                    let canonical_parent =
                        self.directory.canonicalize(parent).map_err(|source| {
                            WorkspaceError::Io {
                                path: parent.to_path_buf(),
                                source,
                            }
                        })?;
                    break remainder
                        .iter()
                        .rev()
                        .fold(canonical_parent, |resolved, component| {
                            resolved.join(component)
                        });
                }
                cursor = parent;
            }
        };
        if relative.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(WorkspaceError::OutsideRoot(requested.to_path_buf()));
        }
        Ok(relative)
    }
}
