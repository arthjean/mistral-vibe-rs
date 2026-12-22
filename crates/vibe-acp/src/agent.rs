pub(crate) mod extensions;
pub(crate) mod services;
pub(crate) mod sessions;
pub(crate) mod state;
pub(crate) mod surface;
pub(crate) mod telemetry;
pub(crate) mod turn;
pub mod voice;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Value, json};
use vibe_app_server::client::TurnDriver;
use vibe_app_server::experiments::Credentials;
use vibe_app_server::harness::HarnessSelection;
use vibe_app_server::projects::ProjectsService;
use vibe_core::telemetry::{
    ClientTelemetry, ExperimentExposures, LaunchContext, NoClientTelemetry,
};

use crate::agent::state::AgentState;
use crate::auth::{
    AcpAuthEnvironment, AuthController, ProductionAuthEnvironment, default_vibe_home,
    terminal_method,
};
use crate::client_tools::{AcpClientPort, DEFAULT_CLIENT_TOOL_TIMEOUT};
use crate::protocol::{
    ACP_PROTOCOL_VERSION, AcpAgentCapabilities, AcpError, AcpImplementation, AcpInitializeRequest,
    AcpInitializeResponse, AcpPromptCapabilities,
};
use crate::session::AcpHarness;

pub struct AcpAgent<D>
where
    D: TurnDriver,
{
    pub(in crate::agent) driver: Arc<D>,
    state: Mutex<AgentState<D>>,
    pub(crate) client: Option<Arc<dyn AcpClientPort>>,
    pub(crate) client_tool_timeout: Duration,
    pub(in crate::agent) session_root: Option<PathBuf>,
    pub(crate) auth: AuthController,
    pub(in crate::agent) credential_environment: String,
    pub(in crate::agent) shared_projects: bool,
    pub(in crate::agent) projects: Mutex<Option<ProjectsService>>,
    pub(in crate::agent) telemetry: Arc<dyn ClientTelemetry>,
    pub(in crate::agent) experiments: Option<AcpExperiments>,
    pub(in crate::agent) harness: HarnessSelection,
    pub(in crate::agent) voice: voice::VoiceController,
}

#[derive(Clone)]
pub struct AcpExperiments {
    pub exposures: ExperimentExposures,
    pub credentials: Credentials,
    pub launch: LaunchContext,
    pub declared_launch: vibe_core::telemetry::DeclaredLaunch,
    pub session_resets: vibe_core::telemetry::SessionResets,
}

impl<D> AcpAgent<D>
where
    D: TurnDriver,
{
    pub fn new(driver: D) -> Result<Self, AcpError> {
        Ok(Self {
            driver: Arc::new(driver),
            state: Mutex::new(AgentState::new()),
            client: None,
            client_tool_timeout: DEFAULT_CLIENT_TOOL_TIMEOUT,
            session_root: None,
            auth: AuthController::new(Arc::new(
                ProductionAuthEnvironment::new(default_vibe_home()),
            )),
            credential_environment: "MISTRAL_API_KEY".to_owned(),
            shared_projects: false,
            projects: Mutex::new(None),
            telemetry: Arc::new(NoClientTelemetry),
            experiments: None,
            harness: HarnessSelection::default(),
            voice: voice::VoiceController::new(voice::VoiceBackends::production(
                &default_vibe_home(),
            )),
        })
    }

    #[must_use]
    pub fn with_voice_backends(mut self, backends: voice::VoiceBackends) -> Self {
        self.voice = voice::VoiceController::new(backends);
        self
    }

    #[must_use]
    pub fn with_client_telemetry(mut self, telemetry: Arc<dyn ClientTelemetry>) -> Self {
        self.telemetry = telemetry;
        self
    }

    #[must_use]
    pub fn with_experiments(mut self, experiments: AcpExperiments) -> Self {
        self.experiments = Some(experiments);
        self
    }

    #[must_use]
    pub fn with_client_port(mut self, client: Arc<dyn AcpClientPort>, timeout: Duration) -> Self {
        self.client = Some(client);
        self.client_tool_timeout = timeout;
        self
    }

    #[must_use]
    pub fn with_session_root(mut self, session_root: impl Into<PathBuf>) -> Self {
        self.session_root = Some(session_root.into());
        self
    }

    #[must_use]
    pub fn with_auth_environment(mut self, environment: Arc<dyn AcpAuthEnvironment>) -> Self {
        self.auth = AuthController::new(environment);
        self
    }

    #[must_use]
    pub fn with_credential_environment(
        mut self,
        credential_environment: impl Into<String>,
    ) -> Self {
        self.credential_environment = credential_environment.into();
        self
    }

    #[must_use]
    pub fn with_harness_selection(mut self, harness: HarnessSelection) -> Self {
        self.harness = harness;
        self
    }

    #[must_use]
    pub fn with_shared_projects(mut self) -> Self {
        self.shared_projects = true;
        self
    }

    #[must_use]
    pub fn with_projects_service(mut self, service: ProjectsService) -> Self {
        self.shared_projects = true;
        self.projects = Mutex::new(Some(service));
        self
    }

    pub fn initialize_with(
        &self,
        request: AcpInitializeRequest,
    ) -> Result<AcpInitializeResponse, AcpError> {
        let auth_methods = self.advertised_auth_methods(&request)?;
        {
            let mut state = self.lock_state();
            state.client_capabilities = request.client_capabilities;
            state.client_info = request.client_info;
        }
        Ok(AcpInitializeResponse {
            protocol_version: ACP_PROTOCOL_VERSION,
            agent_capabilities: AcpAgentCapabilities {
                load_session: true,
                prompt_capabilities: AcpPromptCapabilities {
                    audio: false,
                    embedded_context: true,
                    image: true,
                },
                session_capabilities: json!({
                    "close": {},
                    "list": {},
                    "fork": {},
                }),
            },
            auth_methods,
            agent_info: AcpImplementation {
                name: "@mistralai/mistral-vibe".to_owned(),
                title: "Mistral Vibe".to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        })
    }

    fn advertised_auth_methods(
        &self,
        request: &AcpInitializeRequest,
    ) -> Result<Vec<Value>, AcpError> {
        let capability = |name: &str| {
            request
                .client_capabilities
                .as_ref()
                .and_then(|capabilities| capabilities.meta.as_ref())
                .and_then(|meta| meta.get(name))
                == Some(&Value::Bool(true))
        };
        let mut auth_methods = self
            .auth
            .browser_methods(capability("browser-auth-delegated"));
        if capability("terminal-auth") {
            auth_methods.push(terminal_method());
        }
        let jetbrains = request
            .client_info
            .as_ref()
            .is_some_and(|info| info.name.starts_with("JetBrains."));
        if jetbrains && self.auth.status()?.can_use_active_provider {
            auth_methods.clear();
        }
        Ok(auth_methods)
    }

    pub async fn authenticate(
        &self,
        method_id: &str,
        arguments: &Value,
    ) -> Result<Value, AcpError> {
        self.auth.authenticate(method_id, arguments).await
    }

    pub(crate) async fn call_client(&self, method: &str, params: Value) -> Result<Value, AcpError> {
        let client = self.client.as_ref().ok_or_else(|| {
            AcpError::Internal(format!("no client is connected to answer `{method}`"))
        })?;
        client
            .request(method, params)
            .await
            .map_err(AcpError::ClientTool)
    }

    pub(crate) fn session_harness(&self, session_id: &str) -> Result<Arc<AcpHarness<D>>, AcpError> {
        self.find_live_session(session_id)
            .ok_or_else(|| AcpError::SessionNotFound(session_id.to_owned()))
    }

    pub(crate) fn find_live_session(&self, session_id: &str) -> Option<Arc<AcpHarness<D>>> {
        self.lock_state().sessions.get(session_id).cloned()
    }

    pub(crate) fn lock_state(&self) -> MutexGuard<'_, AgentState<D>> {
        vibe_core::sync::lock(&self.state)
    }
}
