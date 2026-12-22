use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::canonical::normalize_nfc;
use crate::platform::resolve_lenient;

pub const PLUGIN_ROOT_REF: &str = ".";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginPathRef {
    pub plugin: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("path {} resolves outside plugin {plugin:?}", path.display())]
pub struct PluginPathOutsideRoot {
    pub plugin: String,
    pub path: PathBuf,
}

pub fn plugin_path_ref(
    plugin: &str,
    root: &Path,
    target: &Path,
) -> Result<PluginPathRef, PluginPathOutsideRoot> {
    let resolved_root = resolve_lenient(root);
    let resolved_target = resolve_lenient(target);
    let Ok(relative) = resolved_target.strip_prefix(&resolved_root) else {
        return Err(PluginPathOutsideRoot {
            plugin: plugin.to_owned(),
            path: target.to_path_buf(),
        });
    };
    let relative = super::content::posix_relative(relative);
    Ok(PluginPathRef {
        plugin: normalize_nfc(plugin),
        path: if relative.is_empty() {
            PLUGIN_ROOT_REF.to_owned()
        } else {
            relative
        },
    })
}

#[must_use]
pub fn resolve_plugin_path(reference: &PluginPathRef, root: &Path) -> PathBuf {
    if reference.path == PLUGIN_ROOT_REF {
        return root.to_path_buf();
    }
    reference
        .path
        .split('/')
        .fold(root.to_path_buf(), |path, part| path.join(part))
}

pub fn resolve_strict(path: &Path) -> std::io::Result<PathBuf> {
    crate::platform::canonicalize(path)
}

#[must_use]
pub fn is_relative_to(path: &Path, root: &Path) -> bool {
    path.starts_with(root)
}

pub(super) fn exists_or_link(path: &Path) -> bool {
    path.exists() || is_symlink(path)
}

pub(super) fn is_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_symlink())
}

pub(super) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(super) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
