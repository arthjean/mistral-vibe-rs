use std::time::Duration;

use vibe_core::pycompat::truthy;

use super::gateway::{
    GATEWAY_TIMEOUT, UpdateFetch, UpdateGateway, UpdateGatewayCause, UpdateGatewayError, exchange,
    gateway_client,
};

pub struct GitHubUpdateGateway {
    owner: String,
    repository: String,
    base_url: String,
    token: Option<String>,
    client: reqwest::Client,
}

const GITHUB_USER_AGENT: &str = concat!(
    "mistral-vibe-rs-update-notifier/",
    env!("CARGO_PKG_VERSION")
);

impl GitHubUpdateGateway {
    pub const DEFAULT_BASE_URL: &'static str = "https://api.github.com";

    const NOT_FOUND_MESSAGE: &'static str = "The releases of this repository could not be read. Export a GITHUB_TOKEN that can read \
         them, then check again.";

    pub fn with_base_url(
        owner: impl Into<String>,
        repository: impl Into<String>,
        base_url: impl Into<String>,
    ) -> Result<Self, UpdateGatewayError> {
        Self::with_timeout(owner, repository, base_url, GATEWAY_TIMEOUT)
    }

    fn with_timeout(
        owner: impl Into<String>,
        repository: impl Into<String>,
        base_url: impl Into<String>,
        timeout: Duration,
    ) -> Result<Self, UpdateGatewayError> {
        Ok(Self {
            owner: owner.into(),
            repository: repository.into(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            token: None,
            client: gateway_client(timeout)?,
        })
    }

    #[must_use]
    pub fn with_token(mut self, token: Option<String>) -> Self {
        self.token = token.filter(|value| !value.trim().is_empty());
        self
    }

    #[must_use]
    pub fn releases_url(&self) -> String {
        format!(
            "{}/repos/{}/{}/releases",
            self.base_url, self.owner, self.repository
        )
    }
}

impl UpdateGateway for GitHubUpdateGateway {
    fn fetch_update(&self) -> UpdateFetch<'_> {
        Box::pin(async move {
            let mut request = self
                .client
                .get(self.releases_url())
                .header("Accept", "application/vnd.github+json")
                .header("User-Agent", GITHUB_USER_AGENT);
            if let Some(token) = &self.token {
                request = request.header("Authorization", format!("Bearer {token}"));
            }
            let (status, remaining, body) = exchange(request).await?;
            resolve_github_response(status, remaining.as_deref(), &body)
        })
    }
}

pub fn resolve_github_response(
    status: u16,
    rate_limit_remaining: Option<&str>,
    body: &[u8],
) -> Result<Option<String>, UpdateGatewayError> {
    if let Some(cause) = github_status_cause(status, rate_limit_remaining) {
        return Err(UpdateGatewayError {
            cause,
            message: (cause == UpdateGatewayCause::NotFound)
                .then(|| GitHubUpdateGateway::NOT_FOUND_MESSAGE.to_owned()),
        });
    }
    let payload: serde_json::Value = serde_json::from_slice(body)
        .map_err(|_| UpdateGatewayError::new(UpdateGatewayCause::InvalidResponse))?;
    Ok(select_latest_release(&payload))
}

#[must_use]
fn github_status_cause(
    status: u16,
    rate_limit_remaining: Option<&str>,
) -> Option<UpdateGatewayCause> {
    if status == 429 || rate_limit_remaining.is_some_and(|value| value == "0") {
        return Some(UpdateGatewayCause::TooManyRequests);
    }
    match status {
        403 => Some(UpdateGatewayCause::Forbidden),
        404 => Some(UpdateGatewayCause::NotFound),
        status if (400..600).contains(&status) => Some(UpdateGatewayCause::ErrorResponse),
        _ => None,
    }
}

#[must_use]
pub fn select_latest_release(payload: &serde_json::Value) -> Option<String> {
    let mut releases = payload
        .as_array()?
        .iter()
        .filter(|release| {
            !release.get("prerelease").is_some_and(truthy)
                && !release.get("draft").is_some_and(truthy)
        })
        .map(|release| {
            (
                release
                    .get("published_at")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default(),
                release,
            )
        })
        .collect::<Vec<_>>();
    releases.sort_by(|left, right| right.0.cmp(left.0));
    releases.into_iter().find_map(|(_, release)| {
        release
            .get("tag_name")
            .and_then(serde_json::Value::as_str)
            .and_then(extract_release_version)
    })
}

#[must_use]
fn extract_release_version(tag_name: &str) -> Option<String> {
    let tag = vibe_core::pycompat::strip(tag_name);
    let version = tag.strip_prefix(['v', 'V']).unwrap_or(tag);
    (!version.is_empty()).then(|| version.to_owned())
}

#[cfg(test)]
mod github_tests;
