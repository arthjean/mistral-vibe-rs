use std::path::PathBuf;

pub(crate) use vibe_core::clock::{now_millis, now_seconds};

pub(crate) use vibe_core::platform::expand_home;

#[must_use]
pub(crate) fn vibe_home() -> PathBuf {
    let working_directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    vibe_core::platform::vibe_home_or_local(&working_directory)
}

#[cfg(test)]
mod host_tests;
