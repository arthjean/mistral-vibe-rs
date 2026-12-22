use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use sha1::{Digest, Sha1};

use super::store;
use crate::atomic_file::{FileMode, write_atomically};
use crate::platform::resolve_lenient;

pub const GLOBAL_KEY: &str = "global";

#[must_use]
pub fn repo_key(roots: &[PathBuf]) -> String {
    if roots.is_empty() {
        return GLOBAL_KEY.to_owned();
    }
    let mut parts = roots
        .iter()
        .map(|root| resolve_lenient(root).to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    parts.sort();
    crate::text::hex_encode(&Sha1::digest(parts.join("\n").as_bytes()))
}

#[must_use]
pub fn ledger_root(vibe_home: &Path) -> PathBuf {
    store::cache_dir(vibe_home).join("ledger")
}

pub fn record(vibe_home: &Path, key: &str, active: &BTreeSet<(String, i64)>) -> io::Result<()> {
    let root = ledger_root(vibe_home);
    let target = root.join(format!("{key}.txt"));
    if active.is_empty() {
        return match fs::remove_file(&target) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    fs::create_dir_all(&root)?;
    let mut lines = active
        .iter()
        .map(|(skill_id, version)| format!("{skill_id}@{version}"))
        .collect::<Vec<_>>();
    lines.sort();
    write_atomically(&target, key, lines.join("\n").as_bytes(), FileMode::Private)
        .map_err(|error| error.source)
}

#[must_use]
pub fn union(vibe_home: &Path) -> BTreeSet<(String, i64)> {
    let mut out = BTreeSet::new();
    let Ok(entries) = fs::read_dir(ledger_root(vibe_home)) else {
        return out;
    };
    let mut records = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "txt"))
        .collect::<Vec<_>>();
    records.sort();
    for path in records {
        let Ok(body) = fs::read_to_string(&path) else {
            continue;
        };
        for line in body.lines() {
            let Some((skill_id, version)) = line.trim().rsplit_once('@') else {
                continue;
            };
            if skill_id.is_empty()
                || version.is_empty()
                || !version.chars().all(|character| character.is_ascii_digit())
            {
                continue;
            }
            if let Ok(version) = version.parse::<i64>() {
                out.insert((skill_id.to_owned(), version));
            }
        }
    }
    out
}
