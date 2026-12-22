use serde_json::Value as JsonValue;
use toml::Table;
pub use vibe_core::auth::{
    DEFAULT_CONSOLE_BASE_URL, DEFAULT_VIBE_BASE_URL, configured_custom_api_base,
    configured_custom_domain, default_mistral_provider, is_likely_mistral_private_cloud_domain,
    is_valid_custom_domain, resolve_api_key_provider, resolve_browser_auth_urls,
    supports_browser_sign_in,
};

pub const DEFAULT_THEME: &str = "auto";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainFeedback {
    Valid,
    Warning,
    Invalid,
}

impl DomainFeedback {
    #[must_use]
    pub const fn box_class(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Warning => "warning",
            Self::Invalid => "invalid",
        }
    }

    #[must_use]
    pub const fn feedback_class(self) -> &'static str {
        match self {
            Self::Valid => "success",
            Self::Warning => "warning",
            Self::Invalid => "error",
        }
    }
}

#[must_use]
pub fn domain_feedback(value: &str) -> DomainFeedback {
    if !is_valid_custom_domain(value) {
        return DomainFeedback::Invalid;
    }
    if !value.trim().is_empty() && is_likely_mistral_private_cloud_domain(value) {
        return DomainFeedback::Warning;
    }
    DomainFeedback::Valid
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiBaseFeedback {
    Valid,
    Invalid,
}

impl ApiBaseFeedback {
    #[must_use]
    pub const fn box_class(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Invalid => "invalid",
        }
    }

    #[must_use]
    pub const fn feedback_class(self) -> &'static str {
        match self {
            Self::Valid => "success",
            Self::Invalid => "error",
        }
    }
}

#[must_use]
pub fn is_valid_optional_custom_domain(value: &str) -> bool {
    let stripped = value.trim();
    stripped.is_empty() || is_valid_custom_domain(stripped)
}

#[must_use]
pub fn api_base_feedback(value: &str) -> Option<ApiBaseFeedback> {
    if value.trim().is_empty() {
        return None;
    }
    Some(if is_valid_optional_custom_domain(value) {
        ApiBaseFeedback::Valid
    } else {
        ApiBaseFeedback::Invalid
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedbackLine {
    Domain(DomainFeedback),
    ApiBase(ApiBaseFeedback),
}

impl FeedbackLine {
    #[must_use]
    pub const fn feedback_class(self) -> &'static str {
        match self {
            Self::Domain(feedback) => feedback.feedback_class(),
            Self::ApiBase(feedback) => feedback.feedback_class(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OnboardingContext {
    pub provider: Table,
    pub vibe_base_url: String,
    pub console_base_url: String,
    pub theme: String,
}

impl OnboardingContext {
    #[must_use]
    pub fn from_effective_config(config: Option<&JsonValue>) -> Self {
        let field = |name: &str| config.and_then(|config| config.get(name));
        let provider = vibe_core::auth::resolve_active_provider(
            field("active_model").and_then(JsonValue::as_str),
            field("models"),
            field("providers"),
        );
        Self {
            provider,
            vibe_base_url: field("vibe_base_url")
                .and_then(JsonValue::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or(DEFAULT_VIBE_BASE_URL)
                .to_owned(),
            console_base_url: field("console_base_url")
                .and_then(JsonValue::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or(DEFAULT_CONSOLE_BASE_URL)
                .to_owned(),
            theme: field("theme")
                .and_then(JsonValue::as_str)
                .filter(|value| !value.is_empty())
                .unwrap_or(DEFAULT_THEME)
                .to_owned(),
        }
    }

    #[must_use]
    pub fn supports_browser_sign_in(&self) -> bool {
        supports_browser_sign_in(&self.provider)
    }
}
