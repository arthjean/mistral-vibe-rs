use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde_json::Value as JsonValue;
use toml::{Table, Value};

use super::models::{
    ALLOWED_MODELS_FIELD, active_model_alias, active_model_entry, allowed_aliases,
    allowed_model_patterns, available_model_aliases, default_model_alias,
};
use super::{
    ACTIVE_MODEL_FIELD, ConfigError, ROUTED_DEFAULT_MODEL_FIELD, ROUTED_MODEL_CONFIG_FIELD, merge,
    registry,
};
use crate::provider::config::{
    ACTIVE_MODEL_SELECTOR, ThinkingLevel, UtilityFeature, UtilityModels,
};
use crate::pycompat::pydantic;

const ROUTED_EXTRA_MODELS_FIELD: &str = "routed_extra_models";
const VISION_MODEL_FIELD: &str = "vision_model";
const COMPACTION_MODEL_FIELD: &str = "compaction_model";
const UTILITY_MODELS_FIELD: &str = "utility_models";
const AUTO_COMPACT_THRESHOLD_FIELD: &str = "auto_compact_threshold";

pub(super) fn finalize_effective(
    effective: &mut Table,
    vibe_home: &Path,
    admin: &Table,
) -> Result<Vec<String>, ConfigError> {
    resolve_session_log_dir(effective, vibe_home, crate::platform::user_home())?;
    let mut warnings: Vec<String> = coerce_routed_model_config(effective).into_iter().collect();
    let extra_models = coerce_routed_extra_models(effective);
    require_configured_model(effective)?;
    inject_routed_model(effective);
    inject_routed_extra_models(effective, extra_models.as_deref().unwrap_or_default());
    complete_model_entries(effective);
    complete_model_field(effective, COMPACTION_MODEL_FIELD);
    complete_model_field(effective, VISION_MODEL_FIELD);
    apply_auto_compact_threshold(effective);
    publish_routed_extra_models(effective, extra_models);
    warnings.extend(apply_active_model_fallback(effective));
    warnings.extend(unmatched_allowed_models(effective));
    warnings.extend(disallowed_active_model(effective));
    warnings.extend(unknown_utility_models(effective));
    warnings.extend(cross_provider_compaction_model(effective)?);
    check_vision_model(effective)?;
    if admin.contains_key(ALLOWED_MODELS_FIELD) {
        require_admin_allowlist_match(effective)?;
    }
    if admin.contains_key(AUTO_COMPACT_THRESHOLD_FIELD) {
        impose_global_threshold(effective);
    }
    Ok(warnings)
}

fn coerce_routed_extra_models(effective: &mut Table) -> Option<Vec<Table>> {
    let raw = effective.remove(ROUTED_EXTRA_MODELS_FIELD)?;
    let items = match raw {
        Value::String(text) => serde_json::from_str::<JsonValue>(&text)
            .ok()
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default(),
        Value::Array(entries) => entries
            .into_iter()
            .filter_map(|entry| serde_json::to_value(entry).ok())
            .collect(),
        _ => Vec::new(),
    };
    Some(items.iter().filter_map(validate_model_definition).collect())
}

fn publish_routed_extra_models(effective: &mut Table, models: Option<Vec<Table>>) {
    let Some(models) = models else {
        return;
    };
    let published = models
        .into_iter()
        .map(|mut entry| {
            complete_model_definition(&mut entry);
            Value::Table(entry)
        })
        .collect();
    effective.insert(
        ROUTED_EXTRA_MODELS_FIELD.to_owned(),
        Value::Array(published),
    );
}

fn inject_routed_extra_models(effective: &mut Table, extra: &[Table]) {
    let Some(models) = effective
        .get_mut(merge::MODELS_FIELD)
        .and_then(Value::as_table_mut)
    else {
        return;
    };
    for entry in extra {
        let Some(alias) = entry
            .get("alias")
            .and_then(Value::as_str)
            .filter(|alias| !alias.is_empty())
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        let injected = overridden_by(entry, models.get(&alias).and_then(Value::as_table));
        models.insert(alias, Value::Table(injected));
    }
}

fn overridden_by(routed: &Table, existing: Option<&Table>) -> Table {
    let mut injected = routed.clone();
    if let Some(existing) = existing {
        for (key, value) in existing {
            injected.insert(key.clone(), value.clone());
        }
    }
    injected
}

fn coerce_routed_model_config(effective: &mut Table) -> Option<String> {
    let raw = effective
        .get(ROUTED_MODEL_CONFIG_FIELD)?
        .as_str()?
        .to_owned();
    let coerced = serde_json::from_str::<JsonValue>(&raw)
        .ok()
        .and_then(|value| validate_model_definition(&value))
        .map(|mut entry| {
            complete_model_definition(&mut entry);
            entry
        });
    match coerced {
        Some(entry) => {
            effective.insert(ROUTED_MODEL_CONFIG_FIELD.to_owned(), Value::Table(entry));
            None
        }
        None => {
            effective.remove(ROUTED_MODEL_CONFIG_FIELD);
            Some("Routed model definition is not a model configuration; ignoring it.".to_owned())
        }
    }
}

fn complete_model_definition(entry: &mut Table) {
    for (key, value) in model_defaults() {
        entry.entry(key.clone()).or_insert_with(|| value.clone());
    }
    settle_thinking(entry);
}

fn model_defaults() -> &'static Table {
    static DEFAULTS: LazyLock<Table> = LazyLock::new(|| {
        serde_json::from_str::<JsonValue>(registry::MODEL_DEFAULTS)
            .ok()
            .and_then(|value| Value::try_from(value).ok())
            .and_then(|value| match value {
                Value::Table(table) => Some(table),
                _ => None,
            })
            .unwrap_or_default()
    });
    &DEFAULTS
}

pub(super) fn validate_model_definition(value: &JsonValue) -> Option<Table> {
    let object = value.as_object()?;
    let mut entry = Table::new();
    for (key, value) in object {
        if key == "alias" && value.is_null() {
            continue;
        }
        if let Some(value) = coerce_model_field(key, value)? {
            entry.insert(key.clone(), value);
        }
    }
    if !entry.contains_key("name") || !entry.contains_key("provider") {
        return None;
    }
    if let Some(name) = entry.get("name").cloned()
        && !entry.contains_key("alias")
    {
        entry.insert("alias".to_owned(), name);
    }
    Some(entry)
}

fn coerce_model_field(key: &str, value: &JsonValue) -> Option<Option<Value>> {
    let coerced = match key {
        "name" | "provider" | "alias" => value.as_str().map(|text| Value::String(text.to_owned())),
        "temperature" | "input_price" | "output_price" => as_number(value).map(Value::Float),
        "cached_input_price" => {
            if value.is_null() {
                return Some(None);
            }
            as_number(value).map(Value::Float)
        }
        "auto_compact_threshold" => as_integer(value).map(Value::Integer),
        "max_context_length" => {
            if value.is_null() {
                return Some(None);
            }
            as_integer(value)
                .filter(|window| *window >= 1)
                .map(Value::Integer)
        }
        "thinking_levels" => value
            .as_array()?
            .iter()
            .map(|level| {
                level
                    .as_str()
                    .filter(|level| ThinkingLevel::parse(level).is_some())
                    .map(|level| Value::String(level.to_owned()))
            })
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        "supports_images" => pydantic::lax_bool_value(value).map(Value::Boolean),
        "thinking" => value
            .as_str()
            .filter(|level| ThinkingLevel::parse(level).is_some())
            .map(|level| Value::String(level.to_owned())),
        _ => return Some(None),
    };
    coerced.map(Some)
}

fn as_number(value: &JsonValue) -> Option<f64> {
    match value {
        JsonValue::Number(number) => number.as_f64(),
        JsonValue::Bool(flag) => Some(f64::from(u8::from(*flag))),
        JsonValue::String(text) => pydantic::lax_float(text),
        _ => None,
    }
}

fn as_integer(value: &JsonValue) -> Option<i64> {
    match value {
        JsonValue::Number(number) if number.is_i64() => number.as_i64(),
        JsonValue::String(text) => {
            pydantic::lax_int(text).and_then(|number| i64::try_from(number).ok())
        }
        _ => as_number(value)
            .filter(|number| {
                number.is_finite()
                    && number.fract() == 0.0
                    && *number >= i64::MIN as f64
                    && *number <= i64::MAX as f64
            })
            .map(|number| number as i64),
    }
}

fn inject_routed_model(effective: &mut Table) {
    let Some(alias) = effective
        .get(ROUTED_DEFAULT_MODEL_FIELD)
        .and_then(Value::as_str)
        .filter(|alias| !alias.is_empty())
        .map(ToOwned::to_owned)
    else {
        return;
    };
    let Some(entry) = effective
        .get(ROUTED_MODEL_CONFIG_FIELD)
        .and_then(Value::as_table)
        .filter(|entry| entry.get("alias").and_then(Value::as_str) == Some(alias.as_str()))
        .cloned()
    else {
        return;
    };
    let Some(models) = effective
        .get_mut(merge::MODELS_FIELD)
        .and_then(Value::as_table_mut)
    else {
        return;
    };
    let injected = overridden_by(&entry, models.get(&alias).and_then(Value::as_table));
    models.insert(alias, Value::Table(injected));
}

fn cross_provider_compaction_model(effective: &Table) -> Result<Option<String>, ConfigError> {
    let Some(compaction) = effective
        .get(COMPACTION_MODEL_FIELD)
        .and_then(Value::as_table)
    else {
        return Ok(None);
    };
    let alias = compaction
        .get("alias")
        .or_else(|| compaction.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let provider = compaction
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !declares_provider(effective, &provider) {
        return Err(ConfigError::CompactionModelProviderMissing { alias, provider });
    }
    if shares_active_provider(effective, &provider) {
        return Ok(None);
    }
    let active = active_model_entry(effective);
    let field = |key: &str| {
        active
            .and_then(|entry| entry.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    let (active_alias, active_provider) = (
        active_model_alias(effective).unwrap_or_default().to_owned(),
        field("provider"),
    );
    Ok(Some(format!(
        "Compaction model `{alias}` is served by provider `{provider}`, not by \
         `{active_provider}` like the active model; compacting with `{active_alias}` instead."
    )))
}

fn shares_active_provider(effective: &Table, provider: &str) -> bool {
    active_model_entry(effective)
        .and_then(|entry| entry.get("provider"))
        .and_then(Value::as_str)
        .filter(|name| declares_provider(effective, name))
        .is_none_or(|active| active == provider)
}

pub(super) fn usable_compaction_model(effective: &Table) -> Option<&Table> {
    effective
        .get(COMPACTION_MODEL_FIELD)
        .and_then(Value::as_table)
        .filter(|entry| {
            let provider = entry
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or_default();
            shares_active_provider(effective, provider)
        })
}

fn declares_provider(effective: &Table, name: &str) -> bool {
    effective
        .get("providers")
        .and_then(Value::as_array)
        .is_some_and(|entries| {
            entries
                .iter()
                .filter_map(Value::as_table)
                .any(|entry| entry.get("name").and_then(Value::as_str) == Some(name))
        })
}

fn complete_model_entries(effective: &mut Table) {
    let Some(models) = effective.get_mut("models").and_then(Value::as_table_mut) else {
        return;
    };
    for (_, entry) in models.iter_mut() {
        if let Some(model) = entry.as_table_mut() {
            complete_model_definition(model);
        }
    }
}

fn settle_thinking(model: &mut Table) {
    let Some(Value::Array(levels)) = model.get_mut("thinking_levels") else {
        return;
    };
    let mut offered: Vec<Value> = Vec::new();
    for level in levels.drain(..) {
        if !offered.contains(&level) {
            offered.push(level);
        }
    }
    if offered.is_empty() {
        offered.push(Value::String("off".to_owned()));
    }
    let high = Value::String("high".to_owned());
    let fallback = if offered.contains(&high) {
        Some(high)
    } else {
        offered.last().cloned()
    };
    *levels = offered;
    let stored = model.get("thinking").cloned();
    let offered_now = model
        .get("thinking_levels")
        .and_then(Value::as_array)
        .is_some_and(|levels| stored.as_ref().is_some_and(|level| levels.contains(level)));
    if !offered_now && let Some(fallback) = fallback {
        model.insert("thinking".to_owned(), fallback);
    }
}

fn complete_model_field(effective: &mut Table, field: &str) {
    let Some(compaction) = effective.get_mut(field).and_then(Value::as_table_mut) else {
        return;
    };
    if !compaction.contains_key("alias")
        && let Some(name) = compaction.get("name").and_then(Value::as_str)
    {
        let name = name.to_owned();
        compaction.insert("alias".to_owned(), Value::String(name));
    }
    complete_model_definition(compaction);
}

pub(super) fn resolve_session_log_dir(
    effective: &mut Table,
    vibe_home: &Path,
    home: Option<PathBuf>,
) -> Result<(), ConfigError> {
    const FIELD: &str = "session_logging.save_dir";
    let Some(logging) = effective
        .get_mut("session_logging")
        .and_then(Value::as_table_mut)
    else {
        return Ok(());
    };
    let configured = logging
        .get("save_dir")
        .and_then(Value::as_str)
        .unwrap_or("");
    let candidate = if configured.is_empty() {
        vibe_home.join("logs").join("session")
    } else {
        crate::platform::expand_home_against(Path::new(configured), home.as_deref())
            .ok_or(ConfigError::UnresolvablePath { field: FIELD })?
    };
    let resolved = absolutize(candidate).ok_or(ConfigError::UnresolvablePath { field: FIELD })?;
    let Some(rendered) = resolved.to_str() else {
        return Err(ConfigError::UnresolvablePath { field: FIELD });
    };
    logging.insert("save_dir".to_owned(), Value::String(rendered.to_owned()));
    Ok(())
}

fn absolutize(path: PathBuf) -> Option<PathBuf> {
    if path.is_absolute() {
        return Some(path);
    }
    Some(std::env::current_dir().ok()?.join(path))
}

pub(super) fn require_configured_model(effective: &Table) -> Result<(), ConfigError> {
    match effective.get("models") {
        Some(Value::Table(models)) if models.is_empty() => Err(ConfigError::NoConfiguredModel),
        Some(Value::Array(models)) if models.is_empty() => Err(ConfigError::NoConfiguredModel),
        _ => Ok(()),
    }
}

fn apply_auto_compact_threshold(effective: &mut Table) {
    let global_cap = effective
        .get(AUTO_COMPACT_THRESHOLD_FIELD)
        .and_then(Value::as_integer)
        .unwrap_or(registry::UNSET_AUTO_COMPACT_THRESHOLD);
    let global_set = global_cap != registry::UNSET_AUTO_COMPACT_THRESHOLD;
    let global_value = if global_set {
        global_cap
    } else {
        registry::DEFAULT_AUTO_COMPACT_THRESHOLD
    };
    let Some(models) = effective
        .get_mut(merge::MODELS_FIELD)
        .and_then(Value::as_table_mut)
    else {
        return;
    };
    for (_, entry) in models.iter_mut() {
        let Some(model) = entry.as_table_mut() else {
            continue;
        };
        let window = model.get("max_context_length").and_then(Value::as_integer);
        let below_window = |cap: i64| window.is_none_or(|window| cap < window);
        let cap = model
            .get(AUTO_COMPACT_THRESHOLD_FIELD)
            .and_then(Value::as_integer)
            .unwrap_or(registry::UNSET_AUTO_COMPACT_THRESHOLD);
        if cap != registry::UNSET_AUTO_COMPACT_THRESHOLD && below_window(cap) {
            continue;
        }
        let threshold = match window {
            _ if global_set && below_window(global_value) => global_value,
            Some(window) if window != 0 => window_threshold(window),
            _ => global_value,
        };
        model.insert(
            AUTO_COMPACT_THRESHOLD_FIELD.to_owned(),
            Value::Integer(threshold),
        );
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "the reference computes in binary floating point and truncates toward zero; \
              a window is a token count far inside the exactly representable range"
)]
fn window_threshold(window: i64) -> i64 {
    (window as f64 * registry::AUTO_COMPACT_WINDOW_RATIO) as i64
}

fn apply_active_model_fallback(effective: &mut Table) -> Option<String> {
    let models = effective
        .get(merge::MODELS_FIELD)
        .and_then(Value::as_table)?;
    let active = effective
        .get(ACTIVE_MODEL_FIELD)
        .and_then(Value::as_str)
        .filter(|alias| !alias.is_empty())?;
    if models.contains_key(active) {
        return None;
    }
    let unknown = active.to_owned();
    let fallback = default_model_alias(effective)
        .unwrap_or(registry::DEFAULT_ACTIVE_MODEL_ALIAS)
        .to_owned();
    effective.insert(
        ACTIVE_MODEL_FIELD.to_owned(),
        Value::String(registry::UNPINNED_ACTIVE_MODEL.to_owned()),
    );
    Some(format!(
        "Active model `{unknown}` is not configured; using the default model `{fallback}`."
    ))
}

fn unmatched_allowed_models(effective: &Table) -> Vec<String> {
    let Some(models) = effective.get(merge::MODELS_FIELD).and_then(Value::as_table) else {
        return Vec::new();
    };
    allowed_model_patterns(effective)
        .into_iter()
        .filter(|pattern| !pattern.trim().is_empty())
        .filter(|pattern| allowed_aliases(models, std::slice::from_ref(pattern)).is_empty())
        .map(|pattern| format!("Allowed model `{pattern}` matches no configured model."))
        .collect()
}

fn disallowed_active_model(effective: &Table) -> Option<String> {
    effective
        .get(merge::MODELS_FIELD)
        .and_then(Value::as_table)?;
    let pinned = effective
        .get(ACTIVE_MODEL_FIELD)
        .and_then(Value::as_str)
        .filter(|alias| !alias.is_empty())?;
    if available_model_aliases(effective).contains(&pinned) {
        return None;
    }
    let fallback = default_model_alias(effective).unwrap_or(registry::DEFAULT_ACTIVE_MODEL_ALIAS);
    Some(format!(
        "Active model `{pinned}` is excluded by `allowed_models`; using the default model \
         `{fallback}`."
    ))
}

fn unknown_utility_models(effective: &Table) -> Vec<String> {
    let utility = UtilityModels::from_table(
        effective
            .get(UTILITY_MODELS_FIELD)
            .and_then(Value::as_table),
    );
    let configured = effective.get(merge::MODELS_FIELD).and_then(Value::as_table);
    let available = available_model_aliases(effective);
    UtilityFeature::ALL
        .into_iter()
        .filter_map(|feature| {
            let alias = utility.alias_for(feature);
            let declared = configured.is_some_and(|models| models.contains_key(alias));
            if alias.is_empty()
                || available.contains(&alias)
                || (alias == ACTIVE_MODEL_SELECTOR && !declared)
            {
                return None;
            }
            let reason = if declared {
                "is excluded by `allowed_models`"
            } else {
                "names no configured model"
            };
            Some(format!(
                "Utility model `{alias}` for `{}` {reason}; that feature selects its model \
                 automatically.",
                feature.key()
            ))
        })
        .collect()
}

fn require_admin_allowlist_match(effective: &Table) -> Result<(), ConfigError> {
    let patterns = allowed_model_patterns(effective);
    let Some(models) = effective.get(merge::MODELS_FIELD).and_then(Value::as_table) else {
        return Ok(());
    };
    if patterns.is_empty() || !allowed_aliases(models, &patterns).is_empty() {
        return Ok(());
    }
    Err(ConfigError::AdminAllowlistMatchesNothing)
}

fn check_vision_model(effective: &Table) -> Result<(), ConfigError> {
    let Some(vision) = effective.get(VISION_MODEL_FIELD).and_then(Value::as_table) else {
        return Ok(());
    };
    let alias = vision
        .get("alias")
        .or_else(|| vision.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if vision.get("supports_images").and_then(Value::as_bool) != Some(true) {
        return Err(ConfigError::VisionModelCannotSee { alias });
    }
    let provider = vision
        .get("provider")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !declares_provider(effective, &provider) {
        return Err(ConfigError::VisionModelProviderMissing { alias, provider });
    }
    Ok(())
}

fn impose_global_threshold(effective: &mut Table) {
    let Some(global) = effective
        .get("auto_compact_threshold")
        .and_then(Value::as_integer)
    else {
        return;
    };
    let Some(models) = effective
        .get_mut(merge::MODELS_FIELD)
        .and_then(Value::as_table_mut)
    else {
        return;
    };
    for (_, entry) in models.iter_mut() {
        if let Some(model) = entry.as_table_mut() {
            model.insert("auto_compact_threshold".to_owned(), Value::Integer(global));
        }
    }
}
