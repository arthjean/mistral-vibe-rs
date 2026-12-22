use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::{Map, Value as JsonValue};
use sha2::{Digest, Sha256};
use toml::Value;

use crate::pycompat::pydantic;
use crate::text::hex_encode;

mod fields;

pub use fields::FIELDS;

pub const UNPINNED_ACTIVE_MODEL: &str = "";

pub const DEFAULT_ACTIVE_MODEL_ALIAS: &str = "mistral-medium-3.5";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeStrategy {
    Replace,
    Concat,
    Union,
    Merge,
    DeepMerge,
}

impl MergeStrategy {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Concat => "concat",
            Self::Union => "union",
            Self::Merge => "merge",
            Self::DeepMerge => "deep_merge",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldKind {
    Bool,
    Enum,
    Int,
    Float,
    Str,
    List,
    Complex,
}

impl FieldKind {
    pub const ALL: [Self; 7] = [
        Self::Bool,
        Self::Enum,
        Self::Int,
        Self::Float,
        Self::Str,
        Self::List,
        Self::Complex,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::Enum => "enum",
            Self::Int => "int",
            Self::Float => "float",
            Self::Str => "str",
            Self::List => "list",
            Self::Complex => "complex",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FieldDefault {
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(&'static str),
    Strings(&'static [&'static str]),
    Json(&'static str),
}

impl FieldDefault {
    #[must_use]
    pub fn to_toml(self) -> Option<Value> {
        match self {
            Self::None => None,
            Self::Bool(value) => Some(Value::Boolean(value)),
            Self::Int(value) => Some(Value::Integer(value)),
            Self::Float(value) => Some(Value::Float(value)),
            Self::Str(value) => Some(Value::String(value.to_owned())),
            Self::Strings(values) => Some(Value::Array(
                values
                    .iter()
                    .map(|value| Value::String((*value).to_owned()))
                    .collect(),
            )),
            Self::Json(literal) => self
                .to_json()
                .and_then(|value| Value::try_from(value).ok())
                .or_else(|| {
                    debug_assert!(false, "malformed default literal: {literal}");
                    None
                }),
        }
    }

    pub(super) fn to_json(self) -> Option<JsonValue> {
        match self {
            Self::None => None,
            Self::Bool(value) => Some(JsonValue::from(value)),
            Self::Int(value) => Some(JsonValue::from(value)),
            Self::Float(value) => Some(JsonValue::from(value)),
            Self::Str(value) => Some(JsonValue::from(value)),
            Self::Strings(values) => Some(JsonValue::from(values.to_vec())),
            Self::Json(literal) => serde_json::from_str(literal).ok(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FieldSpec {
    pub name: &'static str,
    pub kind: FieldKind,
    pub choices: &'static [&'static str],
    pub default: FieldDefault,
    pub description: &'static str,
    pub strategy: MergeStrategy,
    pub merge_key: Option<&'static str>,
    pub popular: bool,
    pub published: bool,
    pub local: bool,
    pub schema_extra: &'static str,
    pub advertises_default: bool,
}

impl FieldSpec {
    const fn declared(name: &'static str, kind: FieldKind, strategy: MergeStrategy) -> Self {
        Self {
            name,
            kind,
            choices: &[],
            default: FieldDefault::None,
            description: "",
            strategy,
            merge_key: None,
            popular: false,
            published: false,
            local: false,
            schema_extra: "",
            advertises_default: true,
        }
    }

    const fn union(name: &'static str, kind: FieldKind, merge_key: &'static str) -> Self {
        Self {
            merge_key: Some(merge_key),
            ..Self::declared(name, kind, MergeStrategy::Union)
        }
    }

    const fn popular(self) -> Self {
        Self {
            popular: true,
            ..self
        }
    }

    const fn unadvertised_default(self) -> Self {
        Self {
            advertises_default: false,
            ..self
        }
    }

    const fn local(self) -> Self {
        Self {
            local: true,
            ..self
        }
    }

    const fn published(
        self,
        default: FieldDefault,
        description: &'static str,
        schema_extra: &'static str,
    ) -> Self {
        Self {
            default,
            description,
            schema_extra,
            published: true,
            ..self
        }
    }

    const fn choices(self, choices: &'static [&'static str]) -> Self {
        Self { choices, ..self }
    }
}

#[must_use]
pub fn shipped_providers() -> Vec<toml::Table> {
    serde_json::from_str::<JsonValue>(fields::DEFAULT_PROVIDERS)
        .ok()
        .and_then(|value| toml::Value::try_from(value).ok())
        .and_then(|value| match value {
            toml::Value::Array(entries) => Some(
                entries
                    .into_iter()
                    .filter_map(|entry| match entry {
                        toml::Value::Table(table) => Some(table),
                        _ => None,
                    })
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

pub const DEFAULT_AUTO_COMPACT_THRESHOLD: i64 = 200_000;

pub const UNSET_AUTO_COMPACT_THRESHOLD: i64 = -1;

pub const AUTO_COMPACT_WINDOW_RATIO: f64 = 0.8;

pub const MODEL_DEFAULTS: &str = r#"{
    "temperature": 0.2,
    "input_price": 0.0,
    "output_price": 0.0,
    "thinking": "off",
    "thinking_levels": ["off", "low", "medium", "high", "max"],
    "supports_images": false,
    "auto_compact_threshold": -1
}"#;

pub const ENTRY_MERGED_UNION_FIELDS: [&str; 2] = ["mcp_servers", "connectors"];

fn index() -> &'static BTreeMap<&'static str, &'static FieldSpec> {
    static INDEX: OnceLock<BTreeMap<&'static str, &'static FieldSpec>> = OnceLock::new();
    INDEX.get_or_init(|| FIELDS.iter().map(|spec| (spec.name, spec)).collect())
}

#[must_use]
pub fn field(name: &str) -> Option<&'static FieldSpec> {
    index().get(name).copied()
}

#[must_use]
pub fn strategy(name: &str) -> MergeStrategy {
    field(name).map_or(MergeStrategy::Replace, |spec| spec.strategy)
}

#[must_use]
pub fn default_document() -> toml::Table {
    FIELDS
        .iter()
        .filter(|spec| !spec.local)
        .filter_map(|spec| Some((spec.name.to_owned(), spec.default.to_toml()?)))
        .collect()
}

#[must_use]
pub fn json_schema() -> JsonValue {
    published_schema().0.clone()
}

#[must_use]
pub fn schema_version() -> &'static str {
    &published_schema().1
}

fn published_schema() -> &'static (JsonValue, String) {
    static SCHEMA: OnceLock<(JsonValue, String)> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let mut properties = Map::new();
        for spec in FIELDS.iter().filter(|spec| spec.published) {
            properties.insert(spec.name.to_owned(), property_schema(spec));
        }
        let schema = JsonValue::Object(Map::from_iter([
            ("type".to_owned(), JsonValue::from("object")),
            ("additionalProperties".to_owned(), JsonValue::from(true)),
            ("properties".to_owned(), JsonValue::Object(properties)),
        ]));
        let encoded = schema.to_string();
        let digest = Sha256::digest(encoded.as_bytes());
        let version = format!("sha256:{}", hex_encode(&digest));
        (schema, version)
    })
}

fn property_schema(spec: &FieldSpec) -> JsonValue {
    let mut property = Map::new();
    match spec.kind {
        FieldKind::Bool => {
            property.insert("type".to_owned(), JsonValue::from("boolean"));
        }
        FieldKind::Enum => {
            property.insert("enum".to_owned(), JsonValue::from(spec.choices.to_vec()));
        }
        FieldKind::Int => {
            property.insert("type".to_owned(), JsonValue::from("integer"));
        }
        FieldKind::Float => {
            property.insert("type".to_owned(), JsonValue::from("number"));
        }
        FieldKind::Str => {
            property.insert("type".to_owned(), JsonValue::from("string"));
        }
        FieldKind::List => {
            property.insert("type".to_owned(), JsonValue::from("array"));
            property.insert(
                "items".to_owned(),
                JsonValue::Object(Map::from_iter([(
                    "type".to_owned(),
                    JsonValue::from("string"),
                )])),
            );
        }
        FieldKind::Complex => {}
    }
    if let Some(default) = spec.default.to_json().filter(|_| spec.advertises_default) {
        property.insert("default".to_owned(), default);
    }
    if !spec.description.is_empty() {
        property.insert("description".to_owned(), JsonValue::from(spec.description));
    }
    for (key, value) in parse_schema_extra(spec) {
        property.insert(key, value);
    }
    JsonValue::Object(property)
}

fn parse_schema_extra(spec: &FieldSpec) -> Map<String, JsonValue> {
    if spec.schema_extra.is_empty() {
        return Map::new();
    }
    match serde_json::from_str::<JsonValue>(spec.schema_extra) {
        Ok(JsonValue::Object(extra)) => extra,
        Ok(_) | Err(_) => Map::new(),
    }
}

pub fn validate_field_types(table: &toml::Table) -> Result<(), String> {
    for (name, value) in table {
        let Some(spec) = field(name) else {
            continue;
        };
        let accepted = match spec.kind {
            FieldKind::Str | FieldKind::Enum => value.is_str(),
            FieldKind::Bool => match value {
                toml::Value::Boolean(_) => true,
                toml::Value::Integer(number) => matches!(number, 0 | 1),
                toml::Value::Float(number) => *number == 0.0 || *number == 1.0,
                toml::Value::String(text) => pydantic::lax_bool(text).is_some(),
                _ => false,
            },
            FieldKind::Int => match value {
                toml::Value::Integer(_) | toml::Value::Boolean(_) => true,
                toml::Value::Float(number) => number.fract() == 0.0,
                toml::Value::String(text) => pydantic::lax_int(text).is_some(),
                _ => false,
            },
            FieldKind::Float => match value {
                toml::Value::Integer(_) | toml::Value::Float(_) | toml::Value::Boolean(_) => true,
                toml::Value::String(text) => pydantic::lax_float(text).is_some(),
                _ => false,
            },
            FieldKind::List => value.is_array(),
            FieldKind::Complex => true,
        };
        if !accepted {
            return Err(format!("`{name}` cannot take the value it was given"));
        }
    }
    Ok(())
}
