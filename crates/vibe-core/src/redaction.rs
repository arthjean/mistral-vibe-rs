use serde_json::Value as JsonValue;
use toml::{Table, Value};

pub const REDACTED: &str = "[redacted]";

#[must_use]
pub fn is_sensitive_key(key: &str) -> bool {
    let normalized = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .flat_map(char::to_lowercase)
        .collect::<String>();
    SENSITIVE_FRAGMENTS
        .iter()
        .any(|fragment| normalized.contains(fragment))
}

const SENSITIVE_FRAGMENTS: &[&str] = &[
    "password",
    "secret",
    "token",
    "apikey",
    "authorization",
    "credential",
    "privatekey",
    "accesskey",
    "proxy",
];

#[must_use]
pub fn redact_table(table: &Table) -> JsonValue {
    let mut object = serde_json::Map::new();
    for (key, value) in table {
        let redacted = if is_sensitive_key(key) {
            JsonValue::String(REDACTED.to_owned())
        } else {
            redact_value(value)
        };
        object.insert(key.clone(), redacted);
    }
    JsonValue::Object(object)
}

#[must_use]
pub fn redact_value(value: &Value) -> JsonValue {
    match value {
        Value::String(value) => JsonValue::String(value.clone()),
        Value::Integer(value) => JsonValue::from(*value),
        Value::Float(value) => JsonValue::from(*value),
        Value::Boolean(value) => JsonValue::from(*value),
        Value::Datetime(value) => JsonValue::String(value.to_string()),
        Value::Array(values) => JsonValue::Array(values.iter().map(redact_value).collect()),
        Value::Table(values) => redact_table(values),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sensitive_name_is_recognized_in_every_spelling() {
        for spelling in ["api_key", "apiKey", "API-KEY", "mistral_api_key_env_var"] {
            assert!(is_sensitive_key(spelling), "{spelling}");
        }
        for benign in ["theme", "model", "keyboard", "temperature"] {
            assert!(!is_sensitive_key(benign), "{benign}");
        }
    }

    #[test]
    fn a_benign_key_caught_by_a_fragment_is_still_withheld() {
        assert!(is_sensitive_key("max_tokens"));
        assert!(is_sensitive_key("proxy_timeout"));
    }

    #[test]
    fn the_three_redaction_boundaries_remain_distinct() {
        assert!(is_sensitive_key("private_key"));
        assert!(!is_sensitive_key("gen_ai.input.messages"));

        let attributes = crate::tracing::redaction::RedactionPolicy::Key.redact_attributes(vec![
            opentelemetry::KeyValue::new("gen_ai.input.messages", "a prompt"),
            opentelemetry::KeyValue::new("gen_ai.request.model", "a model"),
        ]);
        let rendered = attributes
            .iter()
            .map(|attribute| {
                (
                    attribute.key.as_str().to_owned(),
                    attribute.value.to_string(),
                )
            })
            .collect::<std::collections::BTreeMap<_, _>>();
        assert_eq!(
            rendered.get("gen_ai.input.messages").map(String::as_str),
            Some(crate::tracing::redaction::REDACTED_VALUE)
        );
        assert_eq!(
            rendered.get("gen_ai.request.model").map(String::as_str),
            Some("a model"),
        );

        assert_eq!(
            crate::integrations::redact("failed: authorization: Bearer abc"),
            "[redacted sensitive error]"
        );
        assert_eq!(
            crate::integrations::redact("the connector is unreachable"),
            "the connector is unreachable"
        );

        assert_ne!(REDACTED, crate::tracing::redaction::REDACTED_VALUE);
    }
}
