use std::time::Duration;

use toml::Table;

use crate::config::registry::default_document;
use crate::identity::{IdentityResolver, IdentityResult};
use crate::telemetry::{LaunchContext, mistral_provider, platform_arch, platform_id};
use crate::whoami::{NO_PLAN_DATA, WhoAmIResolver, WhoAmIResult, derive_user_plan};

use super::cache::EvalCache;
use super::manager::ExperimentManager;
use super::models::{EvalResponse, ExperimentAttributes};

pub const EXPERIMENT_IDENTITY_TIMEOUT: Duration = Duration::from_millis(10_000);

pub type CredentialSource = dyn Fn(&str) -> Option<String> + Send + Sync;

pub trait ExperimentStateSink: Send + Sync {
    fn persist(&self, state: &EvalResponse);
}

pub struct PlanSources<'a> {
    pub identity: &'a dyn IdentityResolver,
    pub whoami: &'a dyn WhoAmIResolver,
    pub harness: &'a str,
}

async fn fetch_plan_attributes(
    effective: &Table,
    credentials: &CredentialSource,
    launch: Option<&LaunchContext>,
    sources: &PlanSources<'_>,
) -> (Option<ExperimentAttributes>, Option<String>) {
    let Some((api_base, api_key)) = mistral_provider_and_api_key(effective, credentials) else {
        if mistral_provider(effective).is_none() {
            let mut sentinel = build_attributes(effective, launch, sources.harness, None, None);
            sentinel.plan_type = Some(NO_PLAN_DATA.to_owned());
            sentinel.plan_name = Some(NO_PLAN_DATA.to_owned());
            return (Some(sentinel), Some(NO_PLAN_DATA.to_owned()));
        }
        return (None, None);
    };
    let console = effective
        .get("console_base_url")
        .and_then(toml::Value::as_str)
        .map_or_else(
            || crate::auth::DEFAULT_CONSOLE_BASE_URL.to_owned(),
            ToOwned::to_owned,
        );
    let (identity, whoami) = tokio::join!(
        sources
            .identity
            .resolve(&api_base, &api_key, Some(EXPERIMENT_IDENTITY_TIMEOUT)),
        sources
            .whoami
            .resolve(&console, &api_key, Some(EXPERIMENT_IDENTITY_TIMEOUT)),
    );
    let attributes = build_attributes(
        effective,
        launch,
        sources.harness,
        identity.as_ref(),
        whoami.as_ref(),
    );
    (Some(attributes), derive_user_plan(whoami.as_ref()))
}

pub async fn initialize_experiments(
    effective: &Table,
    credentials: &CredentialSource,
    manager: &mut ExperimentManager,
    launch: Option<&LaunchContext>,
    sources: &PlanSources<'_>,
    sink: &dyn ExperimentStateSink,
    cache: Option<&EvalCache>,
) -> (bool, Option<String>) {
    if !experiments_allowed(effective)
        && let Some(cache) = cache
    {
        cache.clear();
    }
    if !telemetry_enabled(effective) {
        return (false, None);
    }
    let (attributes, user_plan) =
        fetch_plan_attributes(effective, credentials, launch, sources).await;
    let Some(attributes) = attributes else {
        return (false, user_plan);
    };
    if user_plan.as_deref() == Some(NO_PLAN_DATA) || !experiments_enabled(effective) {
        manager.set_attributes(attributes);
        return (false, user_plan);
    }
    manager.initialize(&attributes).await;
    let Some(state) = manager.export_state() else {
        return (false, user_plan);
    };
    if attributes.user_id.is_some()
        && let Some(cache) = cache
    {
        cache.store(effective, credentials, state);
    }
    sink.persist(state);
    (true, user_plan)
}

pub async fn resolve_plan_attributes(
    effective: &Table,
    credentials: &CredentialSource,
    manager: &mut ExperimentManager,
    launch: Option<&LaunchContext>,
    sources: &PlanSources<'_>,
) -> Option<String> {
    if !telemetry_enabled(effective) {
        return None;
    }
    let (attributes, user_plan) =
        fetch_plan_attributes(effective, credentials, launch, sources).await;
    if let Some(attributes) = attributes {
        manager.set_attributes(attributes);
    }
    user_plan
}

pub fn hydrate_experiments_from_session(
    effective: &Table,
    manager: &mut ExperimentManager,
    state: Option<EvalResponse>,
) -> bool {
    if !experiments_allowed(effective) {
        return false;
    }
    let Some(state) = state else {
        return false;
    };
    manager.hydrate(state);
    true
}

#[must_use]
pub fn experiments_allowed(effective: &Table) -> bool {
    telemetry_enabled(effective) && experiments_enabled(effective)
}

fn telemetry_enabled(effective: &Table) -> bool {
    effective
        .get("enable_telemetry")
        .and_then(toml::Value::as_bool)
        .unwrap_or(true)
}

fn experiments_enabled(effective: &Table) -> bool {
    effective
        .get("experiments")
        .and_then(toml::Value::as_table)
        .and_then(|table| table.get("enable"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(true)
}

#[must_use]
pub fn mistral_provider_and_api_key(
    effective: &Table,
    credentials: &CredentialSource,
) -> Option<(String, String)> {
    let provider = mistral_provider(effective)?;
    let api_base = provider
        .get("api_base")
        .and_then(toml::Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let variable = provider
        .get("api_key_env_var")
        .and_then(toml::Value::as_str)?;
    if variable.is_empty() {
        return None;
    }
    let api_key = credentials(variable).filter(|value| !value.is_empty())?;
    Some((api_base, api_key))
}

#[must_use]
pub fn build_attributes(
    effective: &Table,
    launch: Option<&LaunchContext>,
    harness: &str,
    identity: Option<&IdentityResult>,
    whoami: Option<&WhoAmIResult>,
) -> ExperimentAttributes {
    ExperimentAttributes {
        user_id: identity.map(|identity| identity.id.clone()),
        entrypoint: launch.map_or_else(
            || UNKNOWN_ENTRYPOINT.to_owned(),
            |launch| launch.agent_entrypoint.clone(),
        ),
        harness: harness.to_owned(),
        agent_version: launch.map_or_else(
            || crate::telemetry::version().to_owned(),
            |launch| launch.agent_version.clone(),
        ),
        client_name: launch.map(|launch| launch.client_name.clone()),
        client_version: launch.map(|launch| launch.client_version.clone()),
        os: platform_id(),
        arch: platform_arch(),
        terminal_emulator: launch.and_then(|launch| launch.terminal_emulator.clone()),
        custom_system_prompt: custom_system_prompt(effective),
        organization_id: identity
            .and_then(IdentityResult::organization_id)
            .map(ToOwned::to_owned),
        organization_kind: whoami.and_then(|whoami| whoami.organization_kind.clone()),
        workspace_id: identity
            .and_then(|identity| identity.workspace.as_ref())
            .map(|workspace| workspace.id.clone()),
        customer_id: whoami.and_then(|whoami| whoami.customer_id.clone()),
        plan_type: whoami.map(|whoami| whoami.plan_type.as_str().to_owned()),
        plan_name: whoami.map(|whoami| whoami.plan_name.clone()),
    }
}

const UNKNOWN_ENTRYPOINT: &str = "unknown";

fn custom_system_prompt(effective: &Table) -> bool {
    let declared = default_document()
        .get("system_prompt_id")
        .and_then(toml::Value::as_str)
        .map(ToOwned::to_owned);
    effective
        .get("system_prompt_id")
        .and_then(toml::Value::as_str)
        .is_some_and(|value| Some(value.to_owned()) != declared)
}
