use serde_json::{Map, Value};
use vibe_core::pycompat::{self, Dumps};

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[must_use]
pub fn user_agent() -> String {
    format!("mistral-client-python/Mistral-Vibe/{}", VERSION)
}

pub type RequestMetadata = Vec<(String, String)>;

pub type MetadataGetter = std::sync::Arc<dyn Fn() -> RequestMetadata + Send + Sync>;

#[must_use]
pub fn no_metadata() -> MetadataGetter {
    std::sync::Arc::new(Vec::new)
}

#[must_use]
pub fn audio_request_metadata(
    session_id: &str,
    parent_session_id: Option<&str>,
) -> RequestMetadata {
    let mut metadata = vec![
        ("os".to_owned(), vibe_core::telemetry::platform_id()),
        ("version".to_owned(), VERSION.to_owned()),
        ("session_id".to_owned(), session_id.to_owned()),
        ("call_type".to_owned(), "secondary_call".to_owned()),
        ("call_source".to_owned(), "vibe_code".to_owned()),
    ];
    if let Some(os_version) = vibe_core::telemetry::platform_version() {
        metadata.push(("os_version".to_owned(), os_version));
    }
    if let Some(parent) = parent_session_id {
        metadata.push(("parent_session_id".to_owned(), parent.to_owned()));
    }
    metadata
}

#[must_use]
pub fn metadata_object(metadata: &RequestMetadata) -> Value {
    Value::Object(
        metadata
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect::<Map<_, _>>(),
    )
}

#[must_use]
pub fn metadata_header(metadata: &RequestMetadata) -> String {
    pycompat::dumps(&metadata_object(metadata), Dumps::DEFAULT)
}

#[cfg(test)]
mod identity_tests {
    use super::*;

    #[test]
    fn the_header_is_written_as_python_dumps_it() {
        let metadata = vec![
            ("os".to_owned(), "linux".to_owned()),
            ("note".to_owned(), "é\"q".to_owned()),
        ];
        assert_eq!(
            metadata_header(&metadata),
            "{\"os\": \"linux\", \"note\": \"\\u00e9\\\"q\"}"
        );
        assert_eq!(metadata_header(&Vec::new()), "{}");
    }

    #[test]
    fn the_terminal_metadata_names_its_session_and_call() {
        let metadata = audio_request_metadata("session-1", Some("parent-1"));
        let keys = metadata
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            &keys[..5],
            ["os", "version", "session_id", "call_type", "call_source"]
        );
        assert_eq!(keys.last(), Some(&"parent_session_id"));
    }
}
