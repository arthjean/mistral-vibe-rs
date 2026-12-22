use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::clock::now_seconds_signed;
use crate::credential_cache::TimedEntries;
use crate::experiments::hash_api_key;
use crate::identity::IdentityFuture;
use crate::observability::{self, LogLevel};

#[cfg(test)]
mod whoami_tests;

#[cfg(test)]
pub(crate) mod recorder {
    use std::time::Duration;

    use super::{IdentityFuture, WhoAmIResolver, WhoAmIResult};

    pub(crate) struct Unanswered;

    impl WhoAmIResolver for Unanswered {
        fn resolve<'a>(
            &'a self,
            _base_url: &'a str,
            _api_key: &'a str,
            _timeout: Option<Duration>,
        ) -> IdentityFuture<'a, Option<WhoAmIResult>> {
            Box::pin(std::future::ready(None))
        }
    }
}

pub const WHOAMI_PATH: &str = "/api/vibe/whoami";

pub const WHOAMI_CACHE_FILE: &str = "whoami_cache.json";

pub const WHOAMI_CACHE_TTL_SECONDS: i64 = 6 * 60 * 60;

pub const NO_PLAN_DATA: &str = "NO_PLAN_DATA";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccountPlanKind {
    Api,
    Chat,
    MistralCode,
}

impl AccountPlanKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Api => "api",
            Self::Chat => "chat",
            Self::MistralCode => "mistral_code",
        }
    }

    #[must_use]
    pub fn from_value(value: &str) -> Option<Self> {
        [Self::Api, Self::Chat, Self::MistralCode]
            .into_iter()
            .find(|kind| kind.as_str() == value)
    }
}

impl Serialize for AccountPlanKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

fn plan_kind<'de, D: Deserializer<'de>>(deserializer: D) -> Result<AccountPlanKind, D::Error> {
    let value = String::deserialize(deserializer)?;
    AccountPlanKind::from_value(&value.trim().to_lowercase())
        .ok_or_else(|| serde::de::Error::custom(format!("Unsupported plan_type: {value}")))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmIResult {
    #[serde(deserialize_with = "plan_kind")]
    pub plan_type: AccountPlanKind,
    pub plan_name: String,
    #[serde(default)]
    pub prompt_switching_to_pro_plan: bool,
    #[serde(default)]
    pub organization_kind: Option<String>,
    #[serde(default)]
    pub customer_id: Option<String>,
    #[serde(default)]
    pub api_base: Option<String>,
    #[serde(default)]
    pub vibe_base: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhoAmIFailure {
    Unauthorized,
    Unavailable,
}

impl WhoAmIFailure {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unauthorized => "AccountGatewayUnauthorized",
            Self::Unavailable => "AccountGatewayUnavailable",
        }
    }
}

pub trait WhoAmIGateway: Send + Sync {
    fn read<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Result<WhoAmIResult, WhoAmIFailure>>;
}

#[must_use]
pub fn whoami_url(base_url: &str) -> String {
    format!("{}{WHOAMI_PATH}", base_url.trim_end_matches('/'))
}

pub struct HttpWhoAmIGateway {
    client: reqwest::Client,
}

impl HttpWhoAmIGateway {
    #[must_use]
    pub fn production() -> Option<Self> {
        reqwest::Client::builder()
            .build()
            .ok()
            .map(|client| Self { client })
    }
}

impl WhoAmIGateway for HttpWhoAmIGateway {
    fn read<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Result<WhoAmIResult, WhoAmIFailure>> {
        Box::pin(async move {
            let mut request = self
                .client
                .get(whoami_url(base_url))
                .header("Authorization", format!("Bearer {api_key}"));
            if let Some(timeout) = timeout {
                request = request.timeout(timeout);
            }
            let response = request
                .send()
                .await
                .map_err(|_| WhoAmIFailure::Unavailable)?;
            let status = response.status().as_u16();
            if !(200..300).contains(&status) {
                return read_whoami_response(status, "");
            }
            let body = response
                .text()
                .await
                .map_err(|_| WhoAmIFailure::Unavailable)?;
            read_whoami_response(status, &body)
        })
    }
}

pub fn read_whoami_response(status: u16, body: &str) -> Result<WhoAmIResult, WhoAmIFailure> {
    if status == 401 || status == 403 {
        return Err(WhoAmIFailure::Unauthorized);
    }
    if !(200..300).contains(&status) {
        return Err(WhoAmIFailure::Unavailable);
    }
    serde_json::from_str(body).map_err(|_| WhoAmIFailure::Unavailable)
}

pub async fn fetch_whoami(
    gateway: &dyn WhoAmIGateway,
    base_url: &str,
    api_key: &str,
    timeout: Option<Duration>,
) -> Option<WhoAmIResult> {
    match gateway.read(base_url, api_key, timeout).await {
        Ok(result) => Some(result),
        Err(failure) => {
            observability::log(
                LogLevel::Info,
                &format!("Failed to fetch /whoami ({}), skipping", failure.label()),
            );
            None
        }
    }
}

#[must_use]
pub fn whoami_cache_path(vibe_home: &Path) -> PathBuf {
    vibe_home.join(WHOAMI_CACHE_FILE)
}

fn cached(path: &Path) -> TimedEntries {
    TimedEntries::new(path.to_path_buf(), "whoami", WHOAMI_CACHE_TTL_SECONDS)
}

#[must_use]
pub fn load_cached_whoami(path: &Path, api_key: &str) -> Option<WhoAmIResult> {
    let payload = cached(path).payload(&hash_api_key(api_key), now_seconds_signed())?;
    serde_json::from_value(Value::Object(payload)).ok()
}

pub fn store_cached_whoami(path: &Path, api_key: &str, result: &WhoAmIResult) {
    let Ok(payload) = serde_json::to_value(result) else {
        return;
    };
    cached(path).store(hash_api_key(api_key), payload, now_seconds_signed());
}

pub fn clear_cached_whoami(path: &Path, api_key: &str) {
    cached(path).remove(&hash_api_key(api_key));
}

pub trait WhoAmIResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Option<WhoAmIResult>>;
}

pub struct WhoAmICache {
    gateway: Option<Arc<dyn WhoAmIGateway>>,
    path: PathBuf,
    entries: tokio::sync::Mutex<BTreeMap<(String, String), WhoAmIResult>>,
}

impl WhoAmICache {
    #[must_use]
    pub fn new(vibe_home: &Path, gateway: Option<Arc<dyn WhoAmIGateway>>) -> Self {
        Self {
            gateway,
            path: whoami_cache_path(vibe_home),
            entries: tokio::sync::Mutex::new(BTreeMap::new()),
        }
    }

    #[must_use]
    pub fn production(vibe_home: &Path) -> Self {
        Self::new(
            vibe_home,
            HttpWhoAmIGateway::production()
                .map(|gateway| Arc::new(gateway) as Arc<dyn WhoAmIGateway>),
        )
    }

    pub async fn peek(&self, base_url: &str, api_key: &str) -> Option<WhoAmIResult> {
        self.entries
            .lock()
            .await
            .get(&(base_url.to_owned(), api_key.to_owned()))
            .cloned()
    }

    pub async fn populate(&self, base_url: &str, api_key: &str, result: WhoAmIResult) {
        self.entries
            .lock()
            .await
            .insert((base_url.to_owned(), api_key.to_owned()), result);
    }

    pub async fn invalidate(&self, api_key: &str) {
        self.entries
            .lock()
            .await
            .retain(|(_, key), _| key != api_key);
        clear_cached_whoami(&self.path, api_key);
    }
}

impl WhoAmIResolver for WhoAmICache {
    fn resolve<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Option<WhoAmIResult>> {
        Box::pin(async move {
            let key = (base_url.to_owned(), api_key.to_owned());
            let mut entries = self.entries.lock().await;
            if let Some(cached) = entries.get(&key) {
                return Some(cached.clone());
            }
            if let Some(cached) = load_cached_whoami(&self.path, api_key) {
                entries.insert(key, cached.clone());
                return Some(cached);
            }
            let gateway = self.gateway.as_ref()?;
            match gateway.read(base_url, api_key, timeout).await {
                Ok(result) => {
                    entries.insert(key, result.clone());
                    store_cached_whoami(&self.path, api_key, &result);
                    Some(result)
                }
                Err(failure) => {
                    observability::log(
                        LogLevel::Info,
                        &format!(
                            "Failed to fetch /whoami for cache ({}), skipping",
                            failure.label()
                        ),
                    );
                    None
                }
            }
        })
    }
}

#[must_use]
pub fn resolve_user_plan(plan_type: Option<&str>, plan_name: Option<&str>) -> Option<String> {
    if plan_type == Some(NO_PLAN_DATA) || plan_name == Some(NO_PLAN_DATA) {
        return Some(NO_PLAN_DATA.to_owned());
    }
    let kind = AccountPlanKind::from_value(plan_type?)?;
    let name = crate::pycompat::strip(plan_name.unwrap_or_default()).to_uppercase();
    let label = match kind {
        AccountPlanKind::Chat => match name.as_str() {
            "FREE" => "Free",
            "INDIVIDUAL" => "Pro",
            "EDU" => "Student",
            "TEAM" => "Team",
            _ => return None,
        },
        AccountPlanKind::MistralCode => match name.as_str() {
            "F" => "Free Codestral",
            "E" => "Code Enterprise",
            _ => return None,
        },
        AccountPlanKind::Api if name.is_empty() => return None,
        AccountPlanKind::Api if name.contains("FREE") => "Free API",
        AccountPlanKind::Api => "PAYG API",
    };
    Some(label.to_owned())
}

#[must_use]
pub fn derive_user_plan(result: Option<&WhoAmIResult>) -> Option<String> {
    let result = result?;
    resolve_user_plan(Some(result.plan_type.as_str()), Some(&result.plan_name))
}

pub const TENANT_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);

#[must_use]
pub fn sanitize_tenant_url(candidate: &str, field: &str) -> Option<String> {
    let stripped = candidate.trim_end_matches('/');
    let warn = |reason: &str| {
        observability::log(
            LogLevel::Warning,
            &format!("Rejecting tenant {field} URL: {reason} ({candidate:?})"),
        );
    };
    let Ok(parsed) = crate::pyurl::PyUrl::try_parse(stripped) else {
        warn("unparsable value");
        return None;
    };
    if parsed.scheme != "https" || parsed.netloc.is_empty() {
        warn("expected https origin");
        return None;
    }
    if parsed.path.contains("..") {
        warn("path contains '..'");
        return None;
    }
    Some(stripped.to_owned())
}

#[must_use]
pub fn adopt_tenant_domains(
    whoami: Option<&WhoAmIResult>,
    mut provider: toml::Table,
    current_vibe_base_url: &str,
) -> (toml::Table, String) {
    let mut vibe_base_url = current_vibe_base_url.to_owned();
    let Some(whoami) = whoami else {
        return (provider, vibe_base_url);
    };
    if let Some(api_base) = whoami.api_base.as_deref().filter(|value| !value.is_empty())
        && let Some(sanitized) = sanitize_tenant_url(api_base, "api")
    {
        provider.insert(
            "api_base".to_owned(),
            toml::Value::String(format!("{sanitized}/v1")),
        );
    }
    if let Some(vibe_base) = whoami
        .vibe_base
        .as_deref()
        .filter(|value| !value.is_empty())
        && let Some(sanitized) = sanitize_tenant_url(vibe_base, "vibe_base")
    {
        vibe_base_url = sanitized;
    }
    (provider, vibe_base_url)
}

pub async fn resolve_tenant_domains(
    gateway: &dyn WhoAmIGateway,
    provider: toml::Table,
    console_base_url: &str,
    api_key: &str,
    current_vibe_base_url: &str,
) -> (toml::Table, String) {
    let whoami = fetch_whoami(
        gateway,
        console_base_url,
        api_key,
        Some(TENANT_DISCOVERY_TIMEOUT),
    )
    .await;
    adopt_tenant_domains(whoami.as_ref(), provider, current_vibe_base_url)
}

const RECONCILE_REASON: &str = "tenant-domain-reconcile";

pub fn reconcile_tenant_domains(
    config: &crate::config::LayeredConfig,
    whoami: &WhoAmIResult,
    provider_name: &str,
) {
    if whoami.api_base.is_none() && whoami.vibe_base.is_none() {
        return;
    }
    let Ok(current) = config.load() else {
        return;
    };
    let report = |field: &str, result: Result<crate::config::ConfigSnapshot, _>| {
        if let Err(error) = result {
            observability::log(
                LogLevel::Error,
                &format!("Failed to persist {field} to config: {error}"),
            );
        }
    };
    if let Some(api_base) = whoami.api_base.as_deref().filter(|value| !value.is_empty())
        && let Some(sanitized) = sanitize_tenant_url(api_base, "api_base")
    {
        let desired = format!("{sanitized}/v1");
        let provider = current
            .effective
            .get("providers")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(toml::Value::as_table)
            .find(|candidate| {
                candidate.get("name").and_then(toml::Value::as_str) == Some(provider_name)
                    && candidate.get("backend").and_then(toml::Value::as_str) == Some("mistral")
            });
        if let Some(provider) = provider
            && provider.get("api_base").and_then(toml::Value::as_str) != Some(desired.as_str())
        {
            let mut moved = provider.clone();
            moved.insert("api_base".to_owned(), toml::Value::String(desired));
            report(
                "provider",
                config.persist_provider(&moved, RECONCILE_REASON),
            );
        }
    }
    if let Some(vibe_base) = whoami
        .vibe_base
        .as_deref()
        .filter(|value| !value.is_empty())
        && let Some(sanitized) = sanitize_tenant_url(vibe_base, "vibe_base")
        && current
            .effective
            .get("vibe_base_url")
            .and_then(toml::Value::as_str)
            != Some(sanitized.as_str())
    {
        report(
            "vibe_base_url",
            config.persist_field(
                "vibe_base_url",
                toml::Value::String(sanitized),
                RECONCILE_REASON,
            ),
        );
    }
}
