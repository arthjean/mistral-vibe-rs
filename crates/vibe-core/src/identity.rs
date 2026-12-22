use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::observability::{self, LogLevel};

#[cfg(test)]
pub mod recorder;

#[cfg(test)]
mod identity_tests;

pub const IDENTITY_PATH: &str = "/users/me";

const UNAUTHORIZED: u16 = 401;
const FORBIDDEN: u16 = 403;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityEntity {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityResult {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<IdentityEntity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<IdentityEntity>,
}

impl IdentityResult {
    #[must_use]
    pub fn organization_id(&self) -> Option<&str> {
        self.organization
            .as_ref()
            .map(|organization| organization.id.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityFailure {
    Unauthorized,
    Unavailable(UnavailableCause),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnavailableCause {
    Transport,
    Status(u16),
    Payload,
}

impl IdentityFailure {
    #[must_use]
    pub fn report(&self) -> (LogLevel, String) {
        match self {
            Self::Unauthorized => (
                LogLevel::Info,
                "identity lookup: the endpoint refused the credential".to_owned(),
            ),
            Self::Unavailable(UnavailableCause::Transport) => (
                LogLevel::Warning,
                "identity lookup: the request did not complete".to_owned(),
            ),
            Self::Unavailable(UnavailableCause::Status(status)) => (
                LogLevel::Warning,
                format!("identity lookup: the endpoint answered status {status}"),
            ),
            Self::Unavailable(UnavailableCause::Payload) => (
                LogLevel::Warning,
                "identity lookup: the endpoint answered a body this build cannot read".to_owned(),
            ),
        }
    }
}

#[derive(Debug)]
pub struct IdentityRequest<'a> {
    pub method: &'static str,
    pub url: &'a str,
    pub headers: &'a [(&'a str, String)],
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct IdentityHttpResponse {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityTransportError;

pub type IdentityFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait IdentityTransport: Send + Sync {
    fn send<'a>(
        &'a self,
        request: IdentityRequest<'a>,
    ) -> IdentityFuture<'a, Result<IdentityHttpResponse, IdentityTransportError>>;
}

pub trait IdentityGateway: Send + Sync {
    fn read<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Result<IdentityResult, IdentityFailure>>;
}

pub struct HttpIdentityGateway {
    transport: Arc<dyn IdentityTransport>,
}

impl HttpIdentityGateway {
    #[must_use]
    pub fn production() -> Option<Self> {
        ReqwestIdentityTransport::try_new()
            .ok()
            .map(|transport| Self::with_transport(Arc::new(transport)))
    }

    #[must_use]
    pub fn with_transport(transport: Arc<dyn IdentityTransport>) -> Self {
        Self { transport }
    }

    #[must_use]
    pub fn url(base_url: &str) -> String {
        format!("{}{IDENTITY_PATH}", base_url.trim_end_matches('/'))
    }
}

impl IdentityGateway for HttpIdentityGateway {
    fn read<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Result<IdentityResult, IdentityFailure>> {
        Box::pin(async move {
            let url = Self::url(base_url);
            let headers = [("Authorization", format!("Bearer {api_key}"))];
            let response = self
                .transport
                .send(IdentityRequest {
                    method: "GET",
                    url: &url,
                    headers: &headers,
                    timeout,
                })
                .await
                .map_err(|_| IdentityFailure::Unavailable(UnavailableCause::Transport))?;
            if response.status == UNAUTHORIZED || response.status == FORBIDDEN {
                return Err(IdentityFailure::Unauthorized);
            }
            if !(200..300).contains(&response.status) {
                return Err(IdentityFailure::Unavailable(UnavailableCause::Status(
                    response.status,
                )));
            }
            serde_json::from_str::<IdentityResult>(&response.body)
                .map_err(|_| IdentityFailure::Unavailable(UnavailableCause::Payload))
        })
    }
}

pub async fn fetch_identity(
    gateway: &dyn IdentityGateway,
    base_url: &str,
    api_key: &str,
    timeout: Option<Duration>,
) -> Option<IdentityResult> {
    match gateway.read(base_url, api_key, timeout).await {
        Ok(identity) => Some(identity),
        Err(failure) => {
            let (level, message) = failure.report();
            observability::log(level, &message);
            None
        }
    }
}

#[derive(Debug, Default)]
pub struct IdentityCache {
    entries: tokio::sync::Mutex<BTreeMap<(String, String), IdentityResult>>,
}

impl IdentityCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn resolve(
        &self,
        gateway: &dyn IdentityGateway,
        base_url: &str,
        api_key: &str,
        timeout: Option<Duration>,
    ) -> Option<IdentityResult> {
        let key = (base_url.to_owned(), api_key.to_owned());
        let mut entries = self.entries.lock().await;
        if let Some(cached) = entries.get(&key) {
            return Some(cached.clone());
        }
        let resolved = fetch_identity(gateway, base_url, api_key, timeout).await;
        if let Some(identity) = resolved.as_ref() {
            entries.insert(key, identity.clone());
        }
        resolved
    }

    pub async fn peek(&self, base_url: &str, api_key: &str) -> Option<IdentityResult> {
        self.entries
            .lock()
            .await
            .get(&(base_url.to_owned(), api_key.to_owned()))
            .cloned()
    }
}

pub trait IdentityResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Option<IdentityResult>>;
}

pub struct CachedIdentity {
    gateway: Arc<dyn IdentityGateway>,
    cache: Arc<IdentityCache>,
}

impl CachedIdentity {
    #[must_use]
    pub fn new(gateway: Arc<dyn IdentityGateway>, cache: Arc<IdentityCache>) -> Self {
        Self { gateway, cache }
    }

    #[must_use]
    pub fn production(cache: Arc<IdentityCache>) -> Option<Self> {
        HttpIdentityGateway::production()
            .map(|gateway| Self::new(Arc::new(gateway) as Arc<dyn IdentityGateway>, cache))
    }
}

impl IdentityResolver for CachedIdentity {
    fn resolve<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Option<IdentityResult>> {
        Box::pin(async move {
            self.cache
                .resolve(self.gateway.as_ref(), base_url, api_key, timeout)
                .await
        })
    }
}

pub struct ReqwestIdentityTransport {
    client: reqwest::Client,
}

impl ReqwestIdentityTransport {
    pub fn try_new() -> Result<Self, IdentityTransportError> {
        reqwest::Client::builder()
            .build()
            .map(|client| Self { client })
            .map_err(|_| IdentityTransportError)
    }
}

impl IdentityTransport for ReqwestIdentityTransport {
    fn send<'a>(
        &'a self,
        request: IdentityRequest<'a>,
    ) -> IdentityFuture<'a, Result<IdentityHttpResponse, IdentityTransportError>> {
        Box::pin(async move {
            let mut builder = self.client.get(request.url);
            for (name, value) in request.headers {
                builder = builder.header(*name, value);
            }
            if let Some(timeout) = request.timeout {
                builder = builder.timeout(timeout);
            }
            let response = builder.send().await.map_err(|_| IdentityTransportError)?;
            let status = response.status().as_u16();
            let body = response.text().await.map_err(|_| IdentityTransportError)?;
            Ok(IdentityHttpResponse { status, body })
        })
    }
}
