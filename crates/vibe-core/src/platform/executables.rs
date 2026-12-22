use std::path::{Path, PathBuf};

const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

#[must_use]
pub fn executable_names(name: &str) -> Vec<String> {
    if !cfg!(windows) || Path::new(name).extension().is_some() {
        return vec![name.to_owned()];
    }
    std::env::var("PATHEXT")
        .ok()
        .filter(|extensions| !extensions.is_empty())
        .as_deref()
        .unwrap_or(DEFAULT_PATHEXT)
        .split(';')
        .filter(|extension| !extension.is_empty())
        .map(|extension| format!("{name}{}", extension.to_lowercase()))
        .collect()
}

#[must_use]
pub fn path_candidates(name: &str) -> Vec<PathBuf> {
    let names = executable_names(name);
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(strip_quotes)
        .flat_map(|entry| names.iter().map(move |name| entry.join(name)))
        .collect()
}

#[must_use]
pub fn find_executable(name: &str) -> Option<PathBuf> {
    path_candidates(name)
        .into_iter()
        .find(|candidate| is_executable_file(candidate))
}

#[must_use]
pub fn is_executable_file(path: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        metadata.is_file()
    }
}

fn strip_quotes(entry: PathBuf) -> PathBuf {
    let text = entry.to_string_lossy();
    match text
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
    {
        Some(inner) => PathBuf::from(inner),
        None => entry,
    }
}

#[cfg(test)]
mod executables_tests;
