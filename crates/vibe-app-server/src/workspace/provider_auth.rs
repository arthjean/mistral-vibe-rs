use std::collections::BTreeMap;

use serde_json::{Value, json};
use toml::Value as TomlValue;
use vibe_core::config::{ConfigSnapshot, DotenvValues};
use vibe_core::pyurl::PyUrl;

use super::WorkspaceService;

const REDACTED: &str = "[redacted]";

impl WorkspaceService {
    pub fn provider_auth(&self) -> Result<Value, String> {
        let snapshot = self
            .config
            .load()
            .map_err(|error| format!("The configuration could not be read: {error}"))?;
        let environ = DotenvValues::global(&self.paths.vibe_home).environment();
        provider_auth_view(&snapshot, &environ)
            .ok_or_else(|| "The active model's provider could not be resolved".to_owned())
    }
}

pub(crate) fn provider_auth_view(
    snapshot: &ConfigSnapshot,
    environ: &BTreeMap<String, String>,
) -> Option<Value> {
    let alias = snapshot.config_view()["activeModel"]["alias"]
        .as_str()
        .map(ToOwned::to_owned)?;
    let provider = snapshot.active_provider()?;
    let text = |key: &str| {
        provider
            .get(key)
            .and_then(TomlValue::as_str)
            .unwrap_or_default()
    };
    let secrets = Some(text("api_key_env_var"))
        .filter(|variable| !variable.is_empty())
        .and_then(|variable| environ.get(variable))
        .filter(|value| !value.is_empty())
        .map(String::as_str)
        .into_iter()
        .collect::<Vec<_>>();
    let display_name = snapshot
        .active_model_display_name()
        .filter(|name| !name.is_empty())
        .unwrap_or(alias);
    Some(json!({
        "modelDisplayName": display_name,
        "providerName": text("name"),
        "apiBase": sanitize_api_base(text("api_base"), &secrets),
    }))
}

pub(crate) fn sanitize_api_base(api_base: &str, secrets: &[&str]) -> Option<String> {
    let parts = PyUrl::try_split(api_base).ok()?;
    let host = parts.hostname();
    let port = parts.port().ok()?;
    let mut netloc = host.clone().unwrap_or_default();
    if netloc.contains(':') {
        netloc = format!("[{netloc}]");
    }
    if let Some(port) = port {
        netloc = format!("{netloc}:{port}");
    }
    let destination = PyUrl {
        scheme: parts.scheme.clone(),
        netloc,
        path: parts.path.clone(),
        query: String::new(),
        fragment: String::new(),
    }
    .unsplit();
    if !matches!(parts.scheme.as_str(), "http" | "https") || host.is_none() {
        return None;
    }
    let destination = redact_secrets(&destination, secrets);
    (!destination.chars().any(char::is_control)).then_some(destination)
}

fn redact_secrets(value: &str, secrets: &[&str]) -> String {
    let mut ordered = secrets
        .iter()
        .copied()
        .filter(|secret| !secret.is_empty())
        .collect::<Vec<_>>();
    ordered.sort_by_key(|secret| std::cmp::Reverse(secret.chars().count()));
    let mut redacted = value.to_owned();
    for secret in ordered {
        let Ok(pattern) = regex::Regex::new(&format!("(?i){}", secret_pattern(secret))) else {
            continue;
        };
        redacted = pattern.replace_all(&redacted, REDACTED).into_owned();
    }
    redacted
}

fn secret_pattern(secret: &str) -> String {
    secret
        .chars()
        .map(|character| {
            let mut buffer = [0; 4];
            let encoded = character
                .encode_utf8(&mut buffer)
                .bytes()
                .map(|byte| format!("%{byte:02x}"))
                .collect::<String>();
            let mut alternatives = vec![regex::escape(character.encode_utf8(&mut buffer)), encoded];
            if character == ' ' {
                alternatives.push(r"\+".to_owned());
            }
            format!("(?:{})", alternatives.join("|"))
        })
        .collect()
}

#[cfg(test)]
mod provider_auth_tests;
