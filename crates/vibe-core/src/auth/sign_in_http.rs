use serde_json::{Map, Value, json};
use toml::Table;

use crate::pycompat::path::posix_normpath;
use crate::pyurl::{PyUrl, normalize_url_origin};

use super::sign_in::{
    CODE_CHALLENGE_METHOD, SignInError, SignInErrorCode, SignInGateway, SignInPoll, SignInProcess,
};
use crate::time::UtcTimestamp;

pub const SIGN_IN_PATH: &str = "/vibe/sign-in";
pub const EXCHANGE_PATH_TEMPLATE: &str = "/vibe/sign-in/{process_id}/exchange";
pub const HTTP_GONE: u16 = 410;

pub const DEFAULT_BROWSER_AUTH_BASE_URL: &str = "https://console.mistral.ai";
pub const DEFAULT_BROWSER_AUTH_API_BASE_URL: &str = "https://console.mistral.ai/api";

pub fn browser_sign_in_bases(provider: &Table) -> Option<(String, String)> {
    let name = provider.get("name").and_then(toml::Value::as_str);
    let backend = provider.get("backend").and_then(toml::Value::as_str);
    if backend != Some("mistral") && name != Some("mistral") {
        return None;
    }
    let resolve =
        |key: &str| effective_browser_auth_url(provider, key).filter(|value| !value.is_empty());
    Some((
        resolve("browser_auth_base_url")?,
        resolve("browser_auth_api_base_url")?,
    ))
}

#[must_use]
pub fn effective_browser_auth_url(provider: &Table, key: &str) -> Option<String> {
    if let Some(value) = provider.get(key).and_then(toml::Value::as_str) {
        return Some(value.to_owned());
    }
    let name = provider.get("name").and_then(toml::Value::as_str);
    let backend = provider.get("backend").and_then(toml::Value::as_str);
    let uses_mistral_defaults =
        name == Some("mistral") && matches!(backend, None | Some("mistral"));
    let default = match key {
        "browser_auth_base_url" => DEFAULT_BROWSER_AUTH_BASE_URL,
        "browser_auth_api_base_url" => DEFAULT_BROWSER_AUTH_API_BASE_URL,
        _ => return None,
    };
    uses_mistral_defaults.then(|| default.to_owned())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UrlRejection;

pub fn validate_url_against_base(value: &str, base_url: &str) -> Result<(), UrlRejection> {
    rehome_url_against_base(value, base_url, false).map(|_| ())
}

pub fn rehome_url_against_base(
    value: &str,
    base_url: &str,
    allow_origin_rewrite: bool,
) -> Result<String, UrlRejection> {
    let current = PyUrl::try_split(value).map_err(|_| UrlRejection)?;
    let base = PyUrl::try_split(base_url).map_err(|_| UrlRejection)?;
    let current_origin = normalize_url_origin(&current).map_err(|_| UrlRejection)?;
    let base_origin = normalize_url_origin(&base).map_err(|_| UrlRejection)?;
    let origin_matches = current_origin == base_origin;
    if !origin_matches && !allow_origin_rewrite {
        return Err(UrlRejection);
    }
    if !is_path_under_base_path(&current.path, &base.path) {
        return Err(UrlRejection);
    }
    let returned = if origin_matches {
        value.to_owned()
    } else {
        PyUrl {
            scheme: base.scheme,
            netloc: base.netloc,
            ..current
        }
        .unsplit()
    };
    if !sends_under_base(&returned, base_url) {
        return Err(UrlRejection);
    }
    Ok(returned)
}

fn sends_under_base(url: &str, base_url: &str) -> bool {
    let (Ok(url), Ok(base)) = (url::Url::parse(url), url::Url::parse(base_url)) else {
        return false;
    };
    url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default()
        && is_path_under_base_path(url.path(), base.path())
}

fn is_path_under_base_path(path: &str, base_path: &str) -> bool {
    let normalized_path = normalize_url_path(path);
    let normalized_base = normalize_url_path(base_path);
    let normalized_base = normalized_base.trim_end_matches('/');
    if normalized_base.is_empty() {
        return true;
    }
    normalized_path == normalized_base
        || normalized_path.starts_with(&format!("{normalized_base}/"))
}

fn normalize_url_path(path: &str) -> String {
    if path.is_empty() {
        return "/".to_owned();
    }
    posix_normpath(&percent_decode(path))
}

fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let (Some(high), Some(low)) = (
                (bytes[index + 1] as char).to_digit(16),
                (bytes[index + 2] as char).to_digit(16),
            )
        {
            decoded.push((high * 16 + low) as u8);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignInTransportError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInHttpResponse {
    pub status: u16,
    pub body: String,
}

impl SignInHttpResponse {
    fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

pub trait SignInHttpClient {
    fn post(
        &mut self,
        url: &str,
        body: &Value,
    ) -> impl std::future::Future<Output = Result<SignInHttpResponse, SignInTransportError>> + Send;

    fn get(
        &mut self,
        url: &str,
    ) -> impl std::future::Future<Output = Result<SignInHttpResponse, SignInTransportError>> + Send;

    fn close(&mut self) -> impl std::future::Future<Output = ()> + Send;
}

#[derive(Debug, Default, Clone)]
pub struct ReqwestSignInClient {
    client: reqwest::Client,
}

impl ReqwestSignInClient {
    pub fn new() -> Self {
        Self::default()
    }

    async fn read(
        response: Result<reqwest::Response, reqwest::Error>,
    ) -> Result<SignInHttpResponse, SignInTransportError> {
        let response = response.map_err(|_| SignInTransportError)?;
        let status = response.status().as_u16();
        let body = response.text().await.map_err(|_| SignInTransportError)?;
        Ok(SignInHttpResponse { status, body })
    }
}

impl SignInHttpClient for ReqwestSignInClient {
    async fn post(
        &mut self,
        url: &str,
        body: &Value,
    ) -> Result<SignInHttpResponse, SignInTransportError> {
        Self::read(self.client.post(url).json(body).send().await).await
    }

    async fn get(&mut self, url: &str) -> Result<SignInHttpResponse, SignInTransportError> {
        Self::read(self.client.get(url).send().await).await
    }

    async fn close(&mut self) {}
}

pub struct HttpSignInGateway<C> {
    browser_base_url: String,
    api_base_url: String,
    allow_origin_rewrite: bool,
    client: C,
}

impl<C: SignInHttpClient> HttpSignInGateway<C> {
    pub fn new(browser_base_url: &str, api_base_url: &str, client: C) -> Self {
        Self {
            browser_base_url: browser_base_url.trim_end_matches('/').to_owned(),
            api_base_url: api_base_url.trim_end_matches('/').to_owned(),
            allow_origin_rewrite: false,
            client,
        }
    }

    #[must_use]
    pub fn with_origin_rewrite(mut self, allow: bool) -> Self {
        self.allow_origin_rewrite = allow;
        self
    }

    pub fn into_client(self) -> C {
        self.client
    }
}

impl HttpSignInGateway<ReqwestSignInClient> {
    pub fn for_provider(provider: &Table) -> Option<Self> {
        let (browser_base_url, api_base_url) = browser_sign_in_bases(provider)?;
        let allow_origin_rewrite = provider
            .get("browser_auth_allow_origin_rewrite")
            .and_then(toml::Value::as_bool)
            .unwrap_or(false);
        Some(
            Self::new(&browser_base_url, &api_base_url, ReqwestSignInClient::new())
                .with_origin_rewrite(allow_origin_rewrite),
        )
    }
}

impl<C: SignInHttpClient + Send> SignInGateway for HttpSignInGateway<C> {
    async fn create_process(&mut self, code_challenge: &str) -> Result<SignInProcess, SignInError> {
        let code = SignInErrorCode::StartFailed;
        let url = format!("{}{SIGN_IN_PATH}", self.api_base_url);
        let body = json!({
            "code_challenge": code_challenge,
            "code_challenge_method": CODE_CHALLENGE_METHOD,
        });
        let response = self
            .client
            .post(&url, &body)
            .await
            .map_err(|SignInTransportError| SignInError::new(code))?;
        if !response.is_success() {
            return Err(SignInError::new(code));
        }
        let payload = response_object(&response, code)?;
        let process_id = string_field(&payload, "process_id", code)?;
        let sign_in_url = string_field(&payload, "sign_in_url", code)?;
        let poll_url = string_field(&payload, "poll_url", code)?;
        let expires_at = string_field(&payload, "expires_at", code)?;
        let sign_in_url = rehome_url_against_base(
            &sign_in_url,
            &self.browser_base_url,
            self.allow_origin_rewrite,
        )
        .map_err(|UrlRejection| SignInError::new(code))?;
        let poll_url =
            rehome_url_against_base(&poll_url, &self.api_base_url, self.allow_origin_rewrite)
                .map_err(|UrlRejection| SignInError::new(code))?;
        let expires_at = UtcTimestamp::parse_iso8601(&expires_at.replace('Z', "+00:00"))
            .ok_or_else(|| SignInError::new(code))?;
        Ok(SignInProcess {
            process_id,
            sign_in_url,
            poll_url,
            expires_at,
        })
    }

    async fn poll(&mut self, poll_url: &str) -> Result<SignInPoll, SignInError> {
        let code = SignInErrorCode::PollFailed;
        let poll_url =
            rehome_url_against_base(poll_url, &self.api_base_url, self.allow_origin_rewrite)
                .map_err(|UrlRejection| SignInError::new(code))?;
        let response = self
            .client
            .get(&poll_url)
            .await
            .map_err(|SignInTransportError| SignInError::new(code))?;
        if response.status == HTTP_GONE {
            return Ok(SignInPoll {
                status: "expired".to_owned(),
                exchange_token: None,
                message: None,
            });
        }
        if !response.is_success() {
            return Err(SignInError::new(code));
        }
        let payload = response_object(&response, code)?;
        let status = payload.get("status").and_then(Value::as_str);
        let status = match status {
            Some(known @ ("pending" | "completed" | "expired" | "denied" | "error")) => known,
            _ => return Err(SignInError::new(SignInErrorCode::UnknownState)),
        };
        Ok(SignInPoll {
            status: status.to_owned(),
            exchange_token: optional_string_field(&payload, "exchange_token"),
            message: optional_string_field(&payload, "message"),
        })
    }

    async fn exchange(
        &mut self,
        process_id: &str,
        exchange_token: &str,
        code_verifier: &str,
    ) -> Result<String, SignInError> {
        let code = SignInErrorCode::ExchangeFailed;
        let url = format!(
            "{}{}",
            self.api_base_url,
            EXCHANGE_PATH_TEMPLATE.replace("{process_id}", process_id)
        );
        let body = json!({
            "exchange_token": exchange_token,
            "code_verifier": code_verifier,
        });
        let response = self
            .client
            .post(&url, &body)
            .await
            .map_err(|SignInTransportError| SignInError::new(code))?;
        if !response.is_success() {
            return Err(SignInError::new(code));
        }
        let payload = response_object(&response, code)?;
        match optional_string_field(&payload, "api_key") {
            Some(api_key) => Ok(api_key),
            None => Err(SignInError::new(SignInErrorCode::MissingApiKey)),
        }
    }

    async fn close(&mut self) {
        self.client.close().await;
    }
}

fn response_object(
    response: &SignInHttpResponse,
    code: SignInErrorCode,
) -> Result<Map<String, Value>, SignInError> {
    serde_json::from_str::<Value>(&response.body)
        .ok()
        .and_then(|value| match value {
            Value::Object(map) => Some(map),
            _ => None,
        })
        .ok_or_else(|| SignInError::new(code))
}

fn string_field(
    payload: &Map<String, Value>,
    field: &str,
    code: SignInErrorCode,
) -> Result<String, SignInError> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| SignInError::new(code))
}

fn optional_string_field(payload: &Map<String, Value>, field: &str) -> Option<String> {
    payload
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}
