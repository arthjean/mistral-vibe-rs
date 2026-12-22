use toml::{Table, Value};

use super::{ConfigError, ConfigMutation, ConfigPatchOp, ConfigSnapshot, JsonPointer, patch};

impl super::LayeredConfig {
    pub fn persist_provider(
        &self,
        provider: &Table,
        reason: &str,
    ) -> Result<ConfigSnapshot, ConfigError> {
        provider
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                ConfigError::InvalidProvider(
                    "a provider entry requires a non-empty name".to_owned(),
                )
            })?;
        let snapshot = self.load()?;
        let target = snapshot.selected_target;
        let existing = snapshot
            .target_values
            .get(&target)
            .and_then(|values| values.get("providers"));
        let mutation = patch::resolve_upsert(
            existing,
            &JsonPointer::from_segments(["providers"]),
            "name",
            provider_payload(provider),
        );
        self.patch_implicit_target(mutation, reason)
    }

    pub fn persist_field(
        &self,
        key: &str,
        value: Value,
        reason: &str,
    ) -> Result<ConfigSnapshot, ConfigError> {
        self.patch_implicit_target(ConfigMutation::set([key], value), reason)
    }

    fn patch_implicit_target(
        &self,
        mutation: ConfigMutation,
        reason: &str,
    ) -> Result<ConfigSnapshot, ConfigError> {
        let outcome = self.apply_patch(
            &[ConfigPatchOp {
                mutation,
                target: None,
            }],
            reason,
        )?;
        match outcome.failures.first() {
            Some(failure) => Err(ConfigError::WriteFailed(failure.clone())),
            None => Ok(outcome.snapshot),
        }
    }
}

fn provider_payload(provider: &Table) -> Table {
    let mut payload = Table::new();
    for field in MODELED_PROVIDER_FIELDS {
        let value = match *field {
            "browser_auth_base_url" | "browser_auth_api_base_url" => {
                crate::auth::effective_browser_auth_url(provider, field).map(Value::String)
            }
            _ => provider.get(*field).cloned(),
        };
        if let Some(value) = value
            && !is_provider_field_default(field, &value)
        {
            payload.insert((*field).to_owned(), value);
        }
    }
    payload
}

const MODELED_PROVIDER_FIELDS: &[&str] = &[
    "name",
    "api_base",
    "api_key_env_var",
    "browser_auth_base_url",
    "browser_auth_api_base_url",
    "browser_auth_allow_origin_rewrite",
    "api_style",
    "backend",
    "reasoning_field_name",
    "emits_finish_reason",
    "project_id",
    "region",
    "extra_headers",
];

fn is_provider_field_default(key: &str, value: &Value) -> bool {
    match key {
        "api_key_env_var" | "project_id" | "region" => value.as_str() == Some(""),
        "api_style" => value.as_str() == Some("openai"),
        "backend" => value.as_str() == Some("generic"),
        "reasoning_field_name" => value.as_str() == Some("reasoning_content"),
        "emits_finish_reason" => value.as_bool() == Some(true),
        "browser_auth_allow_origin_rewrite" => value.as_bool() == Some(false),
        "extra_headers" => value.as_table().is_some_and(Table::is_empty),
        _ => false,
    }
}
