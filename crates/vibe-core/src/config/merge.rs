use std::borrow::Cow;
use std::collections::BTreeSet;

use toml::{Table, Value};

use super::ConfigError;
use super::registry::{self, ENTRY_MERGED_UNION_FIELDS, MergeStrategy};

pub(super) const MODELS_FIELD: &str = "models";

pub(super) fn merge_layer(target: &mut Table, overlay: &Table) -> Result<(), ConfigError> {
    for (key, raw) in overlay {
        let value = if key == MODELS_FIELD {
            Cow::Owned(normalize_models(raw)?)
        } else {
            Cow::Borrowed(raw)
        };
        let value = value.as_ref();
        match registry::strategy(key) {
            MergeStrategy::Replace => {
                target.insert(key.clone(), value.clone());
            }
            MergeStrategy::Concat => merge_concat(target, key, value)?,
            MergeStrategy::Union => merge_union(target, key, value)?,
            MergeStrategy::Merge => merge_shallow(target, key, value)?,
            MergeStrategy::DeepMerge => merge_deep(target, key, value)?,
        }
    }
    Ok(())
}

pub(super) fn normalize_models(value: &Value) -> Result<Value, ConfigError> {
    let mut normalized = Table::new();
    match value {
        Value::Array(entries) => {
            for entry in entries {
                let alias = model_alias(entry)?;
                normalized.insert(alias.clone(), model_entry_with_alias(&alias, entry)?);
            }
        }
        Value::Table(entries) => {
            for (alias, entry) in entries {
                normalized.insert(alias.clone(), model_entry_with_alias(alias, entry)?);
            }
        }
        other => return Ok(other.clone()),
    }
    Ok(Value::Table(normalized))
}

fn model_alias(entry: &Value) -> Result<String, ConfigError> {
    entry
        .as_table()
        .and_then(|table| table.get("alias").or_else(|| table.get("name")))
        .and_then(Value::as_str)
        .filter(|alias| !alias.is_empty())
        .map(str::to_owned)
        .ok_or(ConfigError::ModelEntryWithoutAlias)
}

fn model_entry_with_alias(alias: &str, entry: &Value) -> Result<Value, ConfigError> {
    if alias.is_empty() {
        return Err(ConfigError::ModelEntryWithoutAlias);
    }
    let Some(table) = entry.as_table() else {
        return Ok(entry.clone());
    };
    match table.get("alias").and_then(Value::as_str) {
        Some(declared) if declared != alias => Err(ConfigError::ModelAliasMismatch {
            key: alias.to_owned(),
            alias: declared.to_owned(),
        }),
        Some(_) => Ok(entry.clone()),
        None => {
            let mut completed = table.clone();
            completed.insert("alias".to_owned(), Value::String(alias.to_owned()));
            Ok(Value::Table(completed))
        }
    }
}

pub(super) fn serialize_models(value: &Value, persisted_order: &[String]) -> Value {
    let Some(entries) = value.as_table() else {
        return value.clone();
    };
    let mut emitted: BTreeSet<&str> = BTreeSet::new();
    let mut ordered: Vec<&String> = Vec::with_capacity(entries.len());
    for alias in persisted_order {
        if entries.contains_key(alias) && emitted.insert(alias.as_str()) {
            ordered.push(alias);
        }
    }
    for alias in entries.keys() {
        if emitted.insert(alias.as_str()) {
            ordered.push(alias);
        }
    }
    Value::Array(
        ordered
            .into_iter()
            .filter_map(|alias| {
                let entry = entries.get(alias)?;
                Some(match entry.as_table() {
                    Some(table) if !table.contains_key("alias") => {
                        let mut completed = table.clone();
                        completed.insert("alias".to_owned(), Value::String(alias.clone()));
                        Value::Table(completed)
                    }
                    _ => entry.clone(),
                })
            })
            .collect(),
    )
}

pub(super) fn persisted_model_order(persisted: &Table) -> Vec<String> {
    match persisted.get(MODELS_FIELD) {
        Some(Value::Array(entries)) => entries
            .iter()
            .filter_map(|entry| model_alias(entry).ok())
            .collect(),
        Some(Value::Table(entries)) => entries.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

pub(super) fn deep_merge_tables(target: &mut Table, overlay: &Table) {
    for (key, value) in overlay {
        match (target.get_mut(key), value) {
            (Some(Value::Table(target_table)), Value::Table(overlay_table)) => {
                deep_merge_tables(target_table, overlay_table);
            }
            _ => {
                target.insert(key.clone(), value.clone());
            }
        }
    }
}

fn absent_if_empty_table(value: &Value) -> Option<&Value> {
    match value {
        Value::Table(table) if table.is_empty() => None,
        value => Some(value),
    }
}

fn entries<'a>(
    field: &str,
    value: &'a Value,
    strategy: MergeStrategy,
) -> Result<&'a Vec<Value>, ConfigError> {
    value.as_array().ok_or_else(|| ConfigError::MergeType {
        field: field.to_owned(),
        strategy: strategy.as_str(),
    })
}

fn merge_concat(target: &mut Table, key: &str, value: &Value) -> Result<(), ConfigError> {
    let Some(overlay) = absent_if_empty_table(value) else {
        return Ok(());
    };
    let Some(existing) = target.get(key).and_then(absent_if_empty_table) else {
        target.insert(key.to_owned(), overlay.clone());
        return Ok(());
    };
    let mut merged = entries(key, existing, MergeStrategy::Concat)?.clone();
    merged.extend(
        entries(key, overlay, MergeStrategy::Concat)?
            .iter()
            .cloned(),
    );
    target.insert(key.to_owned(), Value::Array(merged));
    Ok(())
}

fn merge_union(target: &mut Table, key: &str, value: &Value) -> Result<(), ConfigError> {
    let Some(overlay) = absent_if_empty_table(value) else {
        return Ok(());
    };
    let Some(existing) = target.get(key).and_then(absent_if_empty_table) else {
        target.insert(key.to_owned(), overlay.clone());
        return Ok(());
    };

    let mut merged: Vec<Value> = Vec::new();
    let mut positions: Vec<String> = Vec::new();
    for entry in entries(key, existing, MergeStrategy::Union)?
        .iter()
        .chain(entries(key, overlay, MergeStrategy::Union)?)
    {
        let identity = union_identity(key, entry)?;
        match positions.iter().position(|seen| seen == &identity) {
            Some(index) => merged[index] = combine_union_entry(key, &merged[index], entry),
            None => {
                positions.push(identity);
                merged.push(entry.clone());
            }
        }
    }
    target.insert(key.to_owned(), Value::Array(merged));
    Ok(())
}

fn combine_union_entry(field: &str, existing: &Value, overlay: &Value) -> Value {
    if !ENTRY_MERGED_UNION_FIELDS.contains(&field) {
        return overlay.clone();
    }
    match (existing.as_table(), overlay.as_table()) {
        (Some(existing), Some(overlay)) => {
            let mut merged = existing.clone();
            deep_merge_tables(&mut merged, overlay);
            Value::Table(merged)
        }
        _ => overlay.clone(),
    }
}

fn union_identity(field: &str, entry: &Value) -> Result<String, ConfigError> {
    let merge_key = registry::field(field)
        .and_then(|spec| spec.merge_key)
        .unwrap_or("name");
    entry
        .as_table()
        .and_then(|table| {
            table
                .get(merge_key)
                .or_else(|| (field == "connectors").then(|| table.get("id")).flatten())
        })
        .and_then(Value::as_str)
        .filter(|identity| !identity.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ConfigError::MergeKeyMissing {
            field: field.to_owned(),
            merge_key: merge_key.to_owned(),
        })
}

fn merge_shallow(target: &mut Table, key: &str, value: &Value) -> Result<(), ConfigError> {
    match (target.get_mut(key), value) {
        (Some(Value::Table(existing)), Value::Table(overlay)) => {
            for (name, entry) in overlay {
                existing.insert(name.clone(), entry.clone());
            }
            Ok(())
        }
        (Some(_), _) => Err(ConfigError::MergeType {
            field: key.to_owned(),
            strategy: MergeStrategy::Merge.as_str(),
        }),
        (None, _) => {
            target.insert(key.to_owned(), value.clone());
            Ok(())
        }
    }
}

fn merge_deep(target: &mut Table, key: &str, value: &Value) -> Result<(), ConfigError> {
    match (target.get_mut(key), value) {
        (Some(Value::Table(existing)), Value::Table(overlay)) => {
            deep_merge_tables(existing, overlay);
            Ok(())
        }
        (Some(_), _) => Err(ConfigError::MergeType {
            field: key.to_owned(),
            strategy: MergeStrategy::DeepMerge.as_str(),
        }),
        (None, _) => {
            target.insert(key.to_owned(), value.clone());
            Ok(())
        }
    }
}
