use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use vibe_core::auth::KeyringStore;
use vibe_core::config::DotenvValues;

pub type CredentialLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptionSettings {
    pub model: String,
    pub sample_rate: u32,
    pub encoding: String,
    pub target_streaming_delay_ms: u32,
    pub api_base: String,
    pub api_key_env_var: String,
}

impl TranscriptionSettings {
    pub fn from_config_view(view: &Value) -> Result<Self, String> {
        let model = string_at(view, "/transcription/model/name");
        if model.is_empty() {
            return Err(
                "Voice mode has no transcription model configured; declare a [[transcribe_models]] \
                 entry and name its alias in `active_transcribe_model`"
                    .to_owned(),
            );
        }
        Ok(Self {
            model,
            sample_rate: unsigned_at(view, "/transcription/model/sampleRate"),
            encoding: string_at(view, "/transcription/model/encoding"),
            target_streaming_delay_ms: unsigned_at(
                view,
                "/transcription/model/targetStreamingDelayMs",
            ),
            api_base: string_at(view, "/transcription/provider/apiBase"),
            api_key_env_var: string_at(view, "/transcription/provider/apiKeyEnvVar"),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechSettings {
    pub model: String,
    pub voice: String,
    pub response_format: String,
    pub api_base: String,
    pub api_key_env_var: String,
}

impl SpeechSettings {
    pub fn from_config_view(view: &Value) -> Result<Self, String> {
        let model = string_at(view, "/speech/model/name");
        if model.is_empty() {
            return Err(
                "Narration has no speech model configured; declare a [[tts_models]] entry and \
                 name its alias in `active_tts_model`"
                    .to_owned(),
            );
        }
        Ok(Self {
            model,
            voice: string_at(view, "/speech/model/voice"),
            response_format: string_at(view, "/speech/model/responseFormat"),
            api_base: string_at(view, "/speech/provider/apiBase"),
            api_key_env_var: string_at(view, "/speech/provider/apiKeyEnvVar"),
        })
    }
}

#[must_use]
pub fn resolve_credential(env_var: &str, lookup: &CredentialLookup) -> String {
    if env_var.is_empty() {
        return String::new();
    }
    lookup(env_var)
        .filter(|credential| !credential.is_empty())
        .unwrap_or_default()
}

#[must_use]
pub fn ambient_credentials(vibe_home: &Path) -> CredentialLookup {
    let vibe_home = vibe_home.to_path_buf();
    Arc::new(move |name: &str| {
        DotenvValues::global(&vibe_home)
            .variable(name)
            .filter(|credential| !credential.is_empty())
            .or_else(|| {
                KeyringStore::native()
                    .get_api_key(name)
                    .filter(|credential| !credential.is_empty())
            })
    })
}

#[must_use]
pub fn credential_missing(env_var: &str, lookup: &CredentialLookup) -> bool {
    !env_var.is_empty() && resolve_credential(env_var, lookup).is_empty()
}

fn string_at(view: &Value, pointer: &str) -> String {
    view.pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn unsigned_at(view: &Value, pointer: &str) -> u32 {
    view.pointer(pointer)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .unwrap_or_default()
}
