use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::atomic_file::{FileMode, write_atomically};
use crate::pycompat::{self, Dumps};

const STORED_AT_KEY: &str = "stored_at_timestamp";
const PAYLOAD_KEY: &str = "payload";

pub(crate) fn read_entries(path: &Path) -> Map<String, Value> {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| match value {
            Value::Object(entries) => Some(entries),
            _ => None,
        })
        .unwrap_or_default()
}

pub(crate) fn write_entries(path: &Path, staging: &str, entries: Map<String, Value>) -> bool {
    let text = pycompat::dumps(
        &Value::Object(entries),
        Dumps {
            separators: Some((",", ":")),
            ..Dumps::DEFAULT
        },
    );
    path.parent()
        .is_some_and(|parent| fs::create_dir_all(parent).is_ok())
        && write_atomically(path, staging, text.as_bytes(), FileMode::Private).is_ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TimedEntries {
    path: PathBuf,
    staging: &'static str,
    ttl_seconds: i64,
}

impl TimedEntries {
    pub(crate) fn new(path: PathBuf, staging: &'static str, ttl_seconds: i64) -> Self {
        Self {
            path,
            staging,
            ttl_seconds,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn payload(&self, key: &str, now: i64) -> Option<Map<String, Value>> {
        let entry = read_entries(&self.path).shift_remove(key)?;
        self.fresh_payload(entry, now)
    }

    pub(crate) fn payloads(&self, now: i64) -> impl Iterator<Item = Map<String, Value>> + '_ {
        read_entries(&self.path)
            .into_iter()
            .filter_map(move |(_, entry)| self.fresh_payload(entry, now))
    }

    pub(crate) fn store(&self, key: String, payload: Value, now: i64) {
        let mut entries = read_entries(&self.path);
        let mut entry = Map::new();
        entry.insert(STORED_AT_KEY.to_owned(), Value::from(now));
        entry.insert(PAYLOAD_KEY.to_owned(), payload);
        entries.insert(key, Value::Object(entry));
        write_entries(&self.path, self.staging, entries);
    }

    pub(crate) fn remove(&self, key: &str) {
        let mut entries = read_entries(&self.path);
        if entries.shift_remove(key).is_some() {
            write_entries(&self.path, self.staging, entries);
        }
    }

    fn fresh_payload(&self, entry: Value, now: i64) -> Option<Map<String, Value>> {
        let Value::Object(mut entry) = entry else {
            return None;
        };
        let stored_at = match entry.get(STORED_AT_KEY)? {
            Value::Bool(flag) => i64::from(*flag),
            Value::Number(number) => number.as_i64()?,
            _ => return None,
        };
        let Value::Object(payload) = entry.shift_remove(PAYLOAD_KEY)? else {
            return None;
        };
        let stale = i128::from(stored_at) <= i128::from(now) - i128::from(self.ttl_seconds);
        (!stale).then_some(payload)
    }
}
