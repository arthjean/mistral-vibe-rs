use thiserror::Error;

pub const TELEMETRY_DEFAULT_BASE_URL: &str = "https://api.mistral.ai";
pub const TELEMETRY_PATH: &str = "/v1/datalake/events";
pub const TELEMETRY_DEFAULT_API_KEY_VARIABLE: &str = "MISTRAL_API_KEY";
pub const TELEMETRY_TIMEOUT_SECONDS: u64 = 5;
pub const TELEMETRY_MAX_KEEPALIVE_CONNECTIONS: usize = 5;
pub const TELEMETRY_MAX_CONNECTIONS: usize = 10;
pub const TELEMETRY_AUTHORIZATION_SCHEME: &str = "Bearer";
pub const TELEMETRY_CALL_SOURCE: &str = "vibe_code";
pub const TELEMETRY_HOST_KIND: &str = "local";
pub const TELEMETRY_ATTACHMENT_IMAGE: &str = "image";
const VERSION: &str = env!("CARGO_PKG_VERSION");

#[must_use]
pub const fn version() -> &'static str {
    VERSION
}
const MAX_SAFE_LABEL_BYTES: usize = 128;

mod census;
mod context;
mod delivery;
mod host;
mod observer;
pub mod records;
mod target;
mod vocabulary;

pub use census::{
    ExperimentAssignment, ExperimentCensus, HARNESS_LEGACY, HARNESS_UNIFIED, LaunchContext,
    TelemetryBaseMetadata, TelemetryCallType, TelemetryRequestMetadata, attachment_counts,
    harness_backend,
};
pub use context::{
    DeclaredLaunch, ExperimentExposures, SessionParents, SessionReset, SessionResets,
    TelemetryContext,
};
pub use delivery::{
    ReqwestTelemetryTransport, TelemetryEnvelope, TelemetryFuture, TelemetryTransport,
    merge_properties, telemetry_headers,
};
#[cfg(test)]
pub(crate) use host::terminal_emulator_from;
pub use host::{detect_terminal_emulator, platform_arch, platform_id, platform_version};
pub use observer::{
    ClientTelemetry, NoClientTelemetry, TelemetryClient, TelemetryConfigGetter,
    TelemetryEventObserver, TelemetryOutcome,
};
pub use records::TelemetryRecord;
pub use target::{
    TelemetryConfig, TelemetryTarget, is_active_model_mistral, mistral_provider,
    telemetry_endpoint, telemetry_user_agent,
};
pub use vocabulary::{TelemetryAttributes, TelemetryEvent, TelemetryField};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TelemetryError {
    #[error("telemetry label is not an allowed bounded identifier")]
    UnsafeLabel,
    #[error("telemetry correlation identifier is invalid")]
    InvalidIdentifier,
    #[error("telemetry credential cannot be represented as an authorization header")]
    InvalidCredential,
    #[error("telemetry user agent cannot be represented as a header")]
    InvalidAgent,
    #[error("telemetry transport could not be initialized")]
    TransportSetup,
    #[error("telemetry delivery failed")]
    Delivery,
    #[error("telemetry endpoint rejected the event with HTTP {0}")]
    Rejected(u16),
}

fn validate_safe_label(value: &str) -> Result<(), TelemetryError> {
    let lowercase = value.to_ascii_lowercase();
    if value.is_empty()
        || value.len() > MAX_SAFE_LABEL_BYTES
        || ["sk-", "token", "secret", "password", "credential"]
            .iter()
            .any(|pattern| lowercase.contains(pattern))
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(TelemetryError::UnsafeLabel);
    }
    Ok(())
}

fn validate_safe_identifier(value: &str) -> Result<(), TelemetryError> {
    if value.is_empty()
        || value.len() > MAX_SAFE_LABEL_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b':'))
    {
        return Err(TelemetryError::InvalidIdentifier);
    }
    Ok(())
}

#[cfg(test)]
mod telemetry_parity_tests;

#[cfg(test)]
mod telemetry_tests;
