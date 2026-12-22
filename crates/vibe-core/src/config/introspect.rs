use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value as JsonValue;

use super::merge;
use super::models::model_entry;
use super::patch::JsonPointer;
use super::registry::{self, FieldDefault};
use super::{ConfigError, ConfigLayerKind, ConfigSnapshot, ConfigTarget, LayeredConfig, source_of};
use crate::redaction::{REDACTED, is_sensitive_key, redact_value};

pub const HIDDEN_FIELDS: [&str; 7] = [
    "managed_shell_tools_enabled",
    "routed_default_model",
    "routed_model_config",
    "smart_approve_available",
    "smart_approve_default",
    "routed_extra_models",
    "tools",
];

const AUTO_COMPACT_THRESHOLD: &str = "auto_compact_threshold";
const MAX_CONTEXT_LENGTH: &str = "max_context_length";

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigLayerValue {
    pub layer: &'static str,
    pub value: JsonValue,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFieldView {
    pub name: &'static str,
    pub kind: &'static str,
    pub description: &'static str,
    pub value: JsonValue,
    pub path: String,
    pub popular: bool,
    pub enum_choices: Vec<&'static str>,
    pub value_labels: BTreeMap<String, String>,
    pub layer_values: Vec<ConfigLayerValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFields {
    pub fields: Vec<ConfigFieldView>,
    pub targets: Vec<ConfigTarget>,
}

#[must_use]
pub fn describe_fields(snapshot: &ConfigSnapshot) -> Vec<ConfigFieldView> {
    let active = ActiveModel::of(snapshot);
    let mut fields: Vec<ConfigFieldView> = registry::FIELDS
        .iter()
        .filter(|spec| spec.published && !HIDDEN_FIELDS.contains(&spec.name))
        .map(|spec| {
            let mut field = ConfigFieldView {
                name: spec.name,
                kind: spec.kind.as_str(),
                description: spec.description,
                value: snapshot.public_value(spec.name),
                path: JsonPointer::from_segments([spec.name]).as_str().to_owned(),
                popular: spec.popular,
                enum_choices: spec.choices.to_vec(),
                value_labels: BTreeMap::new(),
                layer_values: layer_values(snapshot, spec.name),
            };
            if spec.name == AUTO_COMPACT_THRESHOLD {
                scope_threshold(active.as_ref(), snapshot, &mut field);
            } else if !field
                .layer_values
                .iter()
                .any(|entry| entry.layer == ConfigLayerKind::Defaults.reference_name())
            {
                field.layer_values.push(ConfigLayerValue {
                    layer: ConfigLayerKind::Defaults.reference_name(),
                    value: default_value(spec.name, spec.default),
                });
            }
            field
        })
        .collect();
    fields.push(window_row(active.as_ref(), snapshot));
    fields
}

impl LayeredConfig {
    pub fn describe_fields(&self) -> Result<ConfigFields, ConfigError> {
        let snapshot = self.load()?;
        let targets = self.writable_targets(&snapshot);
        Ok(ConfigFields {
            fields: describe_fields(&snapshot),
            targets,
        })
    }

    fn writable_targets(&self, snapshot: &ConfigSnapshot) -> Vec<ConfigTarget> {
        let mut targets = vec![snapshot.selected_target];
        for target in [ConfigTarget::User, ConfigTarget::Project] {
            let enabled = source_of(target).is_some_and(|source| self.sources.contains(&source));
            let writable = enabled && (target != ConfigTarget::Project || self.project_writable());
            if writable && !targets.contains(&target) {
                targets.push(target);
            }
        }
        targets
    }
}

struct ActiveModel {
    alias: String,
    entry: toml::Table,
}

impl ActiveModel {
    fn of(snapshot: &ConfigSnapshot) -> Option<Self> {
        Some(Self {
            alias: snapshot.active_model_alias()?.to_owned(),
            entry: snapshot.active_model()?,
        })
    }

    fn value(&self, field: &str) -> JsonValue {
        self.entry.get(field).map_or(JsonValue::Null, redact_value)
    }

    fn path(&self, field: &str) -> String {
        JsonPointer::from_segments([merge::MODELS_FIELD, self.alias.as_str(), field])
            .as_str()
            .to_owned()
    }
}

fn scope_threshold(
    active: Option<&ActiveModel>,
    snapshot: &ConfigSnapshot,
    field: &mut ConfigFieldView,
) {
    let Some(active) = active else {
        return;
    };
    field.value = active.value(AUTO_COMPACT_THRESHOLD);
    let enforced = field
        .layer_values
        .first()
        .filter(|entry| entry.layer == ConfigLayerKind::Admin.reference_name())
        .map(|entry| entry.value.clone());
    if let Some(enforced) = enforced {
        field.value = enforced;
        return;
    }
    let own = model_layer_values(snapshot, &active.alias, AUTO_COMPACT_THRESHOLD);
    if !own.is_empty() {
        field.path = active.path(AUTO_COMPACT_THRESHOLD);
        field.layer_values = own;
    } else if field.layer_values.is_empty() {
        field.layer_values.push(ConfigLayerValue {
            layer: ConfigLayerKind::Defaults.reference_name(),
            value: field.value.clone(),
        });
    }
}

fn window_row(active: Option<&ActiveModel>, snapshot: &ConfigSnapshot) -> ConfigFieldView {
    let (value, path, mut layer_values) = match active {
        Some(active) => (
            active.value(MAX_CONTEXT_LENGTH),
            active.path(MAX_CONTEXT_LENGTH),
            model_layer_values(snapshot, &active.alias, MAX_CONTEXT_LENGTH),
        ),
        None => (JsonValue::Null, String::new(), Vec::new()),
    };
    if layer_values.is_empty() {
        layer_values.push(ConfigLayerValue {
            layer: ConfigLayerKind::Defaults.reference_name(),
            value: value.clone(),
        });
    }
    ConfigFieldView {
        name: MAX_CONTEXT_LENGTH,
        kind: registry::FieldKind::Int.as_str(),
        description: "Context window of the active model, in tokens. A model that sets no \
                          compaction threshold compacts at 80% of it.",
        value,
        path,
        popular: false,
        enum_choices: Vec::new(),
        value_labels: BTreeMap::new(),
        layer_values,
    }
}

fn layer_values(snapshot: &ConfigSnapshot, name: &str) -> Vec<ConfigLayerValue> {
    snapshot
        .layer_values
        .iter()
        .rev()
        .filter_map(|layer| {
            let value = layer.values.get(name)?;
            if name == AUTO_COMPACT_THRESHOLD && is_unset_threshold(value) {
                return None;
            }
            Some(ConfigLayerValue {
                layer: layer.kind.reference_name(),
                value: redacted(name, value),
            })
        })
        .collect()
}

fn model_layer_values(
    snapshot: &ConfigSnapshot,
    alias: &str,
    field: &str,
) -> Vec<ConfigLayerValue> {
    snapshot
        .layer_values
        .iter()
        .rev()
        .filter_map(|layer| {
            let entry = model_entry(layer.values.get(merge::MODELS_FIELD)?, alias)?;
            let value = match entry.get(field) {
                Some(value) if field == AUTO_COMPACT_THRESHOLD && is_unset_threshold(value) => {
                    return None;
                }
                Some(value) => redact_value(value),
                None if layer.kind == ConfigLayerKind::Defaults && field == MAX_CONTEXT_LENGTH => {
                    JsonValue::Null
                }
                None => return None,
            };
            Some(ConfigLayerValue {
                layer: layer.kind.reference_name(),
                value,
            })
        })
        .collect()
}

fn is_unset_threshold(value: &toml::Value) -> bool {
    value.as_integer() == Some(registry::UNSET_AUTO_COMPACT_THRESHOLD)
}

fn default_value(name: &str, default: FieldDefault) -> JsonValue {
    default
        .to_toml()
        .map_or(JsonValue::Null, |value| redacted(name, &value))
}

fn redacted(name: &str, value: &toml::Value) -> JsonValue {
    if is_sensitive_key(name) {
        JsonValue::String(REDACTED.to_owned())
    } else {
        redact_value(value)
    }
}
