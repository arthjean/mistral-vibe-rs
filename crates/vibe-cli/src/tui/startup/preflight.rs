use std::ops::ControlFlow;
use std::path::PathBuf;

use vibe_app_server::workspace::WorkspaceService;

use super::{InteractiveInvocation, ResumeResolution, StartupError};
use crate::tui::onboarding::{self, OnboardingConclusion};
use crate::tui::setup::PersistedCredentialStore;
use crate::{Arguments, CliError, validate_arguments};

pub(in crate::tui) struct ReadyStartup {
    pub(in crate::tui) arguments: Arguments,
    pub(in crate::tui) working_directory: PathBuf,
    pub(in crate::tui) workspace: WorkspaceService,
    pub(in crate::tui) credential: Option<String>,
    pub(in crate::tui) post_mount_action: Option<super::PostMountAction>,
    pub(in crate::tui) update_cache: crate::update_notifier::UpdateCacheStore,
}

pub(in crate::tui) async fn preflight(
    invocation: InteractiveInvocation,
) -> Result<ControlFlow<Option<u8>, ReadyStartup>, CliError> {
    let InteractiveInvocation {
        mut arguments,
        post_mount_action,
        ..
    } = invocation;
    validate_arguments(&arguments)?;
    let working_directory = match &arguments.workdir {
        Some(path) => path.clone(),
        None => std::env::current_dir().map_err(CliError::CurrentDirectory)?,
    };
    let startup_host = super::startup_host(&arguments, &working_directory);
    let trust = super::resolve_workspace_trust(&mut arguments, &startup_host)?;
    if trust.cancelled {
        return Ok(ControlFlow::Break(None));
    }
    if !super::resolve_location_safety(trust.dangerous_warning.as_deref())? {
        return Ok(ControlFlow::Break(None));
    }
    match super::resolve_bare_resume(&arguments, &startup_host)? {
        ResumeResolution::Unchanged => {}
        ResumeResolution::StartNew => arguments.resume = None,
        ResumeResolution::Resume(session_id) => {
            arguments.resume = Some(session_id);
            arguments.continue_session = false;
        }
        ResumeResolution::Abort => return Ok(ControlFlow::Break(None)),
    }
    let credential = match resolve_credential(&arguments, &working_directory).await? {
        ControlFlow::Break(exit_code) => return Ok(ControlFlow::Break(exit_code)),
        ControlFlow::Continue(credential) => credential,
    };
    let workspace = startup_host
        .into_workspace(arguments.trust)
        .map_err(StartupError::from)?;
    let update_cache = super::update_cache_store(&arguments, &working_directory);
    if let Some(exit_code) = super::resolve_startup_update_prompt(
        &workspace,
        &update_cache,
        env!("CARGO_PKG_VERSION"),
        &mut std::io::stdout().lock(),
    )
    .await?
    {
        return Ok(ControlFlow::Break(Some(exit_code)));
    }
    Ok(ControlFlow::Continue(ReadyStartup {
        arguments,
        working_directory,
        workspace,
        credential,
        post_mount_action,
        update_cache,
    }))
}

async fn resolve_credential(
    arguments: &Arguments,
    working_directory: &std::path::Path,
) -> Result<ControlFlow<Option<u8>, Option<String>>, CliError> {
    let vibe_home = super::vibe_home_directory(arguments, working_directory);
    let store = PersistedCredentialStore::new(vibe_core::config::global_env_file(&vibe_home));
    let resolve = || {
        vibe_core::config::DotenvValues::global(&vibe_home)
            .variable(arguments.credential_environment())
            .filter(|credential| !credential.is_empty())
            .or_else(|| store.resolve(arguments.credential_environment()))
    };
    let credential = resolve();
    if !arguments.setup && credential.is_some() {
        return Ok(ControlFlow::Continue(credential));
    }
    match onboarding::run_onboarding(arguments, working_directory, &vibe_home, &store).await? {
        OnboardingConclusion::Exit(code) => Ok(ControlFlow::Break(Some(code))),
        OnboardingConclusion::Continue if arguments.setup => Ok(ControlFlow::Break(None)),
        OnboardingConclusion::Continue => Ok(ControlFlow::Continue(resolve())),
    }
}
