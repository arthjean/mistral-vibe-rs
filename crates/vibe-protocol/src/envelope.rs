use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::ProtocolError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum JsonRpcVersion {
    #[default]
    #[serde(rename = "2.0")]
    V2,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum RequestId {
    Integer(i64),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Notification {
    pub jsonrpc: JsonRpcVersion,
    pub method: String,
    pub params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerRequest {
    pub jsonrpc: JsonRpcVersion,
    pub id: RequestId,
    pub method: String,
    pub params: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SuccessResponse {
    pub jsonrpc: JsonRpcVersion,
    pub id: RequestId,
    pub result: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ErrorResponse {
    pub jsonrpc: JsonRpcVersion,
    pub id: RequestId,
    pub error: ProtocolError,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Envelope {
    Notification(Notification),
    Request(ServerRequest),
    Success(SuccessResponse),
    Error(ErrorResponse),
}

#[derive(Debug, Error)]
pub enum ProtocolValidationError {
    #[error("frame is not a JSON object: {0}")]
    NotAnObject(#[source] serde_json::Error),
    #[error("frame declares none of `method`, `result` or `error`")]
    UnknownShape,
    #[error("invalid {kind} frame: {source}")]
    Malformed {
        kind: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

pub fn decode_frame(bytes: &[u8]) -> Result<Envelope, ProtocolValidationError> {
    serde_json::from_slice(bytes).map_err(|untagged| explain(bytes, untagged))
}

fn explain(bytes: &[u8], untagged: serde_json::Error) -> ProtocolValidationError {
    let object = match serde_json::from_slice::<Map<String, Value>>(bytes) {
        Ok(object) => object,
        Err(source) => return ProtocolValidationError::NotAnObject(source),
    };
    let (kind, refusal) = if object.contains_key("error") {
        ("error response", refusal_of::<ErrorResponse>(bytes))
    } else if object.contains_key("result") {
        ("success response", refusal_of::<SuccessResponse>(bytes))
    } else if !object.contains_key("method") {
        return ProtocolValidationError::UnknownShape;
    } else if object.contains_key("id") {
        ("request", refusal_of::<ServerRequest>(bytes))
    } else {
        ("notification", refusal_of::<Notification>(bytes))
    };
    ProtocolValidationError::Malformed {
        kind,
        source: refusal.unwrap_or(untagged),
    }
}

fn refusal_of<T: DeserializeOwned>(bytes: &[u8]) -> Option<serde_json::Error> {
    serde_json::from_slice::<T>(bytes).err()
}

#[must_use]
#[expect(
    clippy::expect_used,
    reason = "Envelope is JSON-native by construction; serialization cannot fail"
)]
pub fn encode_frame(frame: &Envelope) -> Vec<u8> {
    serde_json::to_vec(frame).expect("Envelope serialization is infallible")
}

#[cfg(test)]
mod envelope_tests;
