use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::observability::{self, LogLevel};
use crate::sync::lock;

use super::EVAL_REQUEST_TIMEOUT;
use super::models::{EvalResponse, ExperimentAttributes};

const FAILING_STATUS: u16 = 400;

#[derive(Debug, Clone, Serialize)]
pub struct EvalPayload {
    pub attributes: ExperimentAttributes,
    #[serde(rename = "forcedVariations")]
    pub forced_variations: serde_json::Map<String, serde_json::Value>,
    #[serde(rename = "forcedFeatures")]
    pub forced_features: Vec<serde_json::Value>,
    pub url: String,
}

impl EvalPayload {
    #[must_use]
    pub fn new(attributes: ExperimentAttributes) -> Self {
        Self {
            attributes,
            forced_variations: serde_json::Map::new(),
            forced_features: Vec::new(),
            url: String::new(),
        }
    }
}

#[derive(Debug)]
pub struct EvalRequest<'a> {
    pub method: &'static str,
    pub url: &'a str,
    pub headers: &'a [(&'a str, &'a str)],
    pub payload: &'a EvalPayload,
}

#[derive(Debug, Clone)]
pub struct EvalHttpResponse {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EvalTransportError;

pub type EvalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait EvalTransport: Send + Sync {
    fn send<'a>(
        &'a self,
        request: EvalRequest<'a>,
    ) -> EvalFuture<'a, Result<EvalHttpResponse, EvalTransportError>>;

    fn close(&self) -> EvalFuture<'_, ()>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvalFailure {
    Transport,
    Status(u16),
    Body,
    Payload,
}

impl EvalFailure {
    #[must_use]
    pub fn report(&self) -> (LogLevel, String) {
        let message = match self {
            Self::Transport => "experiment lookup: the eval request did not complete".to_owned(),
            Self::Status(status) => {
                format!("experiment lookup: the eval endpoint answered status {status}")
            }
            Self::Body => {
                "experiment lookup: the eval endpoint answered a body that is not JSON".to_owned()
            }
            Self::Payload => {
                "experiment lookup: the eval endpoint answered JSON this build cannot read"
                    .to_owned()
            }
        };
        (LogLevel::Warning, message)
    }
}

enum TransportSource {
    Lazy,
    Supplied(Arc<dyn EvalTransport>),
}

pub struct RemoteEvalClient {
    url: Option<String>,
    source: TransportSource,
    transport: Mutex<Option<Arc<dyn EvalTransport>>>,
}

impl RemoteEvalClient {
    #[must_use]
    pub fn from_settings(api_host: &str, client_key: &str) -> Self {
        Self::with_url(super::build_eval_url(api_host, client_key))
    }

    #[must_use]
    pub fn with_url(url: Option<String>) -> Self {
        Self {
            url,
            source: TransportSource::Lazy,
            transport: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn with_transport(url: Option<String>, transport: Arc<dyn EvalTransport>) -> Self {
        Self {
            url,
            source: TransportSource::Supplied(Arc::clone(&transport)),
            transport: Mutex::new(Some(transport)),
        }
    }

    #[must_use]
    pub fn url(&self) -> Option<&str> {
        self.url.as_deref()
    }

    pub async fn evaluate(&self, attributes: &ExperimentAttributes) -> Option<EvalResponse> {
        match self.attempt(attributes).await {
            Some(Ok(response)) => Some(response),
            Some(Err(failure)) => {
                let (level, message) = failure.report();
                observability::log(level, &message);
                None
            }
            None => None,
        }
    }

    pub(crate) async fn attempt(
        &self,
        attributes: &ExperimentAttributes,
    ) -> Option<Result<EvalResponse, EvalFailure>> {
        let url = self.url.as_deref()?;
        Some(self.request(url, attributes).await)
    }

    async fn request(
        &self,
        url: &str,
        attributes: &ExperimentAttributes,
    ) -> Result<EvalResponse, EvalFailure> {
        let payload = EvalPayload::new(attributes.clone());
        let transport = self.transport().ok_or(EvalFailure::Transport)?;
        let response = transport
            .send(EvalRequest {
                method: "POST",
                url,
                headers: &[],
                payload: &payload,
            })
            .await
            .map_err(|_| EvalFailure::Transport)?;
        if response.status >= FAILING_STATUS {
            return Err(EvalFailure::Status(response.status));
        }
        serde_json::from_str::<serde::de::IgnoredAny>(&response.body)
            .map_err(|_| EvalFailure::Body)?;
        serde_json::from_str::<EvalResponse>(&response.body).map_err(|_| EvalFailure::Payload)
    }

    fn transport(&self) -> Option<Arc<dyn EvalTransport>> {
        let mut slot = lock(&self.transport);
        if let Some(transport) = slot.as_ref() {
            return Some(Arc::clone(transport));
        }
        let built: Arc<dyn EvalTransport> = match &self.source {
            TransportSource::Lazy => Arc::new(ReqwestEvalTransport::try_new().ok()?),
            TransportSource::Supplied(transport) => Arc::clone(transport),
        };
        *slot = Some(Arc::clone(&built));
        Some(built)
    }

    pub async fn close(&self) {
        let taken = lock(&self.transport).take();
        if let Some(transport) = taken {
            transport.close().await;
        }
    }
}

impl std::fmt::Debug for RemoteEvalClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RemoteEvalClient")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

pub struct ReqwestEvalTransport {
    client: reqwest::Client,
}

impl ReqwestEvalTransport {
    pub fn try_new() -> Result<Self, EvalTransportError> {
        let client = reqwest::Client::builder()
            .timeout(EVAL_REQUEST_TIMEOUT)
            .connect_timeout(EVAL_REQUEST_TIMEOUT)
            .build()
            .map_err(|_| EvalTransportError)?;
        Ok(Self { client })
    }
}

impl EvalTransport for ReqwestEvalTransport {
    fn send<'a>(
        &'a self,
        request: EvalRequest<'a>,
    ) -> EvalFuture<'a, Result<EvalHttpResponse, EvalTransportError>> {
        Box::pin(async move {
            let mut builder = self.client.post(request.url).json(request.payload);
            for (name, value) in request.headers {
                builder = builder.header(*name, *value);
            }
            let response = builder.send().await.map_err(|_| EvalTransportError)?;
            let status = response.status().as_u16();
            let body = response.text().await.map_err(|_| EvalTransportError)?;
            Ok(EvalHttpResponse { status, body })
        })
    }

    fn close(&self) -> EvalFuture<'_, ()> {
        Box::pin(std::future::ready(()))
    }
}
