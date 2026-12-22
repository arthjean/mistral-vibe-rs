use std::sync::Mutex;
use std::time::Duration;

use super::{
    IdentityEntity, IdentityFuture, IdentityHttpResponse, IdentityRequest, IdentityResolver,
    IdentityResult, IdentityTransport, IdentityTransportError,
};
use crate::sync::lock;

#[derive(Debug, Clone)]
pub enum Outcome {
    Answer { status: u16, body: String },
    Failure,
}

impl Outcome {
    pub fn ok(body: &str) -> Self {
        Self::Answer {
            status: 200,
            body: body.to_owned(),
        }
    }

    pub fn status(status: u16) -> Self {
        Self::Answer {
            status,
            body: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct RecordedIdentityRequest {
    pub method: String,
    pub url: String,
    pub header_names: Vec<String>,
    pub bearer_carries_key: bool,
    pub timeout: Option<Duration>,
}

#[derive(Debug)]
pub struct RecordingIdentityTransport {
    outcome: Outcome,
    api_key: String,
    requests: Mutex<Vec<RecordedIdentityRequest>>,
}

impl RecordingIdentityTransport {
    pub fn new(outcome: Outcome, api_key: &str) -> Self {
        Self {
            outcome,
            api_key: api_key.to_owned(),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn answering(body: &str, api_key: &str) -> Self {
        Self::new(Outcome::ok(body), api_key)
    }

    pub fn requests(&self) -> Vec<RecordedIdentityRequest> {
        lock(&self.requests).clone()
    }

    pub fn request_count(&self) -> usize {
        lock(&self.requests).len()
    }
}

impl IdentityTransport for RecordingIdentityTransport {
    fn send<'a>(
        &'a self,
        request: IdentityRequest<'a>,
    ) -> IdentityFuture<'a, Result<IdentityHttpResponse, IdentityTransportError>> {
        let expected = format!("Bearer {}", self.api_key);
        let recorded = RecordedIdentityRequest {
            method: request.method.to_owned(),
            url: request.url.to_owned(),
            header_names: request
                .headers
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            bearer_carries_key: request
                .headers
                .iter()
                .any(|(name, value)| *name == "Authorization" && *value == expected),
            timeout: request.timeout,
        };
        lock(&self.requests).push(recorded);
        let outcome = self.outcome.clone();
        Box::pin(async move {
            match outcome {
                Outcome::Answer { status, body } => Ok(IdentityHttpResponse { status, body }),
                Outcome::Failure => Err(IdentityTransportError),
            }
        })
    }
}

#[derive(Debug, Clone)]
pub struct RecordedResolution {
    pub base_url: String,
    pub timeout: Option<Duration>,
    pub carries_key: bool,
}

#[derive(Debug)]
pub struct RecordingResolver {
    organization: Option<String>,
    api_key: String,
    calls: Mutex<Vec<RecordedResolution>>,
}

impl RecordingResolver {
    pub fn answering(organization: Option<&str>, api_key: &str) -> Self {
        Self {
            organization: organization.map(ToOwned::to_owned),
            api_key: api_key.to_owned(),
            calls: Mutex::new(Vec::new()),
        }
    }

    pub fn calls(&self) -> Vec<RecordedResolution> {
        lock(&self.calls).clone()
    }
}

impl IdentityResolver for RecordingResolver {
    fn resolve<'a>(
        &'a self,
        base_url: &'a str,
        api_key: &'a str,
        timeout: Option<Duration>,
    ) -> IdentityFuture<'a, Option<IdentityResult>> {
        lock(&self.calls).push(RecordedResolution {
            base_url: base_url.to_owned(),
            timeout,
            carries_key: api_key == self.api_key,
        });
        let organization = self.organization.clone();
        Box::pin(async move {
            organization.map(|id| IdentityResult {
                id: "oracle-user".to_owned(),
                email: None,
                first_name: None,
                last_name: None,
                workspace: None,
                organization: Some(IdentityEntity {
                    id,
                    name: "Oracle".to_owned(),
                }),
            })
        })
    }
}
