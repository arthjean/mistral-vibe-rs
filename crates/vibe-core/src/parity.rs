use std::path::{Path, PathBuf};

pub const REFERENCE_COMMIT: &str = "c96a6dbb34d34f8a868b3f67b279ecabbf1aa616";

pub const PREVIOUS_COMMIT: &str = "";

#[must_use]
pub fn pin_commits() -> Vec<&'static str> {
    std::iter::once(REFERENCE_COMMIT)
        .chain((!PREVIOUS_COMMIT.is_empty()).then_some(PREVIOUS_COMMIT))
        .collect()
}

#[must_use]
pub fn is_pin_commit(commit: &str) -> bool {
    pin_commits().contains(&commit)
}

pub const REFERENCE_VERSION: &str = "3.1.0";

pub const REFERENCE_ROOT: &str = "/home/arthur/dev/mistral-vibe";

pub const REFERENCE_VARIABLE: &str = "VIBE_REFERENCE";

#[must_use]
pub fn reference_root() -> PathBuf {
    std::env::var_os(REFERENCE_VARIABLE)
        .map_or_else(|| PathBuf::from(REFERENCE_ROOT), PathBuf::from)
}

#[must_use]
pub fn pinned_interpreter(root: &Path) -> Option<PathBuf> {
    [
        root.join(".venv/bin/python"),
        root.join(".venv/Scripts/python.exe"),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

#[cfg(any(test, feature = "parity-replay"))]
pub mod debt;
#[cfg(any(test, feature = "parity-replay"))]
pub mod figures;
#[cfg(any(test, feature = "parity-replay"))]
pub mod live;
#[cfg(any(test, feature = "parity-replay"))]
pub mod manifest;
#[cfg(any(test, feature = "parity-replay"))]
pub mod replay;
#[cfg(any(test, feature = "parity-replay"))]
pub mod sensitivity;

#[cfg(test)]
mod capture_guard_tests;
#[cfg(test)]
mod census_tests;
#[cfg(test)]
mod host_env_tests;
#[cfg(test)]
mod import_rules_tests;
#[cfg(test)]
mod ledger_tests;
#[cfg(test)]
mod licensing_tests;
#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod manifest_tests;
#[cfg(test)]
mod normalization_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod repin_tests;
#[cfg(test)]
mod scorecard_tests;
#[cfg(test)]
mod workflow_tests;
