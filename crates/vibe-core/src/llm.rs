use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde_json::{Map, Value};

pub mod adapter;
pub mod anthropic;
pub mod availability;
pub mod call;
pub mod chat;
pub mod completion;
pub mod error;
pub mod generic;
pub mod mistral;
pub mod pump;
pub mod responses;
pub mod retry;
pub mod sse;
pub mod transport;
pub mod types;
pub mod utility;
pub mod vertex;

#[cfg(test)]
mod availability_parity_tests;
#[cfg(test)]
mod backend_parity_tests;

use error::{BackendFailure, KeyOrigin, KeySource, LocalFailure};
use pump::ChunkStream;
use retry::{Clock, RetryObserver};
use types::{Chunk, Message, Tool, ToolChoice};

use crate::provider::config::{ApiSettings, BackendKind, ModelConfig, ProviderConfig};

pub trait Credentials: Send + Sync {
    fn resolve(&self, variable: &str) -> Option<(String, KeyOrigin)>;
}

pub struct AmbientCredentials {
    dotenv: crate::config::DotenvValues,
    keyring: crate::auth::KeyringStore,
}

impl AmbientCredentials {
    #[must_use]
    pub fn new(dotenv: crate::config::DotenvValues, keyring: crate::auth::KeyringStore) -> Self {
        Self { dotenv, keyring }
    }
}

impl Credentials for AmbientCredentials {
    fn resolve(&self, variable: &str) -> Option<(String, KeyOrigin)> {
        if variable.is_empty() {
            return None;
        }
        if let Some(value) = self
            .dotenv
            .variable(variable)
            .filter(|value| !value.is_empty())
        {
            return Some((
                value,
                KeyOrigin {
                    source: KeySource::Environment,
                    variable: variable.to_owned(),
                },
            ));
        }
        self.keyring
            .get_api_key(variable)
            .filter(|value| !value.is_empty())
            .map(|value| {
                (
                    value,
                    KeyOrigin {
                        source: KeySource::Keyring,
                        variable: variable.to_owned(),
                    },
                )
            })
    }
}

#[derive(Debug, Clone, Default)]
pub struct MapCredentials(pub BTreeMap<String, String>);

impl Credentials for MapCredentials {
    fn resolve(&self, variable: &str) -> Option<(String, KeyOrigin)> {
        if variable.is_empty() {
            return None;
        }
        self.0
            .get(variable)
            .filter(|value| !value.is_empty())
            .map(|value| {
                (
                    value.clone(),
                    KeyOrigin {
                        source: KeySource::Environment,
                        variable: variable.to_owned(),
                    },
                )
            })
    }
}

pub type TokenFuture<'a> = Pin<Box<dyn Future<Output = Result<String, LocalFailure>> + Send + 'a>>;

pub trait VertexAccess: Send + Sync {
    fn access_token(&self) -> TokenFuture<'_>;

    fn base_url(&self, region: &str) -> String {
        vertex::base_url(region)
    }
}

#[derive(Clone)]
pub struct BackendContext {
    pub api: ApiSettings,
    pub clock: Arc<dyn Clock>,
    pub credentials: Arc<dyn Credentials>,
    pub vertex: Arc<dyn VertexAccess>,
}

impl BackendContext {
    #[must_use]
    pub fn ambient(api: ApiSettings, credentials: Arc<dyn Credentials>) -> Self {
        Self {
            api,
            clock: Arc::new(retry::SystemClock::default()),
            credentials,
            vertex: vertex::shared_credentials(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelRequest<'a> {
    pub model: &'a ModelConfig,
    pub messages: &'a [Message],
    pub temperature: f64,
    pub tools: Option<&'a [Tool]>,
    pub max_tokens: Option<u64>,
    pub tool_choice: Option<&'a ToolChoice>,
    pub extra_headers: &'a [(String, String)],
    pub metadata: Option<&'a Map<String, Value>>,
    pub unified: bool,
}

pub enum Backend {
    Mistral(mistral::MistralBackend),
    Generic(generic::GenericBackend),
}

impl Backend {
    pub fn new(provider: ProviderConfig, context: BackendContext) -> Result<Self, LocalFailure> {
        match provider.backend {
            BackendKind::Mistral => {
                mistral::MistralBackend::new(provider, context).map(Self::Mistral)
            }
            BackendKind::Generic => {
                generic::GenericBackend::new(provider, context).map(Self::Generic)
            }
        }
    }

    #[must_use]
    pub fn endpoint(&self, model: &str) -> String {
        match self {
            Self::Mistral(backend) => backend.endpoint(),
            Self::Generic(backend) => backend.endpoint(model),
        }
    }

    pub async fn complete(
        &self,
        request: &ModelRequest<'_>,
        retries: &dyn RetryObserver,
    ) -> Result<Chunk, BackendFailure> {
        match self {
            Self::Mistral(backend) => backend.complete(request, retries).await,
            Self::Generic(backend) => backend.complete(request, retries).await,
        }
    }

    pub async fn complete_streaming<'a>(
        &'a self,
        request: &ModelRequest<'_>,
        retries: &dyn RetryObserver,
    ) -> Result<ChunkStream<'a>, BackendFailure> {
        match self {
            Self::Mistral(backend) => backend.complete_streaming(request, retries).await,
            Self::Generic(backend) => backend.complete_streaming(request, retries).await,
        }
    }
}
