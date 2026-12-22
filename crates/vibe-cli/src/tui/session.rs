use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use vibe_app_server::client::{HeadlessService, LiveTurnDriver};
use vibe_app_server::experiments::SessionExperiments;
use vibe_app_server::vocabulary::McpSourceStatus;
use vibe_app_server::workspace::WorkspaceService;

use super::clipboard_images::ImageModels;
use super::cloud_workflow::CloudWorkflowState;
use super::interaction::IntegrationKind;
use super::pickers::McpSource;
use super::runtime::{BannerMetrics, InteractiveRuntime, RuntimeSkill, UiOperationCompletion};
use super::voice::{SpeechManager, VoiceManager, audio_credentials, audio_metadata};
use super::{
    Arguments, CliError, DEFAULT_CONTEXT_WINDOW, DEFAULT_MODEL, active_agent_safety, bootstrap,
    map_value, startup,
};

pub(super) fn start_runtime(
    arguments: &mut Arguments,
    working_directory: &Path,
    workspace: WorkspaceService,
    credential: String,
    ui_operation_sender: tokio::sync::mpsc::UnboundedSender<UiOperationCompletion>,
) -> Result<InteractiveRuntime, CliError> {
    let telemetry =
        crate::telemetry_observer_for(arguments, &workspace, crate::tui_launch_context())?;
    let experiments = Arc::new(
        SessionExperiments::new(
            &workspace,
            crate::cli_credentials(arguments),
            Some(crate::tui_launch_context()),
            telemetry.exposures(),
        )
        .on_harness(
            vibe_app_server::harness::HarnessSelection::resolve(
                arguments.experimental_harness,
                arguments.legacy_harness,
            )
            .use_unified,
        )
        .reporting_to(telemetry.clone()),
    );
    let banner = banner_metrics_from_workspace(&workspace, arguments, working_directory);
    let skills = runtime_skills(&workspace);
    let preferences = startup_preferences(arguments, &workspace)?;
    let mut driver = LiveTurnDriver::from_credential(
        bootstrap::live_driver_config(arguments, &preferences.model, &workspace)?,
        credential.clone(),
    )?;
    driver = driver
        .with_event_observer(telemetry.clone())
        .with_request_census(telemetry.context());
    let configuration = workspace.clone();
    let server = bootstrap::resource_server(
        arguments,
        workspace,
        credential.clone(),
        Some(driver.sampling_handler(&preferences.model)),
    )?
    .using_client_telemetry(telemetry.clone());
    let mut service =
        HeadlessService::new_interactive_shared_with_server(Arc::new(driver), server)?;
    let session_start = std::time::Instant::now();
    let options = |arguments: &Arguments| {
        bootstrap::session_options(
            arguments,
            working_directory,
            preferences.model.clone(),
            Some(preferences.mode.clone()),
            preferences.reasoning_effort.clone(),
            bootstrap::Launch::Interactive,
        )
    };
    let session_id = match service.start_session(&options(arguments)) {
        Err(vibe_app_server::client::ClientError::Protocol(
            vibe_app_server::client::ProtocolErrorCode::NotFound,
            message,
        )) if arguments.continue_session && message == "No session to continue" => {
            arguments.continue_session = false;
            service.start_session(&options(arguments))?
        }
        started => started?,
    };
    let session_init_duration_ms =
        u64::try_from(session_start.elapsed().as_millis()).unwrap_or(u64::MAX);
    experiments.start(&session_id);
    let awaiting_model = experiments.awaits_model();
    experiments.follow_resets(
        &telemetry.context().session_resets,
        &session_id,
        working_directory,
        arguments.trust,
    );
    let published_config =
        super::runtime::published_config_view(&mut service, &session_id).unwrap_or(Value::Null);
    let voice_enabled = published_config
        .get("voiceModeEnabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let vibe_home = startup::vibe_home_directory(arguments, working_directory);
    let audio_session_id = Arc::new(std::sync::Mutex::new(session_id.clone()));
    let audio_metadata = audio_metadata(&audio_session_id);
    let credentials = audio_credentials(&vibe_home);
    let voice = VoiceManager::production(
        &published_config,
        Arc::clone(&credentials),
        Arc::clone(&audio_metadata),
        voice_enabled,
    );
    let speech = SpeechManager::production(&published_config, credentials, audio_metadata);
    let session = service.session(&session_id)?;
    let agent_name = session
        .intent
        .agent
        .clone()
        .unwrap_or_else(|| "default".to_owned());
    let safety = active_agent_safety(&mut service, &session_id, &agent_name);
    let experimental_harness =
        super::runtime::published_experimental_harness(&mut service, &session_id);
    Ok(InteractiveRuntime {
        service,
        experiments: Some(experiments),
        workspace: configuration,
        session_id,
        model: session.intent.model.unwrap_or(preferences.model),
        image_models: preferences.image_models,
        thinking: session
            .intent
            .reasoning_effort
            .unwrap_or_else(|| "off".to_owned()),
        mode: session
            .intent
            .mode
            .unwrap_or_else(|| preferences.mode.clone()),
        agent_name,
        safety,
        banner,
        context_tokens: 0,
        context_window: DEFAULT_CONTEXT_WINDOW,
        auto_approve: session.intent.auto_approve,
        registry_skills_enabled: preferences.registry_skills_enabled,
        experimental_harness,
        plugins_panel: None,
        config_target: None,
        remote_project_overlay: None,
        remote_project_draft: None,
        ui_operation_sender,
        ui_operation_generation: 0,
        active_ui_operation: None,
        skills,
        shell: None,
        cloud: CloudWorkflowState::default(),
        pending_switch: None,
        awaiting_model,
        telemetry: Some(telemetry),
        session_init_duration_ms: Some(session_init_duration_ms),
        voice,
        speech,
        narration_summary: None,
        audio_session_id,
        #[cfg(test)]
        recorded: std::sync::Mutex::default(),
    })
}

struct StartupPreferences {
    model: String,
    image_models: ImageModels,
    mode: String,
    reasoning_effort: Option<String>,
    registry_skills_enabled: bool,
}

fn startup_preferences(
    arguments: &Arguments,
    workspace: &WorkspaceService,
) -> Result<StartupPreferences, CliError> {
    let snapshot = workspace
        .layered_config()
        .load()
        .map_err(|error| CliError::Terminal(error.to_string()))?;
    let configured_model = snapshot.active_model_alias().map(ToOwned::to_owned);
    let document = snapshot.public_view();
    let config = document.get("config");
    let model = match &arguments.model {
        Some(model) => model.clone(),
        None => configured_model.unwrap_or_else(|| arguments.model().to_owned()),
    };
    let mut image_models = ImageModels::default();
    image_models.insert(DEFAULT_MODEL, true);
    if let Some(models) = config
        .and_then(|config| config.get("models"))
        .and_then(Value::as_object)
    {
        for (alias, configured) in models {
            let supports_images = configured
                .get("supports_images")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            image_models.insert(alias, supports_images);
            if let Some(name) = configured.get("name").and_then(Value::as_str) {
                image_models.insert(name, supports_images);
            }
        }
    }
    let reasoning_effort = config
        .and_then(|config| config.get("thinking"))
        .and_then(Value::as_str)
        .filter(|value| *value != "off")
        .map(ToOwned::to_owned);
    let mode = if arguments.agent.as_deref() == Some("plan") {
        "plan".to_owned()
    } else {
        config
            .and_then(|config| config.get("mode"))
            .and_then(Value::as_str)
            .filter(|mode| matches!(*mode, "code" | "plan"))
            .unwrap_or("code")
            .to_owned()
    };
    Ok(StartupPreferences {
        model,
        image_models,
        mode,
        reasoning_effort,
        registry_skills_enabled: config
            .and_then(|config| config.get("experimental_enable_registry_skills"))
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

pub(super) fn runtime_skills(workspace: &WorkspaceService) -> BTreeMap<String, RuntimeSkill> {
    workspace
        .dispatch("skills/list", &BTreeMap::new())
        .ok()
        .and_then(|dispatch| dispatch.result.get("skills").cloned())
        .map_or_else(BTreeMap::new, |skills| parse_runtime_skills(Some(&skills)))
}

pub(super) fn parse_runtime_skills(skills: Option<&Value>) -> BTreeMap<String, RuntimeSkill> {
    skills
        .and_then(Value::as_array)
        .cloned()
        .into_iter()
        .flatten()
        .filter(|skill| {
            skill
                .get("userInvocable")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
        .filter_map(|skill| {
            let name = skill.get("name").and_then(Value::as_str)?.to_owned();
            Some((
                name.clone(),
                RuntimeSkill {
                    name,
                    description: skill
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                },
            ))
        })
        .collect()
}

pub(super) fn banner_metrics_from_workspace(
    workspace: &WorkspaceService,
    arguments: &Arguments,
    working_directory: &Path,
) -> BannerMetrics {
    let mut banner = BannerMetrics::default();
    if let Ok(dispatch) = workspace.dispatch("skills/list", &BTreeMap::new()) {
        banner.skills_count = dispatch
            .result
            .get("skills")
            .and_then(Value::as_array)
            .map_or(0, |skills| {
                skills
                    .iter()
                    .filter(|skill| skill.get("source").and_then(Value::as_str) != Some("builtin"))
                    .count()
            });
    }
    if let Ok(servers) = workspace.mcp_servers_for_session(working_directory, arguments.trust, &[])
    {
        banner.mcp_servers_total = servers.len();
        banner.mcp_servers_enabled = servers.iter().filter(|server| server.enabled).count();
    }
    banner
}

pub(super) async fn refresh_server_banner_metrics(
    service: &mut HeadlessService<LiveTurnDriver>,
    session_id: &str,
    banner: &mut BannerMetrics,
) {
    if let Ok(dispatch) = service
        .public_call_async("connectors/read", json!({"sessionId": session_id}))
        .await
        && let Some(counts) = dispatch.result.get("counts")
    {
        banner.connectors_connected = json_usize(counts.get("connected"));
        banner.connectors_total = json_usize(counts.get("total"));
    }
    if let Ok(dispatch) = service
        .public_call_async("mcp/read", json!({"sessionId": session_id}))
        .await
        && let Ok(sources) = McpSource::published(&map_value(dispatch.result))
    {
        let servers = sources
            .iter()
            .filter(|source| source.kind == IntegrationKind::McpServer)
            .collect::<Vec<_>>();
        banner.mcp_servers_total = servers.len();
        banner.mcp_servers_enabled = servers
            .iter()
            .filter(|source| source.status != McpSourceStatus::Disabled)
            .count();
    }
    if let Ok(result) = service.public_call("diagnostics/list", json!({"sessionId": session_id})) {
        banner.hooks_count = json_usize(result.get("hooksCount"));
    }
    if let Ok(dispatch) = service
        .public_call_async("account/read", json!({"sessionId": session_id}))
        .await
    {
        banner.plan = dispatch
            .result
            .get("account")
            .and_then(|account| account.get("plan"))
            .and_then(|plan| plan.get("title"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
    }
}

fn json_usize(value: Option<&Value>) -> usize {
    value
        .and_then(Value::as_u64)
        .and_then(|value| usize::try_from(value).ok())
        .unwrap_or_default()
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_preferences_read_the_shipped_default_configuration() {
        let temporary = tempfile::tempdir().expect("temporary home");
        let workspace_service = WorkspaceService::for_runtime_session_root(
            temporary.path().join(".vibe/sessions"),
            temporary.path().join("workspace"),
        );
        let arguments = <Arguments as clap::Parser>::try_parse_from(["vibe"])
            .expect("interactive arguments parse");

        let preferences = startup_preferences(&arguments, &workspace_service)
            .expect("preferences read from defaults");

        assert_eq!(preferences.model, DEFAULT_MODEL);
        assert!(preferences.image_models.get(DEFAULT_MODEL).supports_images);
        assert!(
            preferences
                .image_models
                .get("mistral-vibe-cli-latest")
                .supports_images,
            "the model's own name resolves alongside its alias"
        );
        assert!(
            !preferences.image_models.get("local").supports_images,
            "a model that takes no image is published as such"
        );
        assert_eq!(preferences.reasoning_effort, None);
    }

    #[test]
    fn a_model_only_builtin_is_not_invocable_from_the_composer() {
        let temporary = tempfile::tempdir().expect("temporary home");
        let workspace_service = WorkspaceService::for_runtime_session_root(
            temporary.path().join(".vibe/sessions"),
            temporary.path().join("workspace"),
        );

        let skills = runtime_skills(&workspace_service);

        assert!(
            !skills.contains_key("vibe"),
            "`vibe` is not user invocable, so the composer cannot invoke it"
        );
        assert!(
            skills.contains_key("skill-creator"),
            "`skill-creator` is user invocable and reachable as a slash word"
        );
    }

    #[test]
    fn the_banner_counts_custom_skills_only() {
        let temporary = tempfile::tempdir().expect("temporary home");
        let workspace = temporary.path().join("workspace");
        let vibe_home = temporary.path().join(".vibe");
        std::fs::create_dir_all(&vibe_home).expect("vibe home");
        let workspace_service = WorkspaceService::for_runtime_session_root(
            vibe_home.join("sessions"),
            workspace.clone(),
        );
        let arguments = <Arguments as clap::Parser>::try_parse_from(["vibe"])
            .expect("interactive arguments parse");
        let counted = || {
            banner_metrics_from_workspace(&workspace_service, &arguments, &workspace).skills_count
        };

        assert_eq!(
            counted(),
            0,
            "only the two builtins are published, and neither is the operator's"
        );

        for name in ["alpha", "beta", "gamma"] {
            let directory = vibe_home.join("skills").join(name);
            std::fs::create_dir_all(&directory).expect("skill directory");
            std::fs::write(
                directory.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: A user skill.\n---\n\nBody.\n"),
            )
            .expect("skill file");
        }
        assert_eq!(
            counted(),
            3,
            "the three user skills count and the builtins beside them do not"
        );

        std::fs::write(
            vibe_home.join("config.toml"),
            "disabled_skills = [\"beta\"]\n",
        )
        .expect("user configuration");
        assert_eq!(
            counted(),
            2,
            "the withheld skill is never published, so the count reads the filtered catalog"
        );
    }
}
