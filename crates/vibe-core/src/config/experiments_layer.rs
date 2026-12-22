use serde_json::{Map, Value as JsonValue};
use sha2::{Digest, Sha256};
use toml::{Table, Value};

use crate::experiments::ExperimentName;
use crate::pycompat::{Dumps, dumps};
use crate::text::hex_encode;

use super::effective::validate_model_definition;

pub const EXPERIMENTS_LAYER_NAME: &str = "growthbook";

pub const MAPPED_EXPERIMENTS: [ExperimentName; 7] = [
    ExperimentName::SystemPrompt,
    ExperimentName::CliModelRouting,
    ExperimentName::CliExtraModels,
    ExperimentName::ManagedShellTools,
    ExperimentName::SmartApprove,
    ExperimentName::SmartApproveDefault,
    ExperimentName::RegistrySkills,
];

#[must_use]
pub const fn configured_fields(name: ExperimentName) -> &'static [&'static str] {
    match name {
        ExperimentName::SystemPrompt => &["system_prompt_id"],
        ExperimentName::ManagedShellTools => &["managed_shell_tools_enabled"],
        ExperimentName::CliModelRouting => &["routed_default_model", "routed_model_config"],
        ExperimentName::CliExtraModels => &["routed_extra_models"],
        ExperimentName::SmartApprove => &["smart_approve_available"],
        ExperimentName::SmartApproveDefault => &["smart_approve_default"],
        ExperimentName::RegistrySkills => &["experimental_enable_registry_skills"],
        ExperimentName::UnifiedHarnessRollout | ExperimentName::RustTuiRollout => &[],
    }
}

pub type PromptResolves<'a> = &'a dyn Fn(&str) -> bool;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ExperimentsLayer {
    values: Table,
    fingerprint: Option<String>,
}

impl ExperimentsLayer {
    #[must_use]
    pub fn from_variants(
        variants: &Map<String, JsonValue>,
        prompt_resolves: PromptResolves,
    ) -> Self {
        let mut data: Map<String, JsonValue> = Map::new();
        for name in MAPPED_EXPERIMENTS {
            let Some(variant) = variants
                .get(name.key())
                .filter(|variant| !variant.is_null())
            else {
                continue;
            };
            for field in configured_fields(name) {
                if let Some(value) = mapped_field(field, variant, prompt_resolves) {
                    data.insert((*field).to_owned(), value);
                }
            }
        }
        let models = routed_models(&data);
        if !models.is_empty() {
            data.insert("models".to_owned(), JsonValue::Object(models));
        }
        let fingerprint = (!data.is_empty()).then(|| fingerprint(&data));
        let values = data
            .iter()
            .filter_map(|(key, value)| Some((key.to_owned(), toml_value(value)?)))
            .collect();
        Self {
            values,
            fingerprint,
        }
    }

    #[must_use]
    pub const fn values(&self) -> &Table {
        &self.values
    }

    #[must_use]
    pub fn into_values(self) -> Table {
        self.values
    }

    #[must_use]
    pub fn fingerprint(&self) -> Option<&str> {
        self.fingerprint.as_deref()
    }
}

fn mapped_field(
    field: &str,
    variant: &JsonValue,
    prompt_resolves: PromptResolves,
) -> Option<JsonValue> {
    match field {
        "system_prompt_id" => {
            let prompt = variant.as_str()?;
            prompt_resolves(prompt).then(|| variant.clone())
        }
        "routed_default_model" => as_json_value(variant)
            .as_object()?
            .get("active_model")?
            .as_str()
            .filter(|alias| !alias.is_empty())
            .map(|alias| JsonValue::String(alias.to_owned())),
        "routed_model_config" => {
            let payload = as_json_value(variant);
            let definition = payload.as_object()?.get("model_config")?;
            definition
                .as_object()
                .map(|_| JsonValue::String(dumps(definition, Dumps::DEFAULT)))
        }
        "routed_extra_models" => {
            let payload = as_json_value(variant);
            let listed = match &payload {
                JsonValue::Object(entries) => entries.get("models")?,
                other => other,
            };
            let models = listed
                .as_array()?
                .iter()
                .filter(|model| model.as_object().is_some())
                .cloned()
                .collect::<Vec<_>>();
            (!models.is_empty())
                .then(|| JsonValue::String(dumps(&JsonValue::Array(models), Dumps::DEFAULT)))
        }
        "managed_shell_tools_enabled" => {
            switched_on(variant, &["managed", "true"]).then_some(JsonValue::Bool(true))
        }
        "smart_approve_available"
        | "smart_approve_default"
        | "experimental_enable_registry_skills" => {
            switched_on(variant, &["on", "true"]).then_some(JsonValue::Bool(true))
        }
        _ => None,
    }
}

fn switched_on(variant: &JsonValue, words: &[&str]) -> bool {
    match variant {
        JsonValue::Bool(flag) => *flag,
        JsonValue::String(text) => {
            words.contains(&crate::pycompat::strip(text).to_lowercase().as_str())
        }
        _ => false,
    }
}

fn as_json_value(variant: &JsonValue) -> JsonValue {
    match variant {
        JsonValue::String(text) => serde_json::from_str(text).unwrap_or_else(|_| variant.clone()),
        other => other.clone(),
    }
}

fn routed_models(data: &Map<String, JsonValue>) -> Map<String, JsonValue> {
    let mut models = Map::new();
    for field in ["routed_model_config", "routed_extra_models"] {
        let Some(text) = data.get(field).and_then(JsonValue::as_str) else {
            continue;
        };
        let Ok(decoded) = serde_json::from_str::<JsonValue>(text) else {
            continue;
        };
        let entries = match decoded {
            JsonValue::Array(entries) => entries,
            other => vec![other],
        };
        for entry in entries {
            let JsonValue::Object(mut entry) = entry else {
                continue;
            };
            if entry.get("alias").is_none_or(JsonValue::is_null) {
                let name = entry.get("name").cloned().unwrap_or_default();
                entry.insert("alias".to_owned(), name);
            }
            let Some(validated) = validate_model_definition(&JsonValue::Object(entry.clone()))
            else {
                continue;
            };
            let Some(alias) = validated
                .get("alias")
                .and_then(Value::as_str)
                .filter(|alias| !alias.is_empty())
            else {
                continue;
            };
            models.insert(alias.to_owned(), JsonValue::Object(entry));
        }
    }
    models
}

fn toml_value(value: &JsonValue) -> Option<Value> {
    Some(match value {
        JsonValue::Null => return None,
        JsonValue::Bool(flag) => Value::Boolean(*flag),
        JsonValue::Number(number) => number
            .as_i64()
            .map(Value::Integer)
            .or_else(|| number.as_f64().map(Value::Float))?,
        JsonValue::String(text) => Value::String(text.clone()),
        JsonValue::Array(items) => Value::Array(items.iter().filter_map(toml_value).collect()),
        JsonValue::Object(entries) => Value::Table(
            entries
                .iter()
                .filter_map(|(key, value)| Some((key.to_owned(), toml_value(value)?)))
                .collect(),
        ),
    })
}

fn fingerprint(data: &Map<String, JsonValue>) -> String {
    let text = serde_json::to_string(data).unwrap_or_default();
    hex_encode(&Sha256::digest(text.as_bytes()))
}
