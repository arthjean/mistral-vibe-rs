use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::workspace::text_file::decode;

const PROMPTS_DIRECTORY: &str = "prompts";

const MODULE_EXTENSION: &str = "py";

#[derive(Debug, Clone, Copy)]
pub struct SearchInputs<'a> {
    pub configured: &'a [String],
    pub projects: &'a [PathBuf],
    pub user: &'a [PathBuf],
    pub user_home: Option<&'a Path>,
    pub working_directory: &'a Path,
}

#[must_use]
pub fn search_paths(inputs: &SearchInputs<'_>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = inputs
        .configured
        .iter()
        .map(|entry| crate::skills::anchor(entry, inputs.user_home, inputs.working_directory))
        .collect();
    candidates.extend(inputs.projects.iter().cloned());
    candidates.extend(inputs.user.iter().cloned());

    let mut unique: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        let resolved = crate::platform::canonicalize(&candidate).unwrap_or(candidate);
        if !unique.contains(&resolved) {
            unique.push(resolved);
        }
    }
    unique
}

#[must_use]
pub fn prompts_dir(entry: &Path) -> Option<PathBuf> {
    if entry.is_dir() {
        return Some(entry.join(PROMPTS_DIRECTORY));
    }
    if entry
        .extension()
        .is_some_and(|extension| extension == MODULE_EXTENSION)
    {
        return entry.parent().map(|parent| parent.join(PROMPTS_DIRECTORY));
    }
    None
}

#[must_use]
pub fn read_overrides(roots: &[PathBuf]) -> BTreeMap<String, String> {
    let mut overrides = BTreeMap::new();
    for root in roots {
        let Some(prompts) = prompts_dir(root) else {
            continue;
        };
        let Ok(entries) = std::fs::read_dir(&prompts) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
            .collect();
        files.sort();
        for file in files {
            let Some(stem) = file.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            let Ok(bytes) = std::fs::read(&file) else {
                continue;
            };
            let text = decode(&bytes).text;
            if text.trim().is_empty() {
                continue;
            }
            overrides.insert(stem.to_owned(), text);
        }
    }
    overrides
}

pub trait DescriptionSource: Send + Sync + fmt::Debug {
    fn overrides(&self) -> BTreeMap<String, String>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirectoryDescriptions {
    roots: Vec<PathBuf>,
}

impl DirectoryDescriptions {
    #[must_use]
    pub const fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }
}

impl DescriptionSource for DirectoryDescriptions {
    fn overrides(&self) -> BTreeMap<String, String> {
        read_overrides(&self.roots)
    }
}

#[cfg(test)]
mod descriptions_tests;

#[cfg(test)]
mod descriptions_parity_tests;
