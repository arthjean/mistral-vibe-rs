use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::atomic_file::{FileMode, write_atomically};
use crate::config::encode_document;
use crate::observability::{self, LogLevel};
use crate::sync::lock;

static FILE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone)]
pub struct CacheStore {
    path: PathBuf,
}

impl CacheStore {
    #[must_use]
    pub fn new(vibe_home: &Path) -> Self {
        Self {
            path: vibe_home.join("cache.toml"),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    #[must_use]
    pub fn read_section(&self, section: &str) -> toml::Table {
        let _guard = lock(&FILE_LOCK);
        match self
            .read_document()
            .and_then(|mut document| document.remove(section))
        {
            Some(toml::Value::Table(table)) => table,
            _ => toml::Table::new(),
        }
    }

    pub fn write_section(&self, section: &str, data: toml::Table) {
        let _guard = lock(&FILE_LOCK);
        let mut document = self.read_document().unwrap_or_default();
        let slot = document
            .entry(section)
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        if !slot.is_table() {
            *slot = toml::Value::Table(toml::Table::new());
        }
        if let toml::Value::Table(merged) = slot {
            merged.extend(data);
        }
        let written = self
            .path
            .parent()
            .map_or(Ok(()), fs::create_dir_all)
            .map_err(|error| error.to_string())
            .and_then(|()| {
                write_atomically(
                    &self.path,
                    "cache.toml",
                    encode_document(&document).as_bytes(),
                    FileMode::Private,
                )
                .map_err(|error| format!("{error:?}"))
            });
        if let Err(error) = written {
            observability::log(
                LogLevel::Debug,
                &format!(
                    "Failed to write cache file {}\n{error}",
                    self.path.display()
                ),
            );
        }
    }

    fn read_document(&self) -> Option<toml::Table> {
        toml::from_str(&fs::read_to_string(&self.path).ok()?).ok()
    }
}

#[cfg(test)]
mod cache_store_tests;
