use toml::{Table, Value};

use super::{ACTIVE_MODEL_FIELD, ConfigLayer, ROUTED_DEFAULT_MODEL_FIELD, merge, registry};
use crate::matching::NameFilter;

pub(super) const ALLOWED_MODELS_FIELD: &str = "allowed_models";

#[must_use]
pub fn available_model_aliases(effective: &Table) -> Vec<&str> {
    let Some(models) = effective.get(merge::MODELS_FIELD).and_then(Value::as_table) else {
        return Vec::new();
    };
    let every = models.keys().map(String::as_str).collect::<Vec<_>>();
    let patterns = allowed_model_patterns(effective);
    if patterns.is_empty() {
        return every;
    }
    let allowed = allowed_aliases(models, &patterns);
    if allowed.is_empty() { every } else { allowed }
}

pub(super) fn allowed_aliases<'a>(models: &'a Table, patterns: &[String]) -> Vec<&'a str> {
    let filter = NameFilter::new(patterns);
    models
        .iter()
        .filter(|(alias, entry)| filter.matches(model_name(alias, entry)))
        .map(|(alias, _)| alias.as_str())
        .collect()
}

fn model_name<'a>(alias: &'a str, entry: &'a Value) -> &'a str {
    entry.get("name").and_then(Value::as_str).unwrap_or(alias)
}

pub(super) fn allowed_model_patterns(effective: &Table) -> Vec<String> {
    effective
        .get(ALLOWED_MODELS_FIELD)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

#[must_use]
pub fn default_model_alias(effective: &Table) -> Option<&str> {
    let models = effective.get(merge::MODELS_FIELD)?.as_table()?;
    let available = available_model_aliases(effective);
    let routed = effective
        .get(ROUTED_DEFAULT_MODEL_FIELD)
        .and_then(Value::as_str)
        .filter(|alias| !alias.is_empty() && available.contains(alias));
    routed
        .or_else(|| {
            (available.contains(&registry::DEFAULT_ACTIVE_MODEL_ALIAS) || available.is_empty())
                .then_some(registry::DEFAULT_ACTIVE_MODEL_ALIAS)
                .filter(|alias| models.contains_key(*alias))
        })
        .or_else(|| available.first().copied())
}

#[must_use]
pub fn active_model_alias(effective: &Table) -> Option<&str> {
    let pinned = effective
        .get(ACTIVE_MODEL_FIELD)
        .and_then(Value::as_str)
        .filter(|alias| *alias != registry::UNPINNED_ACTIVE_MODEL);
    if let Some(alias) = pinned {
        let configured = effective
            .get(merge::MODELS_FIELD)
            .and_then(Value::as_table)
            .is_some_and(|models| models.contains_key(alias));
        if !configured {
            return None;
        }
        if available_model_aliases(effective).contains(&alias) {
            return Some(alias);
        }
    }
    default_model_alias(effective)
}

pub(super) fn active_model_entry(effective: &Table) -> Option<&Table> {
    model_entry(
        effective.get(merge::MODELS_FIELD)?,
        active_model_alias(effective)?,
    )
}

pub(super) fn model_entry<'a>(models: &'a Value, alias: &str) -> Option<&'a Table> {
    match models {
        Value::Table(models) => models.get(alias)?.as_table(),
        Value::Array(entries) => entries.iter().filter_map(Value::as_table).find(|entry| {
            entry
                .get("alias")
                .or_else(|| entry.get("name"))
                .and_then(Value::as_str)
                == Some(alias)
        }),
        _ => None,
    }
}

pub(super) fn model_order(layers: &[ConfigLayer]) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    for layer in layers {
        let aliases = match layer.values.get("models") {
            Some(Value::Array(entries)) => entries
                .iter()
                .filter_map(|entry| {
                    let table = entry.as_table()?;
                    table
                        .get("alias")
                        .or_else(|| table.get("name"))?
                        .as_str()
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>(),
            Some(Value::Table(entries)) => entries.keys().cloned().collect(),
            _ => Vec::new(),
        };
        for alias in aliases {
            if !order.contains(&alias) {
                order.push(alias);
            }
        }
    }
    order
}
