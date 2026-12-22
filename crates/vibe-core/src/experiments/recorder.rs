use std::sync::Mutex;

use serde_json::Value;

use super::client::{EvalFuture, EvalHttpResponse, EvalRequest, EvalTransport, EvalTransportError};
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
}

#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub url: String,
    pub header_names: Vec<String>,
    pub payload: Value,
}

#[derive(Debug)]
pub struct RecordingTransport {
    outcome: Outcome,
    requests: Mutex<Vec<RecordedRequest>>,
    closes: Mutex<usize>,
}

impl RecordingTransport {
    pub fn new(outcome: Outcome) -> Self {
        Self {
            outcome,
            requests: Mutex::new(Vec::new()),
            closes: Mutex::new(0),
        }
    }

    pub fn answering(body: &str) -> Self {
        Self::new(Outcome::ok(body))
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        lock(&self.requests).clone()
    }

    pub fn request_count(&self) -> usize {
        lock(&self.requests).len()
    }

    pub fn closes(&self) -> usize {
        *lock(&self.closes)
    }
}

impl EvalTransport for RecordingTransport {
    fn send<'a>(
        &'a self,
        request: EvalRequest<'a>,
    ) -> EvalFuture<'a, Result<EvalHttpResponse, EvalTransportError>> {
        let recorded = RecordedRequest {
            method: request.method.to_owned(),
            url: request.url.to_owned(),
            header_names: request
                .headers
                .iter()
                .map(|(name, _)| (*name).to_owned())
                .collect(),
            payload: serde_json::to_value(request.payload).unwrap_or(Value::Null),
        };
        lock(&self.requests).push(recorded);
        let outcome = self.outcome.clone();
        Box::pin(async move {
            match outcome {
                Outcome::Answer { status, body } => Ok(EvalHttpResponse { status, body }),
                Outcome::Failure => Err(EvalTransportError),
            }
        })
    }

    fn close(&self) -> EvalFuture<'_, ()> {
        let mut closes = lock(&self.closes);
        *closes = closes.saturating_add(1);
        drop(closes);
        Box::pin(std::future::ready(()))
    }
}

#[derive(Debug, Default)]
pub struct RecordingSink {
    persisted: Mutex<Vec<super::models::EvalResponse>>,
}

impl RecordingSink {
    pub fn count(&self) -> usize {
        lock(&self.persisted).len()
    }
}

impl super::session::ExperimentStateSink for RecordingSink {
    fn persist(&self, state: &super::models::EvalResponse) {
        lock(&self.persisted).push(state.clone());
    }
}
