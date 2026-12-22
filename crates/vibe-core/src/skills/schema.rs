use std::collections::BTreeMap;

use serde_json::{Map, Value};
use thiserror::Error;

use crate::pycompat::pydantic::lax_bool_value;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct SkillValidationError(String);

impl SkillValidationError {
    fn new(field: &str, reason: &str) -> Self {
        Self(format!("`{field}` {reason}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillMetadata {
    pub name: String,
    pub description: String,
    pub license: Option<String>,
    pub compatibility: Option<String>,
    pub metadata: BTreeMap<String, String>,
    pub allowed_tools: Vec<String>,
    pub user_invocable: bool,
    pub disable_model_invocation: bool,
}

impl SkillMetadata {
    pub fn validate(frontmatter: &Map<String, Value>) -> Result<Self, SkillValidationError> {
        let name = required_text(frontmatter, "name", 64)?;
        if !valid_skill_name(&name) {
            return Err(SkillValidationError::new(
                "name",
                "must be lowercase words of letters and digits joined by single hyphens",
            ));
        }
        let description = required_text(frontmatter, "description", 1024)?;
        let license = optional_text(frontmatter, "license", usize::MAX)?;
        let compatibility = optional_text(frontmatter, "compatibility", 500)?;
        let metadata = normalized_metadata(frontmatter.get("metadata"))?;
        let allowed_tools =
            parsed_allowed_tools(aliased(frontmatter, "allowed-tools", "allowed_tools"))?;
        let user_invocable = match aliased(frontmatter, "user-invocable", "user_invocable") {
            None => true,
            Some(value) => lax_bool_value(value)
                .ok_or_else(|| SkillValidationError::new("user-invocable", "must be a boolean"))?,
        };
        let disable_model_invocation = match aliased(
            frontmatter,
            "disable-model-invocation",
            "disable_model_invocation",
        ) {
            None => false,
            Some(value) => lax_bool_value(value).ok_or_else(|| {
                SkillValidationError::new("disable-model-invocation", "must be a boolean")
            })?,
        };
        Ok(Self {
            name,
            description,
            license,
            compatibility,
            metadata,
            allowed_tools,
            user_invocable,
            disable_model_invocation,
        })
    }
}

fn aliased<'a>(frontmatter: &'a Map<String, Value>, alias: &str, name: &str) -> Option<&'a Value> {
    frontmatter.get(alias).or_else(|| frontmatter.get(name))
}

fn required_text(
    frontmatter: &Map<String, Value>,
    field: &str,
    maximum: usize,
) -> Result<String, SkillValidationError> {
    let Some(value) = frontmatter.get(field) else {
        return Err(SkillValidationError::new(field, "is required"));
    };
    let Value::String(text) = value else {
        return Err(SkillValidationError::new(field, "must be a string"));
    };
    let length = text.chars().count();
    if length == 0 || length > maximum {
        return Err(SkillValidationError::new(field, "has an invalid length"));
    }
    Ok(text.clone())
}

fn optional_text(
    frontmatter: &Map<String, Value>,
    field: &str,
    maximum: usize,
) -> Result<Option<String>, SkillValidationError> {
    match frontmatter.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => {
            if text.chars().count() > maximum {
                return Err(SkillValidationError::new(field, "is too long"));
            }
            Ok(Some(text.clone()))
        }
        Some(_) => Err(SkillValidationError::new(field, "must be a string")),
    }
}

fn valid_skill_name(name: &str) -> bool {
    name.split('-').all(|part| {
        !part.is_empty()
            && part
                .chars()
                .all(|character| character.is_ascii_lowercase() || character.is_ascii_digit())
    })
}

fn normalized_metadata(
    value: Option<&Value>,
) -> Result<BTreeMap<String, String>, SkillValidationError> {
    match value {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(entries)) => Ok(entries
            .iter()
            .map(|(key, value)| (key.clone(), crate::pycompat::str_json(value)))
            .collect()),
        Some(_) => Err(SkillValidationError::new("metadata", "must be a mapping")),
    }
}

fn parsed_allowed_tools(value: Option<&Value>) -> Result<Vec<String>, SkillValidationError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(text)) => Ok(text.split_whitespace().map(ToOwned::to_owned).collect()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item {
                Value::String(text) => Ok(text.clone()),
                _ => Err(SkillValidationError::new(
                    "allowed-tools",
                    "must hold strings",
                )),
            })
            .collect(),
        Some(_) => Err(SkillValidationError::new(
            "allowed-tools",
            "must be a string, a list of strings, or null",
        )),
    }
}
