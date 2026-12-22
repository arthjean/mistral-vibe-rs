#![allow(
    dead_code,
    reason = "every integration binary compiles this module and uses a part of it"
)]

use std::path::{Path, PathBuf};
use std::process::Command;

pub mod test_root;

pub const WINDOWS_BASE: [&str; 7] = [
    "SystemRoot",
    "SystemDrive",
    "windir",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
];

pub trait FixtureEnvironment {
    fn env_clear_keeping_base(&mut self) -> &mut Self;

    fn env_home(&mut self, home: &Path) -> &mut Self;
}

impl FixtureEnvironment for Command {
    fn env_clear_keeping_base(&mut self) -> &mut Self {
        self.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default());
        if cfg!(windows) {
            for name in WINDOWS_BASE {
                if let Some(value) = std::env::var_os(name) {
                    self.env(name, value);
                }
            }
        }
        self
    }

    fn env_home(&mut self, home: &Path) -> &mut Self {
        self.env("HOME", home);
        if cfg!(windows) {
            self.env("USERPROFILE", home);
        }
        self
    }
}

pub struct HomeLayout {
    _root: tempfile::TempDir,
    pub profile: PathBuf,
    pub bash_home: PathBuf,
    pub project: PathBuf,
}

pub fn home_layout() -> HomeLayout {
    let root = tempfile::tempdir().expect("fixture root");
    let [profile, bash_home, project] =
        ["profile", "bash-home", "project"].map(|name| root.path().join(name));
    for directory in [&profile, &bash_home, &project] {
        std::fs::create_dir_all(directory).expect("fixture directory");
    }
    HomeLayout {
        _root: root,
        profile,
        bash_home,
        project,
    }
}

impl HomeLayout {
    pub fn profile_environment(&self) -> Vec<(&'static str, &Path)> {
        if cfg!(windows) {
            vec![("USERPROFILE", &self.profile), ("HOME", &self.bash_home)]
        } else {
            vec![("HOME", &self.profile)]
        }
    }
}

pub fn log_file(vibe_home: &Path) -> PathBuf {
    vibe_home.join("logs").join("vibe.log")
}

pub fn canonical(path: &Path) -> PathBuf {
    let resolved = vibe_core::platform::canonicalize(path).expect("the fixture path resolves");
    let text = resolved.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => resolved,
    }
}
