use std::collections::BTreeMap;

use serde_json::Value as JsonValue;
use toml::{Table, Value};

use super::{ConfigError, ConfigMutation, patch, registry};
use crate::pycompat::pydantic;

const PREFIX: &str = "VIBE_";
const NESTING_DELIMITER: &str = "__";

pub(super) fn environment_table(
    environment: &BTreeMap<String, String>,
) -> Result<Table, ConfigError> {
    let mut mutations = Vec::new();
    for (key, raw) in environment {
        let Some(name) = strip_prefix(key) else {
            continue;
        };
        if raw.is_empty() {
            continue;
        }
        let path = name
            .split(NESTING_DELIMITER)
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>();
        let Some(spec) = path.first().and_then(|field| registry::field(field)) else {
            continue;
        };
        let parsed = match path.as_slice() {
            [_] => typed_value(key, spec, raw)?,
            [_, nested @ ..] => {
                if nested.iter().any(String::is_empty) {
                    return Err(ConfigError::InvalidEnvironmentKey(key.clone()));
                }
                let Some(value) = nested_value(spec, nested, raw) else {
                    continue;
                };
                value
            }
            [] => continue,
        };
        mutations.push(ConfigMutation::set(path, parsed));
    }
    Ok(patch::apply_all(&Table::new(), &mutations)?)
}

fn strip_prefix(key: &str) -> Option<&str> {
    let head = key.get(..PREFIX.len())?;
    head.eq_ignore_ascii_case(PREFIX)
        .then(|| &key[PREFIX.len()..])
        .filter(|name| !name.is_empty())
}

fn typed_value(
    variable: &str,
    spec: &registry::FieldSpec,
    raw: &str,
) -> Result<Value, ConfigError> {
    let invalid = |expected| ConfigError::InvalidEnvironmentValue {
        variable: variable.to_owned(),
        field: spec.name.to_owned(),
        expected,
    };
    match spec.kind {
        registry::FieldKind::Bool => pydantic::lax_bool(raw)
            .map(Value::Boolean)
            .ok_or_else(|| invalid("boolean")),
        registry::FieldKind::Int => pydantic::lax_int(raw)
            .and_then(|number| i64::try_from(number).ok())
            .map(Value::Integer)
            .ok_or_else(|| invalid("integer")),
        registry::FieldKind::Float => finite_number(raw).ok_or_else(|| invalid("number")),
        registry::FieldKind::List | registry::FieldKind::Complex => {
            json_value(raw).ok_or_else(|| invalid("JSON document"))
        }
        registry::FieldKind::Enum | registry::FieldKind::Str => Ok(Value::String(raw.to_owned())),
    }
}

fn nested_value(spec: &registry::FieldSpec, nested: &[String], raw: &str) -> Option<Value> {
    let schema = registry::json_schema();
    let mut cursor = schema.get("properties")?.get(spec.name)?.clone();
    for segment in nested {
        let next = cursor
            .get("properties")
            .and_then(|properties| properties.get(segment))
            .cloned()
            .or_else(|| match cursor.get("additionalProperties") {
                Some(JsonValue::Object(items)) => Some(JsonValue::Object(items.clone())),
                Some(JsonValue::Bool(true)) => Some(JsonValue::Object(serde_json::Map::new())),
                Some(_) => None,
                None => cursor
                    .get("properties")
                    .is_none()
                    .then(|| JsonValue::Object(serde_json::Map::new())),
            })?;
        cursor = next;
    }
    let leaf = match cursor.get("type") {
        Some(JsonValue::String(kind)) => match kind.as_str() {
            "string" => Some(Value::String(raw.to_owned())),
            "boolean" => pydantic::lax_bool(raw).map(Value::Boolean),
            "integer" => pydantic::lax_int(raw)
                .and_then(|number| i64::try_from(number).ok())
                .map(Value::Integer),
            "number" => finite_number(raw),
            _ => None,
        },
        _ => None,
    };
    Some(leaf.unwrap_or_else(|| permissive_environment_value(raw)))
}

fn finite_number(raw: &str) -> Option<Value> {
    pydantic::lax_float(raw)
        .filter(|value| value.is_finite())
        .map(Value::Float)
}

fn json_value(raw: &str) -> Option<Value> {
    serde_json::from_str::<JsonValue>(raw)
        .ok()
        .and_then(|value| Value::try_from(value).ok())
}

fn permissive_environment_value(raw: &str) -> Value {
    json_value(raw)
        .or_else(|| {
            format!("value = {raw}")
                .parse::<Table>()
                .ok()
                .and_then(|mut parsed| parsed.remove("value"))
        })
        .unwrap_or_else(|| Value::String(raw.to_owned()))
}
