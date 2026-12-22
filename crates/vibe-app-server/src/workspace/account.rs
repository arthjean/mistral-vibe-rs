use std::time::Duration;

use serde_json::{Value, json};
use toml::Value as TomlValue;
use vibe_core::auth::DEFAULT_CONSOLE_BASE_URL;
use vibe_core::config::DotenvValues;
use vibe_core::pycompat::{self, Dumps};
use vibe_core::whoami::{
    HttpWhoAmIGateway, WhoAmIFailure, WhoAmIGateway, WhoAmIResult, reconcile_tenant_domains,
    store_cached_whoami, whoami_cache_path,
};

use super::{WorkspaceService, effective_text};
use crate::vocabulary::{AccountActionKind, AccountPlanKind, AccountStatus};

const PAID_CHAT_PLANS: [&str; 3] = ["INDIVIDUAL", "EDU", "TEAM"];
const WHOAMI_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AccountLookup {
    NoMistralProvider,
    Plan {
        console: String,
        key: String,
        result: WhoAmIResult,
    },
    Unauthorized {
        key: String,
    },
    Nothing,
}

impl WorkspaceService {
    pub async fn read_account(&self) -> Value {
        self.read_account_lookup().await.0
    }

    pub async fn read_account_lookup(&self) -> (Value, AccountLookup) {
        let upgrade = self.account_action(AccountActionKind::UpgradeToPro);
        let unavailable = view(AccountStatus::Unavailable, &upgrade);
        let Ok(snapshot) = self.config.load() else {
            return (unavailable, AccountLookup::Nothing);
        };
        let Some(provider) = vibe_core::telemetry::mistral_provider(&snapshot.effective) else {
            return (unavailable, AccountLookup::NoMistralProvider);
        };
        let variable = provider
            .get("api_key_env_var")
            .and_then(TomlValue::as_str)
            .unwrap_or_default();
        let Some(key) = (!variable.is_empty())
            .then(|| self.resolve_credential(variable))
            .flatten()
        else {
            let status = if vibe_core::telemetry::is_active_model_mistral(&snapshot.effective) {
                AccountStatus::MissingKey
            } else {
                AccountStatus::Unavailable
            };
            return (view(status, &upgrade), AccountLookup::Nothing);
        };
        let console = snapshot
            .effective
            .get("console_base_url")
            .and_then(TomlValue::as_str)
            .unwrap_or(DEFAULT_CONSOLE_BASE_URL)
            .to_owned();
        let Some(gateway) = HttpWhoAmIGateway::production() else {
            return (unavailable, AccountLookup::Nothing);
        };
        let shows_account = vibe_core::telemetry::is_active_model_mistral(&snapshot.effective);
        let provider_name = provider
            .get("name")
            .and_then(TomlValue::as_str)
            .unwrap_or_default()
            .to_owned();
        match gateway.read(&console, &key, Some(WHOAMI_TIMEOUT)).await {
            Err(WhoAmIFailure::Unauthorized) if !shows_account => {
                (unavailable, AccountLookup::Unauthorized { key })
            }
            Err(WhoAmIFailure::Unauthorized) => {
                let mut account = view(AccountStatus::Unauthorized, &upgrade);
                account["planOffer"] = upgrade.clone();
                account["rateLimitAction"] = upgrade;
                (account, AccountLookup::Unauthorized { key })
            }
            Err(WhoAmIFailure::Unavailable) => (unavailable, AccountLookup::Nothing),
            Ok(whoami) => {
                store_cached_whoami(&whoami_cache_path(self.vibe_home()), &key, &whoami);
                let account = if shows_account {
                    self.plan_view(&whoami).unwrap_or(unavailable)
                } else {
                    unavailable
                };
                reconcile_tenant_domains(&self.config, &whoami, &provider_name);
                (
                    account,
                    AccountLookup::Plan {
                        console,
                        key,
                        result: whoami,
                    },
                )
            }
        }
    }

    fn plan_view(&self, whoami: &WhoAmIResult) -> Option<Value> {
        let kind = match whoami.plan_type {
            vibe_core::whoami::AccountPlanKind::Api => AccountPlanKind::Api,
            vibe_core::whoami::AccountPlanKind::Chat => AccountPlanKind::Chat,
            vibe_core::whoami::AccountPlanKind::MistralCode => AccountPlanKind::MistralCode,
        };
        let name = whoami.plan_name.trim();
        let normalized = name.to_uppercase();
        let title = match kind {
            AccountPlanKind::Chat if normalized == "FREE" => Some("Free"),
            AccountPlanKind::Chat => PAID_CHAT_PLANS
                .contains(&normalized.as_str())
                .then_some("[Subscription] Pro"),
            AccountPlanKind::Api if normalized.contains("FREE") => Some("Free"),
            AccountPlanKind::Api => Some("[API] Scale plan"),
            AccountPlanKind::MistralCode => match normalized.as_str() {
                "F" => Some("Mistral Code Free"),
                "E" => Some("Mistral Code Enterprise"),
                _ => None,
            },
        };
        let code_free = kind == AccountPlanKind::MistralCode && normalized == "F";
        let offers_upgrade = kind == AccountPlanKind::Api
            || (kind == AccountPlanKind::Chat && normalized == "FREE")
            || code_free;
        let rate_limit_upgrade = kind == AccountPlanKind::Api || code_free;
        let upgrade = self.account_action(AccountActionKind::UpgradeToPro);
        let switch_key = self.account_action(AccountActionKind::SwitchApiKey);
        let plan_offer = if whoami.prompt_switching_to_pro_plan {
            switch_key.clone()
        } else if offers_upgrade {
            upgrade.clone()
        } else {
            Value::Null
        };
        let teleport_eligible = kind != AccountPlanKind::MistralCode;
        Some(json!({
            "status": AccountStatus::Ready,
            "plan": {"kind": kind, "name": name, "title": title},
            "planOffer": plan_offer,
            "rateLimitAction": if rate_limit_upgrade { upgrade } else { Value::Null },
            "teleportEligible": teleport_eligible,
            "teleportAction": if teleport_eligible { Value::Null } else { switch_key },
        }))
    }

    fn account_action(&self, kind: AccountActionKind) -> Value {
        json!({
            "kind": kind,
            "url": format!("{}/code/extensions?focus=key", self.vibe_base_url().trim_end_matches('/')),
        })
    }
}

fn view(status: AccountStatus, teleport_action: &Value) -> Value {
    json!({
        "status": status,
        "plan": null,
        "planOffer": null,
        "rateLimitAction": null,
        "teleportEligible": false,
        "teleportAction": teleport_action,
    })
}

impl WorkspaceService {
    pub async fn read_identity(&self) -> Value {
        let Ok(snapshot) = self.config.load() else {
            return Value::Null;
        };
        let Some(provider) = snapshot.active_provider().filter(|provider| {
            provider.get("backend").and_then(TomlValue::as_str) == Some("mistral")
        }) else {
            return Value::Null;
        };
        let text = |key: &str| {
            provider
                .get(key)
                .and_then(TomlValue::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let base_url = text("api_base");
        let environ = DotenvValues::global(&self.paths.vibe_home).environment();
        let store = vibe_core::auth::KeyringStore::native();
        let Some(key) =
            vibe_core::auth::resolve_api_key(&text("api_key_env_var"), &environ, &store)
                .filter(|key| !key.is_empty())
        else {
            return Value::Null;
        };
        let identity = match self.identity_cache.peek(&base_url, &key).await {
            Some(cached) => Some(cached),
            None => match vibe_core::identity::HttpIdentityGateway::production() {
                Some(gateway) => {
                    vibe_core::identity::fetch_identity(&gateway, &base_url, &key, None).await
                }
                None => None,
            },
        };
        identity.map_or(Value::Null, |identity| identity_view(&identity))
    }
}

fn identity_view(identity: &vibe_core::identity::IdentityResult) -> Value {
    let entity = |entity: &Option<vibe_core::identity::IdentityEntity>| {
        entity.as_ref().map_or(
            Value::Null,
            |entity| json!({"id": entity.id, "name": entity.name}),
        )
    };
    json!({
        "id": identity.id,
        "email": identity.email,
        "firstName": identity.first_name,
        "lastName": identity.last_name,
        "workspace": entity(&identity.workspace),
        "organization": entity(&identity.organization),
    })
}

impl WorkspaceService {
    pub(crate) fn persist_connector_toggle(
        &self,
        name: &str,
        disabled: bool,
        tool_name: Option<&str>,
    ) -> Result<(), vibe_core::config::ConfigError> {
        self.config
            .persist_connector_toggle(name, disabled, tool_name)
            .map(|_| ())
    }

    pub(crate) fn config_snapshot(&self) -> Option<vibe_core::config::ConfigSnapshot> {
        self.config.load().ok()
    }

    pub(crate) fn credentials(&self) -> std::sync::Arc<dyn vibe_core::llm::Credentials> {
        std::sync::Arc::new(vibe_core::llm::AmbientCredentials::new(
            DotenvValues::global(&self.paths.vibe_home),
            vibe_core::auth::KeyringStore::native(),
        ))
    }

    pub(crate) fn resolve_credential(&self, variable: &str) -> Option<String> {
        let environ = self.credential_environment();
        let store = vibe_core::auth::KeyringStore::native();
        vibe_core::auth::resolve_api_key(variable, &environ, &store).filter(|key| !key.is_empty())
    }

    pub(crate) async fn connector_manage_url(
        &self,
        api_base: &str,
        api_key: &str,
    ) -> Option<String> {
        let gateway = vibe_core::identity::HttpIdentityGateway::production()?;
        let identity = self
            .identity_cache
            .resolve(&gateway, api_base, api_key, None)
            .await?;
        let organization = identity.organization.as_ref()?;
        let workspace = identity.workspace.as_ref()?;
        let share_context = pycompat::dumps(
            &serde_json::json!({
                "organizationId": organization.id,
                "workspaceId": workspace.id,
            }),
            Dumps {
                sort_keys: true,
                separators: Some((",", ":")),
                ..Dumps::DEFAULT
            },
        );
        let console = self.read_config(DEFAULT_CONSOLE_BASE_URL.to_owned(), |snapshot| {
            effective_text(snapshot, "console_base_url", DEFAULT_CONSOLE_BASE_URL)
        });
        Some(format!(
            "{}/build/connectors?shareContext={}",
            console.trim_end_matches('/'),
            vibe_core::pyurl::quote(&share_context, "")
        ))
    }
}

#[cfg(test)]
mod account_tests;
