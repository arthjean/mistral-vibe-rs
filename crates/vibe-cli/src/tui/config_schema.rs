use serde_json::Value;

pub(super) fn declared_types(schema: &Value) -> Vec<&str> {
    match schema.get("type") {
        Some(Value::String(kind)) => vec![kind.as_str()],
        Some(Value::Array(kinds)) => kinds.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    }
}

pub(super) fn field_is_secret<'a>(path: impl IntoIterator<Item = &'a str>, schema: &Value) -> bool {
    schema.get("writeOnly").and_then(Value::as_bool) == Some(true)
        || schema.get("format").and_then(Value::as_str) == Some("password")
        || path.into_iter().any(|segment| {
            let normalized = segment.to_ascii_lowercase();
            normalized.contains("password")
                || normalized.contains("secret")
                || normalized.contains("api_key")
                || normalized.contains("token")
        })
}

#[cfg(test)]
mod config_schema_tests;
