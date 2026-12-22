use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use thiserror::Error;

pub(super) const GATEWAY_TIMEOUT: Duration = Duration::from_secs(5);

const RATE_LIMIT_REMAINING_HEADER: &str = "X-RateLimit-Remaining";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateGatewayCause {
    TooManyRequests,
    Forbidden,
    NotFound,
    RequestFailed,
    ErrorResponse,
    InvalidResponse,
    Unknown,
}

impl UpdateGatewayCause {
    #[must_use]
    pub const fn default_message(self) -> &'static str {
        match self {
            Self::TooManyRequests => "The release server rate-limited the update check.",
            Self::Forbidden => "The release server refused the update check.",
            Self::NotFound => "The releases could not be fetched; check your permissions.",
            Self::RequestFailed => "The release server could not be reached.",
            Self::ErrorResponse => {
                "The release server answered the update check with an unexpected status."
            }
            Self::InvalidResponse => "The update check got back a malformed response.",
            Self::Unknown => "Could not tell whether an update is available.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{}", self.user_message())]
pub struct UpdateGatewayError {
    pub cause: UpdateGatewayCause,
    pub message: Option<String>,
}

impl UpdateGatewayError {
    #[must_use]
    pub const fn new(cause: UpdateGatewayCause) -> Self {
        Self {
            cause,
            message: None,
        }
    }

    #[must_use]
    pub fn user_message(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| self.cause.default_message().to_owned())
    }
}

pub type UpdateFetch<'a> =
    Pin<Box<dyn Future<Output = Result<Option<String>, UpdateGatewayError>> + Send + 'a>>;

pub trait UpdateGateway: Send + Sync {
    fn fetch_update(&self) -> UpdateFetch<'_>;
}

pub(super) fn gateway_client(timeout: Duration) -> Result<reqwest::Client, UpdateGatewayError> {
    vibe_core::http_trust::trust_certificate_environment(
        reqwest::Client::builder()
            .connect_timeout(timeout)
            .read_timeout(timeout)
            .redirect(reqwest::redirect::Policy::none()),
    )
    .build()
    .map_err(|_| UpdateGatewayError::new(UpdateGatewayCause::RequestFailed))
}

pub(super) async fn exchange(
    request: reqwest::RequestBuilder,
) -> Result<(u16, Option<String>, Vec<u8>), UpdateGatewayError> {
    let failed = |_| UpdateGatewayError::new(UpdateGatewayCause::RequestFailed);
    let response = request.send().await.map_err(failed)?;
    let status = response.status().as_u16();
    let remaining = response
        .headers()
        .get(RATE_LIMIT_REMAINING_HEADER)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = response.bytes().await.map_err(failed)?;
    Ok((status, remaining, body.to_vec()))
}
