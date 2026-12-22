use std::path::{Path, PathBuf};
use std::sync::Arc;

use vibe_app_server::client::{HeadlessService, TurnDriver};
use vibe_app_server::experiments::SessionExperiments;
use vibe_app_server::projects::ProjectsService;
use vibe_app_server::server::AppServer;
use vibe_app_server::workspace::WorkspaceService;
use vibe_protocol::{
    CallbackKind, ClientCapabilities, ClientEntrypoint, ClientInfo, TerminalEmulator,
};

use vibe_core::telemetry::LaunchContext;

use crate::agent::AcpAgent;
use crate::client_tools::declared_client_tools;
use crate::protocol::{AcpClientInfo, AcpError};
use crate::session::AcpHarness;

const ACP_CLIENT_NAME: &str = "vibe_acp_client";
const ACP_CLIENT_VERSION: &str = "unknown";

fn client_name_and_version(client_info: Option<&AcpClientInfo>) -> (String, String) {
    client_info.map_or_else(
        || (ACP_CLIENT_NAME.to_owned(), ACP_CLIENT_VERSION.to_owned()),
        |info| (info.name.clone(), info.version.clone()),
    )
}

impl<D> AcpAgent<D>
where
    D: TurnDriver,
{
    pub(in crate::agent) fn session_experiments(
        &self,
        service: &HeadlessService<D>,
    ) -> Option<Arc<SessionExperiments>> {
        let experiments = self.experiments.as_ref()?;
        let (client_name, client_version) =
            client_name_and_version(self.lock_state().client_info.as_ref());
        let launch = LaunchContext {
            client_name,
            client_version,
            terminal_emulator: Some("unknown".to_owned()),
            ..experiments.launch.clone()
        };
        experiments.declared_launch.declare(launch.clone());
        Some(Arc::new(
            SessionExperiments::new(
                &service.workspace_service(),
                Arc::clone(&experiments.credentials),
                Some(launch),
                experiments.exposures.clone(),
            )
            .on_harness(self.harness.use_unified)
            .reporting_to(Arc::clone(&self.telemetry)),
        ))
    }

    pub(in crate::agent) fn adopt(
        service: HeadlessService<D>,
        session_id: &str,
        experiments: Option<Arc<SessionExperiments>>,
    ) -> Result<AcpHarness<D>, AcpError> {
        let harness = AcpHarness::adopt(service, session_id)?;
        Ok(match experiments {
            Some(experiments) => harness.resolving_experiments(experiments),
            None => harness,
        })
    }

    pub(in crate::agent) fn new_service(
        &self,
        working_directory: &str,
        additional_directories: &[String],
    ) -> Result<HeadlessService<D>, AcpError> {
        let (capabilities, client_info) = {
            let state = self.lock_state();
            (state.capabilities(), state.client_info.clone())
        };
        let (name, version) = client_name_and_version(client_info.as_ref());
        let mut server = AppServer::default()
            .using_client_telemetry(Arc::clone(&self.telemetry))
            .using_harness_selection(self.harness);
        if let Some(projects) = self.shared_projects_service() {
            server = server.using_projects_service(projects);
        }
        if let Some(session_root) = &self.session_root {
            let workspace = WorkspaceService::for_runtime_session_root(
                session_root,
                Path::new(working_directory),
            )
            .with_allowed_roots(additional_directories.iter().map(PathBuf::from).collect());
            workspace
                .migrate_configuration()
                .map_err(|error| AcpError::Configuration(error.to_string()))?;
            server = server.using_workspace_service(workspace);
        }
        Ok(
            HeadlessService::new_interactive_shared_with_server_and_client(
                self.driver.clone(),
                server,
                ClientInfo {
                    name,
                    version,
                    title: client_info.and_then(|info| info.title),
                    entrypoint: ClientEntrypoint::Acp,
                    terminal_emulator: TerminalEmulator::Unknown,
                },
                ClientCapabilities {
                    callback_kinds: std::iter::once(CallbackKind::Approval)
                        .chain(
                            capabilities
                                .elicitation_form
                                .then_some(CallbackKind::UserInput),
                        )
                        .collect(),
                    client_tools: declared_client_tools(&capabilities),
                    disabled_notifications: Vec::new(),
                },
            )?,
        )
    }

    pub(crate) fn with_probe<T>(
        &self,
        working_directory: &str,
        additional_directories: &[String],
        work: impl FnOnce(&mut HeadlessService<D>) -> Result<T, AcpError>,
    ) -> Result<T, AcpError> {
        let mut probe = self.new_service(working_directory, additional_directories)?;
        let result = work(&mut probe);
        let stopped = probe.shutdown();
        result.and_then(|value| stopped.map(|()| value).map_err(AcpError::from))
    }

    fn shared_projects_service(&self) -> Option<ProjectsService> {
        self.shared_projects.then(|| {
            vibe_core::sync::lock(&self.projects)
                .get_or_insert_with(ProjectsService::default)
                .clone()
        })
    }
}
