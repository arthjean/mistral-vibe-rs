use std::fs;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use toml::Table;

use crate::clock::now_seconds_signed;
use crate::credential_cache::TimedEntries;

use super::manager::hash_api_key;
use super::models::EvalResponse;
use super::session::{CredentialSource, experiments_allowed, mistral_provider_and_api_key};

pub const EVAL_CACHE_FILE_NAME: &str = "experiment_eval_cache.json";

pub const EVAL_CACHE_TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvalCache {
    entries: TimedEntries,
}

impl EvalCache {
    #[must_use]
    pub fn new(vibe_home: &Path) -> Self {
        let ttl_seconds = i64::try_from(EVAL_CACHE_TTL.as_secs()).unwrap_or(i64::MAX);
        Self {
            entries: TimedEntries::new(
                vibe_home.join(EVAL_CACHE_FILE_NAME),
                "eval-cache",
                ttl_seconds,
            ),
        }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        self.entries.path()
    }

    #[must_use]
    pub fn load(&self, effective: &Table, credentials: &CredentialSource) -> Option<EvalResponse> {
        self.load_at(effective, credentials, now_seconds_signed())
    }

    #[must_use]
    pub fn load_at(
        &self,
        effective: &Table,
        credentials: &CredentialSource,
        now: i64,
    ) -> Option<EvalResponse> {
        let key = cache_key(effective, credentials)?;
        let payload = self.entries.payload(&key, now)?;
        serde_json::from_value(Value::Object(payload)).ok()
    }

    pub fn store(
        &self,
        effective: &Table,
        credentials: &CredentialSource,
        response: &EvalResponse,
    ) {
        self.store_at(effective, credentials, response, now_seconds_signed());
    }

    pub fn store_at(
        &self,
        effective: &Table,
        credentials: &CredentialSource,
        response: &EvalResponse,
        now: i64,
    ) {
        let Some(key) = cache_key(effective, credentials) else {
            return;
        };
        let Ok(payload) = serde_json::to_value(response) else {
            return;
        };
        self.entries.store(key, payload, now);
    }

    pub fn clear(&self) {
        drop(fs::remove_file(self.entries.path()));
    }

    #[must_use]
    pub fn rollout_variant(&self, feature: &str) -> Option<String> {
        self.rollout_variant_at(feature, now_seconds_signed())
    }

    #[must_use]
    pub fn rollout_variant_at(&self, feature: &str, now: i64) -> Option<String> {
        let response = self.entries.payloads(now).find_map(|payload| {
            let response: EvalResponse = serde_json::from_value(Value::Object(payload)).ok()?;
            response.feature(feature).is_some().then_some(response)
        })?;
        match response.feature(feature)?.resolved_value() {
            Value::String(variant) => Some(variant.clone()),
            _ => None,
        }
    }
}

fn cache_key(effective: &Table, credentials: &CredentialSource) -> Option<String> {
    if !experiments_allowed(effective) {
        return None;
    }
    let (_, api_key) = mistral_provider_and_api_key(effective, credentials)?;
    Some(hash_api_key(&api_key))
}
