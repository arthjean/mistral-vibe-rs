use serde_json::{Value as JsonValue, json};
use toml::{Table, Value};

use super::ConfigSnapshot;
use crate::middleware::{CompactionSettings, DEFAULT_COMPACTION_PROMPT_ID};
use crate::provider::config::ThinkingLevel;

const AUDIO_CLIENT: &str = "mistral";
const TRANSCRIBE_SAMPLE_RATE: i64 = 16_000;
const TRANSCRIBE_ENCODING: &str = "pcm_s16le";
const TRANSCRIBE_LANGUAGE: &str = "en";
const TRANSCRIBE_STREAMING_DELAY_MS: i64 = 500;
const TRANSCRIBE_API_BASE: &str = "wss://api.mistral.ai";
const SPEECH_VOICE: &str = "gb_jane_neutral";
const SPEECH_RESPONSE_FORMAT: &str = "wav";
const SPEECH_API_BASE: &str = "https://api.mistral.ai";

impl ConfigSnapshot {
    #[must_use]
    pub fn config_view(&self) -> JsonValue {
        let active_model = self.active_model_view();
        let images_supported = active_model
            .get("supportsImages")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        json!({
            "activeModel": active_model,
            "activeModelPinned": self.active_model_pinned(),
            "imagesSupported": images_supported,
            "awaitingExperimentModel": self.awaiting_experiment_model,
            "defaultModelAlias": super::models::default_model_alias(&self.effective)
                .unwrap_or(super::registry::DEFAULT_ACTIVE_MODEL_ALIAS),
            "defaultAgent": self.string_field("default_agent", "accept-edits"),
            "theme": self.string_field("theme", "default"),
            "logLevel": self.effective.get("log_level").and_then(Value::as_str),
            "disableWelcomeBannerAnimation": self.bool_field("disable_welcome_banner_animation", false),
            "showGreeting": self.bool_field("show_greeting", true),
            "autocopyToClipboard": self.bool_field("autocopy_to_clipboard", true),
            "fileWatcherForAutocomplete": self.bool_field("file_watcher_for_autocomplete", true),
            "askConfirmationOnExit": self.bool_field("ask_confirmation_on_exit", true),
            "voiceModeEnabled": self.bool_field("voice_mode_enabled", false),
            "narratorEnabled": self.bool_field("narrator_enabled", false),
            "showThinkingNodes": self.bool_field("show_thinking_nodes", false),
            "showSubagentStatusList": self.bool_field("show_subagent_status_list", true),
            "worktreeLimit": self.worktree_limit(),
            "enableUpdateChecks": self.bool_field("enable_update_checks", true),
            "enableNotifications": self.bool_field("enable_notifications", true),
            "enableSystemTrustStore": self.bool_field("enable_system_trust_store", false),
            "experimentalEnableTabStatus": self.bool_field("experimental_enable_tab_status", true),
            "enableTelemetry": self.bool_field("enable_telemetry", true),
            "experimentalEnableRegistrySkills": self.bool_field("experimental_enable_registry_skills", false),
            "models": self.model_views(),
            "transcribeModels": self.audio_aliases("transcribe_models"),
            "ttsModels": self.audio_aliases("tts_models"),
            "transcription": {
                "model": self.transcribe_model_view(),
                "provider": self.audio_provider_view(
                    "transcribe_providers",
                    self.active_audio_entry("transcribe_models", "active_transcribe_model"),
                ),
            },
            "speech": {
                "model": self.tts_model_view(),
                "provider": self.audio_provider_view(
                    "tts_providers",
                    self.active_audio_entry("tts_models", "active_tts_model"),
                ),
            },
            "validationWarnings": self.validation_warnings,
        })
    }

    fn active_model_pinned(&self) -> bool {
        let persisted = match self.selected_target {
            super::ConfigTarget::User => Some(super::ConfigLayerKind::UserToml),
            super::ConfigTarget::Project => Some(super::ConfigLayerKind::ProjectToml),
            super::ConfigTarget::Ephemeral => None,
        };
        let named = |values: &Table| {
            values
                .get("active_model")
                .and_then(Value::as_str)
                .is_some_and(|alias| alias != super::registry::UNPINNED_ACTIVE_MODEL)
        };
        named(&self.effective)
            && self.layer_values.iter().any(|layer| {
                (Some(layer.kind) == persisted || layer.kind == super::ConfigLayerKind::Runtime)
                    && named(&layer.values)
            })
    }

    #[must_use]
    pub fn worktree_limit(&self) -> usize {
        self.effective
            .get("worktree_limit")
            .and_then(Value::as_integer)
            .filter(|limit| (0..=100).contains(limit))
            .and_then(|limit| usize::try_from(limit).ok())
            .unwrap_or(15)
    }

    #[must_use]
    pub fn active_provider(&self) -> Option<Table> {
        let provider = self.active_model()?.get("provider")?.as_str()?.to_owned();
        self.entries("providers")
            .into_iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == Some(provider.as_str()))
    }

    #[must_use]
    pub fn compaction_settings(&self) -> CompactionSettings {
        let active = self.active_model();
        let threshold = active
            .as_ref()
            .and_then(|entry| entry.get("auto_compact_threshold"))
            .or_else(|| self.effective.get("auto_compact_threshold"))
            .and_then(Value::as_integer)
            .and_then(|threshold| u64::try_from(threshold).ok())
            .unwrap_or_default();
        let configured = super::effective::usable_compaction_model(&self.effective);
        let compaction_field = |field: &str| {
            configured
                .and_then(|entry| entry.get(field))
                .or_else(|| active.as_ref().and_then(|entry| entry.get(field)))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        let compaction_model = compaction_field("name");
        let compaction_model_alias = compaction_field("alias");
        CompactionSettings {
            auto_compact_threshold: threshold,
            compaction_model,
            compaction_model_alias,
            compaction_prompt_id: self
                .string_field("compaction_prompt_id", DEFAULT_COMPACTION_PROMPT_ID),
            context_warnings: self.bool_field("context_warnings", false),
            raise_on_compaction_failure: self.bool_field("raise_on_compaction_failure", false),
        }
    }

    #[must_use]
    pub fn active_model_pricing(&self) -> (f64, f64, Option<f64>) {
        let Some(entry) = self.active_model() else {
            return (0.0, 0.0, None);
        };
        let price = |key: &str| {
            entry.get(key).and_then(|value| match value {
                Value::Float(price) => Some(*price),
                Value::Integer(price) => Some(*price as f64),
                _ => None,
            })
        };
        (
            price("input_price").unwrap_or_default(),
            price("output_price").unwrap_or_default(),
            price("cached_input_price"),
        )
    }

    #[must_use]
    pub fn active_model_display_name(&self) -> Option<String> {
        self.active_model()?
            .get("display_name")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }

    pub(super) fn active_model(&self) -> Option<Table> {
        let alias = self.active_model_alias()?;
        let mut entry = super::models::active_model_entry(&self.effective)?.clone();
        entry
            .entry("alias".to_owned())
            .or_insert_with(|| Value::String(alias.to_owned()));
        Some(entry)
    }

    fn active_model_view(&self) -> JsonValue {
        self.active_model()
            .map_or_else(empty_model_view, |entry| model_view(&entry, ""))
    }

    #[must_use]
    pub fn unified_config_view(&self) -> JsonValue {
        let mut view = self.config_view();
        let describable = self.vision_fallback_model().is_some();
        let Some(fields) = view.as_object_mut() else {
            return view;
        };
        let linked = |model: &mut JsonValue| {
            if let Some(model) = model.as_object_mut()
                && model.get("imageDelivery").is_some_and(JsonValue::is_null)
            {
                model.insert("imageDelivery".to_owned(), json!("resource_link"));
            }
        };
        if let Some(active) = fields.get_mut("activeModel") {
            linked(active);
        }
        if let Some(JsonValue::Array(models)) = fields.get_mut("models") {
            models.iter_mut().for_each(linked);
        }
        if describable {
            fields.insert("imagesSupported".to_owned(), json!(true));
        }
        view
    }

    #[must_use]
    pub fn vision_fallback_model(&self) -> Option<Table> {
        let vision_model = self.effective.get("vision_model").and_then(Value::as_table);
        let Some(active) = self.active_model() else {
            return vision_model.cloned();
        };
        if supports_images(&active) {
            return None;
        }
        if let Some(vision_model) = vision_model {
            return Some(vision_model.clone());
        }
        let provider = active.get("provider").and_then(Value::as_str);
        self.available_models().into_iter().find(|entry| {
            supports_images(entry) && entry.get("provider").and_then(Value::as_str) == provider
        })
    }

    fn available_models(&self) -> Vec<Table> {
        let Some(models) = self.effective.get("models") else {
            return Vec::new();
        };
        match models {
            Value::Table(models) => {
                let order = super::models::model_order(&self.layer_values);
                let rank = |alias: &str| {
                    order
                        .iter()
                        .position(|declared| declared == alias)
                        .unwrap_or(order.len())
                };
                let available = super::models::available_model_aliases(&self.effective);
                let mut entries = models
                    .iter()
                    .filter(|(alias, _)| available.contains(&alias.as_str()))
                    .collect::<Vec<_>>();
                entries.sort_by_key(|(alias, _)| rank(alias));
                entries
                    .into_iter()
                    .filter_map(|(alias, entry)| {
                        let mut entry = entry.as_table()?.clone();
                        entry
                            .entry("alias".to_owned())
                            .or_insert_with(|| Value::String(alias.clone()));
                        Some(entry)
                    })
                    .collect()
            }
            Value::Array(models) => models.iter().filter_map(Value::as_table).cloned().collect(),
            _ => Vec::new(),
        }
    }

    fn model_views(&self) -> JsonValue {
        JsonValue::Array(
            self.available_models()
                .iter()
                .map(|entry| model_view(entry, ""))
                .collect(),
        )
    }

    fn audio_aliases(&self, key: &str) -> JsonValue {
        JsonValue::Array(
            self.entries(key)
                .into_iter()
                .filter_map(|entry| {
                    entry
                        .get("alias")
                        .and_then(Value::as_str)
                        .map(|alias| JsonValue::String(alias.to_owned()))
                })
                .collect(),
        )
    }

    fn active_audio_entry(&self, key: &str, active: &str) -> Option<Table> {
        let entries = self.entries(key);
        let alias = self.effective.get(active).and_then(Value::as_str);
        entries
            .iter()
            .find(|entry| entry.get("alias").and_then(Value::as_str) == alias)
            .or_else(|| entries.first())
            .cloned()
    }

    fn transcribe_model_view(&self) -> JsonValue {
        let entry = self.active_audio_entry("transcribe_models", "active_transcribe_model");
        let entry = entry.unwrap_or_default();
        json!({
            "name": table_str(&entry, "name", ""),
            "sampleRate": table_int(&entry, "sample_rate", TRANSCRIBE_SAMPLE_RATE),
            "encoding": table_str(&entry, "encoding", TRANSCRIBE_ENCODING),
            "language": table_str(&entry, "language", TRANSCRIBE_LANGUAGE),
            "targetStreamingDelayMs": table_int(
                &entry,
                "target_streaming_delay_ms",
                TRANSCRIBE_STREAMING_DELAY_MS,
            ),
        })
    }

    fn tts_model_view(&self) -> JsonValue {
        let entry = self.active_audio_entry("tts_models", "active_tts_model");
        let entry = entry.unwrap_or_default();
        json!({
            "name": table_str(&entry, "name", ""),
            "voice": table_str(&entry, "voice", SPEECH_VOICE),
            "responseFormat": table_str(&entry, "response_format", SPEECH_RESPONSE_FORMAT),
        })
    }

    fn audio_provider_view(&self, key: &str, model: Option<Table>) -> JsonValue {
        let api_base = if key == "tts_providers" {
            SPEECH_API_BASE
        } else {
            TRANSCRIBE_API_BASE
        };
        let wanted = model
            .as_ref()
            .and_then(|entry| entry.get("provider"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let entries = self.entries(key);
        let provider = entries
            .iter()
            .find(|entry| entry.get("name").and_then(Value::as_str) == wanted.as_deref())
            .or_else(|| entries.first())
            .cloned()
            .unwrap_or_default();
        json!({
            "apiBase": table_str(&provider, "api_base", api_base),
            "apiKeyEnvVar": table_str(&provider, "api_key_env_var", ""),
            "client": AUDIO_CLIENT,
        })
    }

    pub fn entries(&self, key: &str) -> Vec<Table> {
        self.effective
            .get(key)
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(Value::as_table)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn bool_field(&self, key: &str, fallback: bool) -> bool {
        self.effective
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(fallback)
    }

    fn string_field(&self, key: &str, fallback: &str) -> String {
        self.effective
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or(fallback)
            .to_owned()
    }
}

fn supports_images(entry: &Table) -> bool {
    entry
        .get("supports_images")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn model_view(entry: &Table, alias: &str) -> JsonValue {
    let declared = table_str(entry, "alias", alias);
    let thinking = table_str(entry, "thinking", "off");
    let supports_images = supports_images(entry);
    let display_name = entry
        .get("display_name")
        .and_then(Value::as_str)
        .map_or_else(|| declared.clone(), ToOwned::to_owned);
    json!({
        "name": table_str(entry, "name", ""),
        "alias": declared,
        "thinking": if ThinkingLevel::parse(&thinking).is_some() {
            thinking
        } else {
            "off".to_owned()
        },
        "supportsImages": supports_images,
        "displayName": display_name,
        "maxContextLength": entry.get("max_context_length").and_then(Value::as_integer),
        "thinkingLevels": thinking_levels(entry),
        "imageDelivery": supports_images.then_some("native"),
    })
}

fn thinking_levels(entry: &Table) -> Vec<String> {
    entry
        .get("thinking_levels")
        .and_then(Value::as_array)
        .map(|levels| {
            levels
                .iter()
                .filter_map(Value::as_str)
                .filter(|level| ThinkingLevel::parse(level).is_some())
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|levels| !levels.is_empty())
        .unwrap_or_else(|| ThinkingLevel::NAMES.map(ToOwned::to_owned).to_vec())
}

fn empty_model_view() -> JsonValue {
    json!({
        "name": "",
        "alias": "",
        "thinking": "off",
        "supportsImages": false,
        "displayName": "",
        "maxContextLength": null,
        "thinkingLevels": ThinkingLevel::NAMES,
        "imageDelivery": null,
    })
}

fn table_str(entry: &Table, key: &str, fallback: &str) -> String {
    entry
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or(fallback)
        .to_owned()
}

fn table_int(entry: &Table, key: &str, fallback: i64) -> i64 {
    entry
        .get(key)
        .and_then(Value::as_integer)
        .unwrap_or(fallback)
}
