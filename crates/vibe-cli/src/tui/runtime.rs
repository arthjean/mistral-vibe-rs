use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use vibe_app_server::client::{
    AgentStatsSnapshot, HeadlessService, LiveTurnDriver, PendingPublicCall, PublicDispatch,
    PublicNotification,
};
use vibe_app_server::workspace::WorkspaceService;
use vibe_core::telemetry::TelemetryRecord;

use super::chat_input::Safety;
use super::clipboard_images::{ImageModel, ImageModels};
use super::cloud_workflow::CloudWorkflowState;
use super::commands::CommandContext;
use super::interaction::{self, Overlay};
use super::shell::ActiveShell;
use super::state::TuiState;
use super::voice::{SpeechManager, VoiceManager};
use super::{
    CliTelemetryObserver, apply_public_notifications, remote_project_workflow, switching, workflow,
};

#[derive(Debug, Clone)]
pub(super) struct RuntimeSkill {
    pub(super) name: String,
    pub(super) description: String,
}

pub(super) struct InteractiveRuntime {
    pub(super) service: HeadlessService<LiveTurnDriver>,
    pub(super) experiments: Option<Arc<vibe_app_server::experiments::SessionExperiments>>,
    pub(super) workspace: WorkspaceService,
    pub(super) session_id: String,
    pub(super) model: String,
    pub(super) image_models: ImageModels,
    pub(super) thinking: String,
    pub(super) mode: String,
    pub(super) agent_name: String,
    pub(super) safety: Safety,
    pub(super) banner: BannerMetrics,
    pub(super) context_tokens: u64,
    pub(super) context_window: u64,
    pub(super) auto_approve: bool,
    pub(super) registry_skills_enabled: bool,
    pub(super) experimental_harness: bool,
    pub(super) plugins_panel: Option<super::plugins::PluginsPanel>,
    pub(super) config_target: Option<interaction::ConfigLayerTarget>,
    pub(super) remote_project_overlay: Option<Overlay>,
    pub(super) remote_project_draft: Option<interaction::RemoteProjectDraft>,
    pub(super) ui_operation_sender: tokio::sync::mpsc::UnboundedSender<UiOperationCompletion>,
    pub(super) ui_operation_generation: u64,
    pub(super) active_ui_operation: Option<u64>,
    pub(super) skills: BTreeMap<String, RuntimeSkill>,
    pub(super) shell: Option<ActiveShell>,
    pub(super) cloud: CloudWorkflowState,
    pub(super) pending_switch: Option<switching::SwitchRequest>,
    pub(super) awaiting_model: bool,
    pub(super) telemetry: Option<Arc<CliTelemetryObserver>>,
    pub(super) session_init_duration_ms: Option<u64>,
    pub(super) voice: VoiceManager,
    pub(super) speech: SpeechManager,
    pub(super) audio_session_id: Arc<std::sync::Mutex<String>>,
    pub(super) narration_summary: Option<tokio::task::AbortHandle>,
    #[cfg(test)]
    pub(super) recorded: std::sync::Mutex<Vec<TelemetryRecord>>,
}

#[derive(Debug, Clone)]
pub(super) enum UiOperation {
    Mcp(workflow::McpPendingOperation),
    RemoteProject(remote_project_workflow::ProjectPendingOperation),
    NarrationSummary(u64),
}

pub(super) struct UiOperationCompletion {
    pub(super) generation: Option<u64>,
    pub(super) operation: UiOperation,
    pub(super) result: Result<PublicDispatch, String>,
}

pub(super) fn published_config_view(
    service: &mut HeadlessService<LiveTurnDriver>,
    session_id: &str,
) -> Option<Value> {
    service
        .public_call("config/read", json!({"sessionId": session_id}))
        .ok()?
        .get("config")
        .cloned()
}

pub(super) fn schedule_ui_call(
    runtime: &mut InteractiveRuntime,
    method: &str,
    params: Value,
    operation: UiOperation,
    state: &mut TuiState,
) -> bool {
    if !ui_slot_is_free(runtime, state) {
        return false;
    }
    let Some(pending) = begin_session_call(runtime, method, params, state) else {
        return false;
    };
    let generation = claim_ui_slot(runtime);
    deliver_completion(
        runtime,
        Some(generation),
        operation,
        complete_within(pending, Duration::from_secs(30)),
    );
    true
}

const BACKGROUND_CALL_LIMIT: Duration = Duration::from_secs(330);

pub(super) fn schedule_ui_background(
    runtime: &mut InteractiveRuntime,
    method: &str,
    params: Value,
    progress: impl Fn(&PublicNotification) -> Option<UiOperation> + Send + Sync + 'static,
    operation: UiOperation,
    state: &mut TuiState,
) -> bool {
    let Some(pending) = begin_session_call(runtime, method, params, state) else {
        return false;
    };
    let live = runtime.ui_operation_sender.clone();
    let pending = pending.with_listener(Arc::new(move |notification: PublicNotification| {
        if let Some(operation) = progress(&notification) {
            let _ = live.send(UiOperationCompletion {
                generation: None,
                operation,
                result: Ok(PublicDispatch {
                    result: BTreeMap::new(),
                    notifications: vec![notification],
                }),
            });
        }
    }));
    deliver_completion(
        runtime,
        None,
        operation,
        complete_within(pending, BACKGROUND_CALL_LIMIT),
    );
    true
}

pub(super) fn schedule_ui_external<F>(
    runtime: &mut InteractiveRuntime,
    operation: UiOperation,
    work: F,
    state: &mut TuiState,
) -> bool
where
    F: Future<Output = Result<(), String>> + Send + 'static,
{
    if !ui_slot_is_free(runtime, state) {
        return false;
    }
    let generation = claim_ui_slot(runtime);
    deliver_completion(runtime, Some(generation), operation, async move {
        work.await.map(|()| PublicDispatch {
            result: BTreeMap::new(),
            notifications: Vec::new(),
        })
    });
    true
}

fn ui_slot_is_free(runtime: &InteractiveRuntime, state: &mut TuiState) -> bool {
    if runtime.active_ui_operation.is_some() {
        state.push_diagnostic("An interactive operation is already in progress");
        return false;
    }
    true
}

fn claim_ui_slot(runtime: &mut InteractiveRuntime) -> u64 {
    runtime.ui_operation_generation = runtime.ui_operation_generation.saturating_add(1);
    runtime.active_ui_operation = Some(runtime.ui_operation_generation);
    runtime.ui_operation_generation
}

fn begin_session_call(
    runtime: &mut InteractiveRuntime,
    method: &str,
    mut params: Value,
    state: &mut TuiState,
) -> Option<PendingPublicCall> {
    let Some(fields) = params.as_object_mut() else {
        state.push_diagnostic("Interactive operation parameters must be an object");
        return None;
    };
    fields
        .entry("sessionId")
        .or_insert_with(|| json!(runtime.session_id));
    match runtime.service.begin_public_call(method, params) {
        Ok(pending) => Some(pending),
        Err(error) => {
            state.push_diagnostic(error.to_string());
            None
        }
    }
}

async fn complete_within(
    pending: PendingPublicCall,
    limit: Duration,
) -> Result<PublicDispatch, String> {
    tokio::time::timeout(limit, pending.complete())
        .await
        .map_err(|_| "Interactive operation timed out".to_owned())
        .and_then(|result| result.map_err(|error| error.to_string()))
}

fn deliver_completion(
    runtime: &InteractiveRuntime,
    generation: Option<u64>,
    operation: UiOperation,
    work: impl Future<Output = Result<PublicDispatch, String>> + Send + 'static,
) {
    let sender = runtime.ui_operation_sender.clone();
    tokio::spawn(async move {
        let result = work.await;
        let _ = sender.send(UiOperationCompletion {
            generation,
            operation,
            result,
        });
    });
}

pub(super) fn apply_ui_operation_completion(
    completion: UiOperationCompletion,
    runtime: &mut Option<InteractiveRuntime>,
    state: &mut TuiState,
) {
    let Some(runtime) = runtime.as_mut() else {
        return;
    };
    if let Some(generation) = completion.generation {
        if runtime.active_ui_operation != Some(generation) {
            return;
        }
        runtime.active_ui_operation = None;
        if let Ok(dispatch) = &completion.result {
            apply_public_notifications(dispatch, state);
        }
    }
    match completion.operation {
        UiOperation::Mcp(operation) => {
            workflow::apply_pending_operation(operation, completion.result, runtime, state);
        }
        UiOperation::RemoteProject(operation) => {
            remote_project_workflow::apply_pending_operation(
                operation,
                completion.result,
                runtime,
                state,
            );
        }
        UiOperation::NarrationSummary(generation) => {
            super::narration::apply_summary(generation, completion.result, runtime, state);
        }
    }
}

impl InteractiveRuntime {
    pub(super) fn session_stats(&mut self) -> AgentStatsSnapshot {
        self.service
            .stats(&self.session_id)
            .map(|(stats, _)| stats)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(in crate::tui) fn take_reported(&self) -> Vec<TelemetryRecord> {
        std::mem::take(&mut *vibe_core::sync::lock(&self.recorded))
    }

    pub(super) fn report_reset_session(&self, previous: &str) {
        if let Some(experiments) = self.experiments.as_ref() {
            vibe_core::telemetry::SessionReset::reset(
                experiments.as_ref(),
                previous,
                &self.session_id,
            );
        }
    }

    pub(super) fn report(&self, record: &TelemetryRecord) {
        #[cfg(test)]
        vibe_core::sync::lock(&self.recorded).push(record.clone());
        if let Some(telemetry) = self.telemetry.as_ref() {
            let _ = telemetry.enqueue(record, Some(self.session_id.as_str()));
        }
    }

    pub(super) fn published_config(&mut self) -> Option<Value> {
        let session_id = self.session_id.clone();
        published_config_view(&mut self.service, &session_id)
    }

    pub(super) fn image_model(&self) -> ImageModel<'_> {
        self.image_models.get(&self.model)
    }

    pub(super) fn supports_images(&self) -> bool {
        self.image_model().supports_images
    }
}

#[derive(Debug, Clone)]
pub(super) struct BannerMetrics {
    pub(super) models_count: usize,
    pub(super) skills_count: usize,
    pub(super) mcp_servers_enabled: usize,
    pub(super) mcp_servers_total: usize,
    pub(super) connectors_connected: usize,
    pub(super) connectors_total: usize,
    pub(super) hooks_count: usize,
    pub(super) plan: Option<String>,
}

impl Default for BannerMetrics {
    fn default() -> Self {
        Self {
            models_count: 1,
            skills_count: 0,
            mcp_servers_enabled: 0,
            mcp_servers_total: 0,
            connectors_connected: 0,
            connectors_total: 0,
            hooks_count: 0,
            plan: None,
        }
    }
}

pub(super) fn command_context(runtime: Option<&InteractiveRuntime>) -> CommandContext {
    CommandContext::new(
        runtime.is_some_and(|runtime| runtime.registry_skills_enabled),
        runtime.is_some_and(|runtime| runtime.experimental_harness),
    )
}

pub(super) fn published_experimental_harness(
    service: &mut HeadlessService<LiveTurnDriver>,
    session_id: &str,
) -> bool {
    service
        .public_call("runtime/read", json!({"sessionId": session_id}))
        .ok()
        .and_then(|result| {
            result
                .get("runtime")
                .and_then(|runtime| runtime.get("experimentalHarness"))
                .and_then(Value::as_bool)
        })
        .unwrap_or(false)
}

pub(super) fn registry_skills_enabled(config_view: &Value) -> bool {
    config_view
        .get("experimentalEnableRegistrySkills")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[cfg(test)]
pub(in crate::tui) fn no_credentials() -> vibe_voice::settings::CredentialLookup {
    Arc::new(|_: &str| None)
}

#[cfg(test)]
pub(in crate::tui) fn interactive_test_runtime(session_id: &str) -> InteractiveRuntime {
    interactive_test_runtime_with_server(session_id, vibe_app_server::server::AppServer::default())
}

#[cfg(test)]
pub(in crate::tui) fn interactive_test_runtime_with_server(
    session_id: &str,
    server: vibe_app_server::server::AppServer,
) -> InteractiveRuntime {
    interactive_test_runtime_with_trust(session_id, server, true)
}

#[cfg(test)]
pub(in crate::tui) fn interactive_test_runtime_with_trust(
    session_id: &str,
    server: vibe_app_server::server::AppServer,
    trusted: bool,
) -> InteractiveRuntime {
    use vibe_app_server::client::{LiveDriverConfig, SessionOptions};
    use vibe_core::compaction::manager::CompactionPromptResolution;

    let driver = Arc::new(
        LiveTurnDriver::from_credential(
            LiveDriverConfig {
                provider: vibe_core::provider::config::ProviderConfig::for_style(
                    "mistral",
                    "http://127.0.0.1:1/v1",
                    "TEST_CREDENTIAL",
                )
                .expect("a known style"),
                providers: Vec::new(),
                models: Vec::new(),
                allowed_models: Vec::new(),
                utility_models: Default::default(),
                model: "test-model".to_owned(),
                api: vibe_core::provider::config::ApiSettings::default(),
                system_prompt: "test".to_owned(),
                session_root: None,
                compaction_prompts: CompactionPromptResolution::default(),
                input_price_per_million_micros: 0,
                output_price_per_million_micros: 0,
            },
            "test-credential".to_owned(),
        )
        .expect("test driver"),
    );
    let mut service =
        HeadlessService::new_interactive_shared_with_server(driver, server).expect("test service");
    let session_id = service
        .start_session(&SessionOptions {
            working_directory: "/workspace".to_owned(),
            session_id: Some(session_id.to_owned()),
            add_directories: Vec::new(),
            trusted,
            agent: None,
            tool_filters: Vec::new(),
            enabled_tools: Vec::new(),
            disabled_tools: Vec::new(),
            mcp_servers: Vec::new(),
            model: Some("test-model".to_owned()),
            max_turns: None,
            max_tokens: None,
            max_price_micros: None,
            mode: None,
            thinking: false,
            reasoning_effort: None,
            auto_approve: true,
            headless: false,
            resume: None,
            continue_session: false,
        })
        .expect("session starts");
    InteractiveRuntime {
        experiments: None,
        service,
        workspace: WorkspaceService::default(),
        session_id,
        model: "test-model".to_owned(),
        image_models: {
            let mut models = ImageModels::default();
            models.insert("test-model", true);
            models
        },
        thinking: "off".to_owned(),
        mode: "code".to_owned(),
        agent_name: "default".to_owned(),
        safety: Safety::Neutral,
        banner: BannerMetrics::default(),
        context_tokens: 0,
        context_window: super::DEFAULT_CONTEXT_WINDOW,
        auto_approve: true,
        registry_skills_enabled: false,
        experimental_harness: false,
        plugins_panel: None,
        config_target: None,
        remote_project_overlay: None,
        remote_project_draft: None,
        ui_operation_sender: tokio::sync::mpsc::unbounded_channel().0,
        ui_operation_generation: 0,
        active_ui_operation: None,
        skills: BTreeMap::new(),
        shell: None,
        cloud: CloudWorkflowState::default(),
        pending_switch: None,
        awaiting_model: false,
        telemetry: None,
        session_init_duration_ms: None,
        voice: VoiceManager::production(
            &json!({
                "transcription": {
                    "model": {
                        "name": "test-transcribe-model",
                        "sampleRate": 16_000,
                        "encoding": "pcm_s16le",
                        "targetStreamingDelayMs": 500,
                    },
                    "provider": {"apiBase": "https://provider.invalid", "apiKeyEnvVar": ""},
                },
            }),
            no_credentials(),
            vibe_voice::identity::no_metadata(),
            false,
        ),
        speech: SpeechManager::production(
            &json!({
                "speech": {
                    "model": {
                        "name": "test-speech-model",
                        "voice": "test-voice",
                        "responseFormat": "wav",
                    },
                    "provider": {"apiBase": "https://provider.invalid", "apiKeyEnvVar": ""},
                },
            }),
            no_credentials(),
            vibe_voice::identity::no_metadata(),
        ),
        narration_summary: None,
        audio_session_id: Arc::default(),
        recorded: std::sync::Mutex::default(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    #[tokio::test]
    async fn ui_operations_are_mutually_exclusive_and_session_scoped() {
        let mut runtime = interactive_test_runtime("ui-operation-session");
        let (operation_sender, mut operation_receiver) = tokio::sync::mpsc::unbounded_channel();
        runtime.ui_operation_sender = operation_sender;
        let mut state = TuiState::new("ui-operation-session");
        let rejected_work_ran = Arc::new(AtomicBool::new(false));

        assert!(schedule_ui_call(
            &mut runtime,
            "config/read",
            json!({}),
            UiOperation::Mcp(workflow::McpPendingOperation::CopyUrl),
            &mut state,
        ));
        let rejected_work = Arc::clone(&rejected_work_ran);
        assert!(!schedule_ui_external(
            &mut runtime,
            UiOperation::Mcp(workflow::McpPendingOperation::CopyUrl),
            async move {
                rejected_work.store(true, Ordering::SeqCst);
                Ok(())
            },
            &mut state,
        ));
        assert_eq!(runtime.ui_operation_generation, 1);
        assert!(
            state
                .diagnostics()
                .any(|message| message.contains("already in progress"))
        );

        let completion = tokio::time::timeout(Duration::from_secs(1), operation_receiver.recv())
            .await
            .expect("config read completes")
            .expect("operation channel remains open");
        assert!(completion.result.is_ok(), "sessionId was injected");
        let mut runtime = Some(runtime);
        apply_ui_operation_completion(completion, &mut runtime, &mut state);
        assert_eq!(
            runtime
                .as_ref()
                .expect("runtime remains mounted")
                .active_ui_operation,
            None
        );
        assert!(!rejected_work_ran.load(Ordering::SeqCst));
    }

    #[test]
    fn the_command_context_follows_the_registry_and_harness_gates_and_keeps_teleport_open() {
        use super::super::commands::CommandId;
        let mut runtime = interactive_test_runtime("command-context-session");
        let context = command_context(Some(&runtime));
        assert!(!context.registry_skills_enabled);
        assert!(!context.experimental_harness);
        assert!(!published_experimental_harness(
            &mut runtime.service,
            &runtime.session_id.clone()
        ));
        assert!(!context.is_available(CommandId::Plugins));
        assert!(context.is_available(CommandId::Teleport));
        runtime.registry_skills_enabled = true;
        assert!(command_context(Some(&runtime)).registry_skills_enabled);
        assert!(!command_context(None).registry_skills_enabled);
        runtime.experimental_harness = true;
        let context = command_context(Some(&runtime));
        assert!(context.experimental_harness);
        assert!(context.is_available(CommandId::Plugins));
        assert!(context.is_available(CommandId::ReloadPlugins));
        assert!(!command_context(None).experimental_harness);
    }
}
