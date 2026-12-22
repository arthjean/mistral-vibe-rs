pub mod context;
mod driver;
pub mod model;
mod render;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use toml::{Table, Value};
use vibe_app_server::workspace::WorkspaceService;
use vibe_core::auth::{PersistOutcome, ProviderCredentialsRequest, ProviderCredentialsResult};
use vibe_core::telemetry::TelemetryRecord;
use vibe_core::whoami::{HttpWhoAmIGateway, resolve_tenant_domains};

use self::context::OnboardingContext;
use self::model::{OnboardingOutcome, OnboardingPorts};
use super::setup::PersistedCredentialStore;
use super::startup;
use crate::{Arguments, CliError, CliTelemetryObserver};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnboardingConclusion {
    Exit(u8),
    Continue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitPlan {
    pub exit_code: Option<u8>,
    pub message: String,
    pub persist_theme: bool,
}

#[must_use]
pub fn exit_plan(outcome: &OnboardingOutcome, global_env_file: &Path) -> ExitPlan {
    match outcome {
        OnboardingOutcome::Cancelled => ExitPlan {
            exit_code: Some(0),
            message: "Setup canceled. Nothing was saved; run vibe again whenever you are ready."
                .to_owned(),
            persist_theme: false,
        },
        OnboardingOutcome::EnvVarError { detail } => ExitPlan {
            exit_code: Some(1),
            message: format!(
                "The API key was not saved: this provider names an unusable environment \
                 variable ({detail}). Fix the api_key_env_var setting of that provider in \
                 your configuration, then run setup again."
            ),
            persist_theme: false,
        },
        OnboardingOutcome::SaveError { detail } => ExitPlan {
            exit_code: None,
            message: format!(
                "Warning: the API key could not be stored durably: {detail}. The key works \
                 for this session alone; adding it to {} yourself may be required.",
                global_env_file.display()
            ),
            persist_theme: true,
        },
        OnboardingOutcome::ProviderConfigError { detail } => ExitPlan {
            exit_code: None,
            message: format!(
                "Warning: the API key was saved, but the sign-in configuration was not \
                 ({detail}). Update the provider's browser_auth_base_url and \
                 browser_auth_api_base_url settings in config.toml yourself."
            ),
            persist_theme: true,
        },
        OnboardingOutcome::Completed => ExitPlan {
            exit_code: None,
            message: "Setup is complete. Run vibe to start your first session.".to_owned(),
            persist_theme: true,
        },
    }
}

struct ProductionPorts<'a> {
    store: &'a PersistedCredentialStore,
    workspace: &'a WorkspaceService,
    telemetry: Option<Arc<CliTelemetryObserver>>,
}

impl OnboardingPorts for ProductionPorts<'_> {
    fn persist_api_key(
        &mut self,
        env_key: &str,
        provider: &Table,
        api_key: &str,
        custom_domain: bool,
    ) -> PersistOutcome {
        let backend_is_mistral = provider.get("backend").and_then(Value::as_str) == Some("mistral");
        let report = self
            .store
            .persist_report(env_key, backend_is_mistral, api_key, custom_domain);
        if let Some(telemetry) = self.telemetry.as_ref() {
            for event in &report.telemetry {
                let _ = telemetry.enqueue(
                    &TelemetryRecord::OnboardingApiKeyAdded {
                        custom_domain: event.custom_domain,
                    },
                    None,
                );
            }
        }
        report.outcome
    }

    fn persist_provider_credentials(
        &mut self,
        request: &ProviderCredentialsRequest,
    ) -> ProviderCredentialsResult {
        vibe_core::auth::persist_provider_credentials(&self.workspace.layered_config(), request)
    }

    fn resolve_tenant_domains(
        &mut self,
        provider: Table,
        console_base_url: &str,
        api_key: &str,
        vibe_base_url: &str,
    ) -> (Table, String) {
        let Some(gateway) = HttpWhoAmIGateway::production() else {
            return (provider, vibe_base_url.to_owned());
        };
        tokio::task::block_in_place(|| {
            tokio::runtime::Handle::current().block_on(resolve_tenant_domains(
                &gateway,
                provider,
                console_base_url,
                api_key,
                vibe_base_url,
            ))
        })
    }
}

pub async fn run_onboarding(
    arguments: &Arguments,
    working_directory: &Path,
    vibe_home: &Path,
    credential_store: &PersistedCredentialStore,
) -> Result<OnboardingConclusion, CliError> {
    let workspace = startup::startup_host(arguments, working_directory)
        .into_workspace(arguments.trust)
        .map_err(startup::StartupError::from)?;
    let context = onboarding_context(&workspace);
    let telemetry = crate::telemetry_observer(arguments, &workspace).ok();
    let mut ports = ProductionPorts {
        store: credential_store,
        workspace: &workspace,
        telemetry: telemetry.clone(),
    };
    let run = driver::run_flow(context, &mut ports).await?;
    if let Some(telemetry) = telemetry {
        telemetry.flush().await;
    }
    let plan = exit_plan(&run.outcome, &global_env_file(vibe_home));
    if plan.persist_theme {
        persist_theme(&workspace, run.selected_theme);
    }
    println!("\n{}\n", plan.message);
    Ok(match plan.exit_code {
        Some(code) => OnboardingConclusion::Exit(code),
        None => OnboardingConclusion::Continue,
    })
}

fn onboarding_context(workspace: &WorkspaceService) -> OnboardingContext {
    let config = workspace
        .layered_config()
        .load()
        .ok()
        .and_then(|snapshot| serde_json::to_value(snapshot.effective).ok());
    OnboardingContext::from_effective_config(config.as_ref())
}

fn global_env_file(vibe_home: &Path) -> PathBuf {
    vibe_core::config::global_env_file(vibe_home)
}

fn persist_theme(workspace: &WorkspaceService, theme: &str) {
    let params = std::collections::BTreeMap::from([(
        "writes".to_owned(),
        serde_json::json!([{
            "target": "user",
            "mutations": [{"path": ["theme"], "value": theme}],
        }]),
    )]);
    if let Err(error) = workspace.dispatch("config/batchWrite", &params) {
        eprintln!("Warning: the chosen theme could not be saved: {error}");
    }
}

#[cfg(test)]
mod context_tests;
#[cfg(test)]
mod model_tests;
