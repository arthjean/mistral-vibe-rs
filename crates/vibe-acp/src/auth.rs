pub(crate) mod controller;
pub(crate) mod environment;

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;

use serde_json::{Value, json};
use toml::Table;
use vibe_core::auth::{
    AuthState, PersistOutcome, ProviderCredentialsRequest, ProviderCredentialsResult, RemoveError,
    SignInAttempt, SignInError,
};

pub(crate) use controller::AuthController;
pub use environment::ProductionAuthEnvironment;

#[cfg(test)]
mod prose_tests;
#[cfg(test)]
mod sign_in_parity_tests;

const SIGN_IN_TARGET_MISTRAL: &str = "mistral";
const SIGN_IN_TARGET_CUSTOM: &str = "custom";

#[must_use]
pub fn default_vibe_home() -> PathBuf {
    let working_directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    vibe_core::platform::vibe_home_or_local(&working_directory)
}

pub type AuthKeyFuture<'a> = Pin<Box<dyn Future<Output = Result<String, SignInError>> + Send + 'a>>;
pub type AuthAttemptFuture<'a> =
    Pin<Box<dyn Future<Output = Result<SignInAttempt, SignInError>> + Send + 'a>>;
pub type TenantDomainsFuture<'a> = Pin<Box<dyn Future<Output = (Table, String)> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfiguredBases {
    pub console_base_url: String,
    pub vibe_base_url: String,
}

pub trait AcpAuthEnvironment: Send + Sync {
    fn load_provider(&self) -> Table;

    fn assess(&self, env_key: &str) -> io::Result<AuthState>;

    fn persist_api_key(
        &self,
        env_key: &str,
        backend_is_mistral: bool,
        api_key: &str,
        custom_domain: bool,
    ) -> PersistOutcome;

    fn remove_api_key(&self, env_key: &str) -> Result<(), RemoveError>;

    fn load_bases(&self) -> ConfiguredBases;

    fn persist_provider_credentials(
        &self,
        request: &ProviderCredentialsRequest,
    ) -> ProviderCredentialsResult;

    fn resolve_tenant_domains<'a>(
        &'a self,
        provider: Table,
        console_base_url: &'a str,
        api_key: &'a str,
        vibe_base_url: &'a str,
    ) -> TenantDomainsFuture<'a>;

    fn browser_authenticate<'a>(&'a self, provider: &'a Table) -> AuthKeyFuture<'a>;

    fn start_attempt<'a>(&'a self, provider: &'a Table) -> AuthAttemptFuture<'a>;

    fn complete_attempt<'a>(
        &'a self,
        provider: &'a Table,
        attempt: &'a SignInAttempt,
    ) -> AuthKeyFuture<'a>;
}

fn browser_method(method_id: &str) -> Value {
    json!({
        "id": method_id,
        "name": "Sign in with Mistral",
        "description": "Open your browser to connect Mistral Vibe to your Mistral account.",
    })
}

#[must_use]
pub fn setup_command() -> String {
    let binary = if cfg!(windows) { "vibe.exe" } else { "vibe" };
    std::env::current_exe()
        .ok()
        .map(|path| path.with_file_name(binary))
        .filter(|path| path.is_file())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_else(|| binary.to_owned())
}

pub(crate) fn terminal_method() -> Value {
    let command = std::env::current_exe().map_or_else(
        |_| "vibe-acp".to_owned(),
        |path| path.to_string_lossy().into_owned(),
    );
    let args = json!(["--setup"]);
    json!({
        "type": "terminal",
        "id": "vibe-setup",
        "name": "Add an API key",
        "description": "Run the Mistral Vibe setup flow in a terminal to save an API key.",
        "args": args,
        "_meta": {
            "terminal-auth": {
                "command": command,
                "args": args,
                "label": "Vibe setup",
            }
        },
    })
}
