use std::io::Write;
use std::path::Path;

use vibe_app_server::workspace::WorkspaceService;
use vibe_core::observability::{self, LogLevel};
use vibe_core::upgrade::run_upgrade_commands;

use crate::Arguments;
use crate::distribution::{REPOSITORY_URL, upgrade_commands};
use crate::update_notifier::{
    GitHubUpdateGateway, UpdateCacheStore, UpdateGateway, UpdateGatewayCause, dismiss_update,
    get_update_if_available, pending_update_from_cache,
};

use super::super::updates::{
    CheckUpgradeOutcome, UPDATING_MESSAGE, UpdateChoice, UpdatePromptMode, UpdatePromptResult,
    check_failed_message, classify_check_upgrade, update_failed_message, updated_message,
};
use super::{StartupError, dialog, vibe_home_directory};

#[cfg(test)]
mod gateway_tests;

const UPDATE_BASE_URL_ENVIRONMENT: &str = "VIBE_UPDATE_BASE_URL";

const GITHUB_TOKEN_ENVIRONMENT: &str = "GITHUB_TOKEN";

fn gateway_base_url() -> String {
    std::env::var(UPDATE_BASE_URL_ENVIRONMENT)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| GitHubUpdateGateway::DEFAULT_BASE_URL.to_owned())
}

#[must_use]
pub fn release_repository() -> Option<(&'static str, &'static str)> {
    REPOSITORY_URL
        .strip_prefix("https://github.com/")?
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .split_once('/')
        .filter(|(owner, repository)| !owner.is_empty() && !repository.is_empty())
}

#[must_use]
pub fn update_cache_store(arguments: &Arguments, working_directory: &Path) -> UpdateCacheStore {
    UpdateCacheStore::new(&vibe_home_directory(arguments, working_directory))
}

pub async fn run_check_upgrade(
    arguments: &Arguments,
    current_version: &str,
    output: &mut impl Write,
) -> Result<bool, StartupError> {
    let working_directory = match &arguments.workdir {
        Some(directory) => directory.clone(),
        None => {
            std::env::current_dir().map_err(|error| super::startup_io(Path::new("."), error))?
        }
    };
    let theme = match configured_theme(arguments, &working_directory) {
        Ok(theme) => theme,
        Err(message) => {
            report(output, &message)?;
            return Ok(true);
        }
    };
    let store = update_cache_store(arguments, &working_directory);
    let Some(gateway) = production_update_gateway() else {
        report(
            output,
            &check_failed_message(UpdateGatewayCause::Unknown.default_message()),
        )?;
        return Ok(true);
    };
    let result = get_update_if_available(
        &gateway,
        &store,
        current_version,
        vibe_core::clock::now_seconds_signed(),
        true,
    )
    .await;
    match classify_check_upgrade(result, current_version) {
        CheckUpgradeOutcome::UpToDate { message } => {
            report(output, &message)?;
            Ok(false)
        }
        CheckUpgradeOutcome::Failed { message } => {
            report(output, &message)?;
            Ok(true)
        }
        CheckUpgradeOutcome::Prompt { latest_version } => {
            let choice = resolve_update_prompt(
                current_version,
                &latest_version,
                UpdatePromptMode::CheckUpgrade,
                theme.as_deref(),
                output,
            )
            .await?;
            match choice {
                UpdatePromptResult::Continue | UpdatePromptResult::Quit => Ok(false),
                UpdatePromptResult::Updated => {
                    report(output, &updated_message(current_version, &latest_version))?;
                    Ok(false)
                }
                UpdatePromptResult::UpdateFailed => {
                    report(output, &update_failed_message(current_version))?;
                    Ok(true)
                }
            }
        }
    }
}

fn configured_theme(
    arguments: &Arguments,
    working_directory: &Path,
) -> Result<Option<String>, String> {
    let host = super::startup_host(arguments, working_directory);
    let trusted = arguments.trust || host.inspect_workspace_trust().trusted;
    let document = host
        .into_workspace(trusted)
        .map_err(|error| error.to_string())?
        .config_document()
        .map_err(|error| error.to_string())?;
    Ok(document
        .get("config")
        .and_then(|config| config.get("theme"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

pub async fn resolve_startup_update_prompt(
    workspace: &WorkspaceService,
    store: &UpdateCacheStore,
    current_version: &str,
    output: &mut impl Write,
) -> Result<Option<u8>, StartupError> {
    if !update_checks_enabled(workspace) {
        return Ok(None);
    }
    let cache = store.load();
    let Some(latest_version) = pending_update_from_cache(cache.as_ref(), current_version) else {
        return Ok(None);
    };
    let theme = workspace.config_document().ok().and_then(|document| {
        document
            .get("config")?
            .get("theme")?
            .as_str()
            .map(str::to_owned)
    });
    let result = resolve_update_prompt(
        current_version,
        &latest_version,
        UpdatePromptMode::Startup,
        theme.as_deref(),
        output,
    )
    .await?;
    match result {
        UpdatePromptResult::Continue => {
            if let Some(dismissed) = dismiss_update(cache.as_ref(), &latest_version) {
                store.store(&dismissed);
            }
        }
        UpdatePromptResult::Updated => {
            report(output, &updated_message(current_version, &latest_version))?;
        }
        UpdatePromptResult::UpdateFailed => {
            report(output, &update_failed_message(current_version))?;
        }
        UpdatePromptResult::Quit => {}
    }
    Ok(result.exit_code())
}

async fn resolve_update_prompt(
    current_version: &str,
    latest_version: &str,
    mode: UpdatePromptMode,
    theme: Option<&str>,
    output: &mut impl Write,
) -> Result<UpdatePromptResult, StartupError> {
    match dialog::run_update_dialog(current_version, latest_version, mode, theme)? {
        None => Ok(UpdatePromptResult::Quit),
        Some(UpdateChoice::Continue) => Ok(UpdatePromptResult::Continue),
        Some(UpdateChoice::Update) => {
            report(output, UPDATING_MESSAGE)?;
            Ok(run_upgrade(&upgrade_commands()).await)
        }
    }
}

async fn run_upgrade(commands: &[String]) -> UpdatePromptResult {
    let cancelled = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    UpdatePromptResult::from_upgrade(run_upgrade_commands(commands, cancelled).await)
}

#[must_use]
pub fn update_checks_enabled(workspace: &WorkspaceService) -> bool {
    workspace
        .config_document()
        .ok()
        .and_then(|document| {
            document
                .get("config")?
                .get("enable_update_checks")?
                .as_bool()
        })
        .unwrap_or(true)
}

pub async fn refresh_update_cache(
    gateway: &dyn UpdateGateway,
    store: &UpdateCacheStore,
    current_version: &str,
) {
    if let Err(error) = get_update_if_available(
        gateway,
        store,
        current_version,
        vibe_core::clock::now_seconds_signed(),
        false,
    )
    .await
    {
        observability::log(LogLevel::Warning, &format!("Update check failed\n{error}"));
    }
}

#[must_use]
pub fn production_update_gateway() -> Option<GitHubUpdateGateway> {
    let (owner, repository) = release_repository()?;
    Some(
        GitHubUpdateGateway::with_base_url(owner, repository, gateway_base_url())
            .ok()?
            .with_token(std::env::var(GITHUB_TOKEN_ENVIRONMENT).ok()),
    )
}

#[must_use]
pub fn scheduled_update_gateway(enabled: bool) -> Option<GitHubUpdateGateway> {
    enabled.then(production_update_gateway).flatten()
}

fn report(output: &mut impl Write, message: &str) -> Result<(), StartupError> {
    writeln!(output, "{message}").map_err(|error| StartupError::Terminal(error.to_string()))
}
