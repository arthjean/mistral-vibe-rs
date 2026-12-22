#![allow(
    dead_code,
    reason = "every test binary compiles this file and uses a part of it"
)]

use std::path::Path;

pub struct TestRoot(tempfile::TempDir);

pub fn tempdir() -> std::io::Result<TestRoot> {
    tempfile::tempdir().map(TestRoot)
}

impl TestRoot {
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        relax(self.0.path());
    }
}

pub fn relax(root: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let Ok(metadata) = std::fs::symlink_metadata(root) else {
            return;
        };
        if !metadata.is_dir() {
            return;
        }
        let mode = metadata.permissions().mode();
        if mode & 0o700 != 0o700 {
            let _ = std::fs::set_permissions(root, std::fs::Permissions::from_mode(mode | 0o700));
        }
        if let Ok(entries) = std::fs::read_dir(root) {
            for entry in entries.flatten() {
                relax(&entry.path());
            }
        }
    }
    #[cfg(not(unix))]
    let _ = root;
}
