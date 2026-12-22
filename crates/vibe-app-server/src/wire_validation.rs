mod custom;
mod schema;
mod walk;

use std::collections::BTreeMap;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use vibe_protocol::{InvalidParamsIssue, PathSegment};

use schema::SCHEMA;
use walk::Walk;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Issue {
    pub(crate) path: Vec<PathSegment>,
    pub(crate) kind: &'static str,
    pub(crate) message: String,
}

impl Issue {
    pub(crate) fn wire(&self) -> InvalidParamsIssue {
        InvalidParamsIssue {
            path: self.path.clone(),
            message: self.message.clone(),
        }
    }
}

pub(crate) fn ordered_params(frame: &[u8]) -> Option<Value> {
    #[derive(Deserialize)]
    struct Frame {
        params: Option<Value>,
    }
    serde_json::from_slice::<Frame>(frame)
        .ok()
        .and_then(|frame| frame.params)
}

pub(crate) fn validate_method(method: &str, params: &Value) -> Result<Value, Vec<Issue>> {
    match SCHEMA.methods.get(method) {
        Some(Some(model)) => validate_model_named(model, params),
        _ => Ok(params.clone()),
    }
}

pub(crate) fn validate_params<T: DeserializeOwned>(
    method: &str,
    params: &BTreeMap<String, Value>,
) -> Result<T, Vec<InvalidParamsIssue>> {
    let input = Value::Object(crate::params::object_of(params));
    let validated = validate_method(method, &input)
        .map_err(|issues| issues.iter().map(Issue::wire).collect::<Vec<_>>())?;
    serde_json::from_value(validated).map_err(|error| {
        vec![InvalidParamsIssue {
            path: Vec::new(),
            message: format!("Invalid request parameters: {error}"),
        }]
    })
}

pub(crate) fn validate_lifecycle(frame: &str, params: &Value) -> Result<Value, Vec<Issue>> {
    match SCHEMA.lifecycle.get(frame) {
        Some(model) => validate_model_named(model, params),
        None => Ok(params.clone()),
    }
}

pub(crate) fn validate_nested_field(
    method: &str,
    field: &str,
    value: &Value,
) -> Result<Value, Vec<Issue>> {
    let Some(schema) = SCHEMA
        .nested
        .get(method)
        .and_then(|model| SCHEMA.defs.get(model))
        .and_then(|model| {
            model
                .fields
                .iter()
                .find(|candidate| candidate.alias == field)
        })
        .map(|field| &field.schema)
    else {
        return Ok(value.clone());
    };
    let mut walk = Walk::default();
    let validated = walk.node(schema, value, &mut Vec::new());
    if walk.issues.is_empty() {
        Ok(validated.unwrap_or(Value::Null))
    } else {
        Err(walk.issues)
    }
}

pub(crate) fn validate_model_named(model: &str, input: &Value) -> Result<Value, Vec<Issue>> {
    let mut walk = Walk::default();
    let value = walk.model(model, input, &mut Vec::new(), false);
    if walk.issues.is_empty() {
        Ok(value.unwrap_or(Value::Null))
    } else {
        Err(walk.issues)
    }
}

#[cfg(test)]
mod in_process_tests;
#[cfg(test)]
mod wire_validation_tests;
