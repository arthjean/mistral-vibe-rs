use serde_json::Value as JsonValue;
use toml::{Table, Value};

use super::sign_in_http::{
    DEFAULT_BROWSER_AUTH_API_BASE_URL, DEFAULT_BROWSER_AUTH_BASE_URL, browser_sign_in_bases,
    effective_browser_auth_url,
};
use crate::pyurl::{OriginKey, PyUrl, default_port, normalize_url_origin};

pub const DEFAULT_CONSOLE_BASE_URL: &str = "https://console.mistral.ai";

pub const DEFAULT_VIBE_BASE_URL: &str = "https://chat.mistral.ai";

pub const DEFAULT_MISTRAL_API_BASE: &str = "https://api.mistral.ai/v1";

const DEFAULT_ACTIVE_MODEL_ALIAS: &str = "mistral-medium-3.5";

fn normalize_origin(value: &str) -> String {
    let origin = value.trim();
    let origin = if origin.contains("://") {
        origin.to_owned()
    } else {
        format!("https://{origin}")
    };
    origin.trim_end_matches('/').to_owned()
}

#[must_use]
pub fn is_valid_custom_domain(value: &str) -> bool {
    let origin = value.trim();
    if !origin.contains("://") && origin.contains(":/") {
        return false;
    }
    let Ok(parsed) = url::Url::parse(&normalize_origin(origin)) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|host| !host.is_empty())
}

#[must_use]
pub fn resolve_browser_auth_urls(domain: &str, api_base_url: Option<&str>) -> (String, String) {
    let base = normalize_origin(domain);
    match api_base_url.filter(|api| !api.is_empty()) {
        Some(api) => (base, normalize_origin(api)),
        None => {
            let api = format!("{base}/api");
            (base, api)
        }
    }
}

fn origin_key(value: &str) -> Option<OriginKey> {
    let parsed = PyUrl::try_split(&normalize_origin(value)).ok()?;
    Some(normalize_url_origin(&parsed).unwrap_or_else(|_| {
        let scheme = parsed.scheme.to_ascii_lowercase();
        let port = default_port(&scheme);
        (scheme, parsed.hostname(), port)
    }))
}

#[must_use]
pub fn browser_auth_requires_origin_rewrite(browser_base_url: &str, api_base_url: &str) -> bool {
    origin_key(browser_base_url) != origin_key(api_base_url)
}

#[must_use]
pub fn browser_auth_account_base(browser_base_url: &str, api_base_url: Option<&str>) -> String {
    let browser_base = normalize_origin(browser_base_url);
    let Some(api_base_url) = api_base_url.filter(|api| !api.is_empty()) else {
        return browser_base;
    };
    if !browser_auth_requires_origin_rewrite(browser_base_url, api_base_url) {
        return browser_base;
    }
    let parsed = PyUrl::split(&normalize_origin(api_base_url));
    format!("{}://{}", parsed.scheme, parsed.netloc)
}

#[must_use]
pub fn is_likely_mistral_private_cloud_domain(domain: &str) -> bool {
    let Ok(parsed) = url::Url::parse(&normalize_origin(domain)) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    host != "console.mistral.ai" && host.starts_with("console.") && host.ends_with(".mistral.ai")
}

#[must_use]
pub fn configured_custom_domain(provider: &Table) -> Option<&str> {
    provider
        .get("browser_auth_base_url")
        .and_then(Value::as_str)
        .filter(|base| !base.is_empty() && *base != DEFAULT_BROWSER_AUTH_BASE_URL)
}

#[must_use]
pub fn configured_custom_api_base(provider: &Table) -> Option<String> {
    let browser = effective_browser_auth_url(provider, "browser_auth_base_url")
        .filter(|value| !value.is_empty())?;
    let api = effective_browser_auth_url(provider, "browser_auth_api_base_url")
        .filter(|value| !value.is_empty())?;
    browser_auth_requires_origin_rewrite(&browser, &api).then_some(api)
}

#[must_use]
pub fn allows_origin_rewrite(provider: &Table) -> bool {
    provider
        .get("browser_auth_allow_origin_rewrite")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn apply_browser_auth_urls(provider: &mut Table, base_url: &str, api_base_url: &str) {
    provider.insert(
        "browser_auth_base_url".to_owned(),
        Value::String(base_url.to_owned()),
    );
    provider.insert(
        "browser_auth_api_base_url".to_owned(),
        Value::String(api_base_url.to_owned()),
    );
    provider.insert(
        "browser_auth_allow_origin_rewrite".to_owned(),
        Value::Boolean(browser_auth_requires_origin_rewrite(base_url, api_base_url)),
    );
}

#[must_use]
pub fn same_provider(left: &Table, right: &Table) -> bool {
    provider_values(left) == provider_values(right)
}

fn provider_values(provider: &Table) -> Table {
    let mut values = provider.clone();
    let defaults = [
        ("api_key_env_var", Value::String(String::new())),
        ("browser_auth_allow_origin_rewrite", Value::Boolean(false)),
        ("api_style", Value::String("openai".to_owned())),
        ("backend", Value::String("generic".to_owned())),
        (
            "reasoning_field_name",
            Value::String("reasoning_content".to_owned()),
        ),
        ("emits_finish_reason", Value::Boolean(true)),
        ("project_id", Value::String(String::new())),
        ("region", Value::String(String::new())),
        ("extra_headers", Value::Table(Table::new())),
    ];
    for (key, default) in defaults {
        values.entry(key).or_insert(default);
    }
    for key in ["browser_auth_base_url", "browser_auth_api_base_url"] {
        if let Some(url) = effective_browser_auth_url(provider, key) {
            values.insert(key.to_owned(), Value::String(url));
        }
    }
    values
}

#[must_use]
pub fn supports_browser_sign_in(provider: &Table) -> bool {
    browser_sign_in_bases(provider).is_some()
}

#[must_use]
pub fn resolve_api_key_provider(provider: &Table) -> Table {
    let has_env_key = provider
        .get("api_key_env_var")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty());
    if has_env_key {
        provider.clone()
    } else {
        default_mistral_provider()
    }
}

#[must_use]
pub fn default_mistral_provider() -> Table {
    let mut table = Table::new();
    table.insert("name".to_owned(), Value::String("mistral".to_owned()));
    table.insert(
        "api_base".to_owned(),
        Value::String(DEFAULT_MISTRAL_API_BASE.to_owned()),
    );
    table.insert(
        "api_key_env_var".to_owned(),
        Value::String("MISTRAL_API_KEY".to_owned()),
    );
    table.insert(
        "browser_auth_base_url".to_owned(),
        Value::String(DEFAULT_BROWSER_AUTH_BASE_URL.to_owned()),
    );
    table.insert(
        "browser_auth_api_base_url".to_owned(),
        Value::String(DEFAULT_BROWSER_AUTH_API_BASE_URL.to_owned()),
    );
    table.insert("api_style".to_owned(), Value::String("openai".to_owned()));
    table.insert("backend".to_owned(), Value::String("mistral".to_owned()));
    table
}

#[must_use]
pub fn resolve_active_provider(
    active_model: Option<&str>,
    models: Option<&JsonValue>,
    providers: Option<&JsonValue>,
) -> Table {
    let providers = json_entries(providers);
    let models = json_entries(models);
    let provider_named = |name: &str| {
        providers
            .iter()
            .find(|entry| entry.get("name").and_then(JsonValue::as_str) == Some(name))
    };
    let provider_of_model = |alias: &str| {
        models
            .iter()
            .filter(|model| model.get("alias").and_then(JsonValue::as_str) == Some(alias))
            .find_map(|model| provider_named(model.get("provider").and_then(JsonValue::as_str)?))
    };
    let resolved = active_model
        .and_then(provider_of_model)
        .or_else(|| provider_of_model(DEFAULT_ACTIVE_MODEL_ALIAS))
        .or_else(|| {
            models.iter().find_map(|model| {
                provider_named(model.get("provider").and_then(JsonValue::as_str)?)
            })
        })
        .or_else(|| (providers.len() == 1).then(|| &providers[0]));
    resolved
        .and_then(|entry| json_object_to_toml_table(entry))
        .unwrap_or_else(default_mistral_provider)
}

fn json_entries(value: Option<&JsonValue>) -> Vec<&JsonValue> {
    match value {
        Some(JsonValue::Array(entries)) => {
            entries.iter().filter(|entry| entry.is_object()).collect()
        }
        Some(JsonValue::Object(entries)) => {
            entries.values().filter(|entry| entry.is_object()).collect()
        }
        _ => Vec::new(),
    }
}

fn json_object_to_toml_table(value: &JsonValue) -> Option<Table> {
    match json_to_toml(value)? {
        Value::Table(table) => Some(table),
        _ => None,
    }
}

fn json_to_toml(value: &JsonValue) -> Option<Value> {
    Some(match value {
        JsonValue::Null => return None,
        JsonValue::Bool(value) => Value::Boolean(*value),
        JsonValue::Number(value) => {
            if let Some(integer) = value.as_i64() {
                Value::Integer(integer)
            } else {
                Value::Float(value.as_f64()?)
            }
        }
        JsonValue::String(value) => Value::String(value.clone()),
        JsonValue::Array(values) => Value::Array(values.iter().filter_map(json_to_toml).collect()),
        JsonValue::Object(entries) => Value::Table(
            entries
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), json_to_toml(value)?)))
                .collect(),
        ),
    })
}
