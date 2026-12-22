use toml::{Table, Value};

use crate::config::LayeredConfig;

const REASON: &str = "onboarding";

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderCredentialsRequest {
    pub provider: Table,
    pub console_base_url: Option<String>,
    pub vibe_base_url: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCredentialsResult {
    pub provider: bool,
    pub console_base_url: Option<bool>,
    pub vibe_base_url: Option<bool>,
}

impl ProviderCredentialsResult {
    #[must_use]
    pub const fn first_failure(&self) -> Option<&'static str> {
        if !self.provider {
            return Some("provider");
        }
        if matches!(self.console_base_url, Some(false)) {
            return Some("console_base_url");
        }
        if matches!(self.vibe_base_url, Some(false)) {
            return Some("vibe_base_url");
        }
        None
    }
}

#[must_use]
pub fn persist_provider_credentials(
    config: &LayeredConfig,
    request: &ProviderCredentialsRequest,
) -> ProviderCredentialsResult {
    let provider = config.persist_provider(&request.provider, REASON).is_ok();
    let field = |key: &str, value: &Option<String>| {
        value.as_ref().map(|value| {
            config
                .persist_field(key, Value::String(value.clone()), REASON)
                .is_ok()
        })
    };
    ProviderCredentialsResult {
        provider,
        console_base_url: field("console_base_url", &request.console_base_url),
        vibe_base_url: field("vibe_base_url", &request.vibe_base_url),
    }
}
