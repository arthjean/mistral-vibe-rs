use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::json;
use tokio::sync::Mutex;

use crate::policy::{PolicyGuardedTool, ToolGuard};
use crate::process::{
    ClientShellRequest, ClientToolIo, ProcessError, ProcessRead, ProcessSpec, ProcessStream,
    TerminalManager, TerminalState,
};
use crate::shell::ShellConfig;
use crate::sync;
use crate::tools::config::{ShellCommandConfig, ToolConfigResolver};
use crate::tools::document::Document;
use crate::tools::{
    OwnedToolHandlerFuture, RegistrationOutcome, ToolCondition, ToolError, ToolExecutionOutput,
    ToolHandler, ToolInvocation, ToolOutputSink, ToolRegistry,
};

mod decode;
mod host;
mod policy;
mod session;
mod session_info;
mod session_tools;
mod specs;

use decode::{render_stream_bytes, render_stream_chars};
pub use host::{CommandEnvironment, HostShells, ShellRollout, is_cmd};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsShell {
    Bash(std::path::PathBuf),
    Cmd(std::path::PathBuf),
}

#[must_use]
pub fn resolve_windows_shell() -> WindowsShell {
    let directories = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect::<Vec<_>>())
        .unwrap_or_default();
    host::find_git_bash(&directories).map_or_else(
        || WindowsShell::Cmd(host::windows_cmd_path()),
        WindowsShell::Bash,
    )
}
use host::{ShellFamily, family_config, published_family};
use policy::{
    CommandWiring, ShellCallArguments, guarded_command, log_file_requirements, render_seconds,
    stdin_requirements,
};
use session::{
    SessionShell, SessionStatus, guarded_session, kill_managed_session, run_managed_command,
    session_handler,
};
use session_tools::{is_family_session_id, run_log_file, run_output, run_sessions, run_stdin};
use specs::{command_spec, log_file_spec, output_spec, sessions_spec, stdin_spec};

const LOG_DIRECTORY: &str = "shell-tool";
const SESSIONS_DIRECTORY: &str = "sessions";
const PUMP_INTERVAL: Duration = Duration::from_millis(25);
const LEGACY_SELECTION_PRIORITY: i32 = 0;
const MANAGED_SELECTION_PRIORITY: i32 = 10;

pub type HostResolver = Arc<dyn Fn() -> HostShells + Send + Sync>;

type BaseEnvironment = Arc<StdMutex<BTreeMap<String, String>>>;

#[derive(Clone)]
pub struct ShellTools {
    vibe_home: PathBuf,
    host: HostResolver,
    sessions: Arc<StdMutex<BTreeMap<String, Arc<SessionShell>>>>,
    environments: Arc<StdMutex<BTreeMap<String, BaseEnvironment>>>,
}

impl std::fmt::Debug for ShellTools {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ShellTools")
            .field("vibe_home", &self.vibe_home)
            .field("host", &(self.host)())
            .finish_non_exhaustive()
    }
}

impl ShellTools {
    #[must_use]
    pub fn new(vibe_home: impl Into<PathBuf>) -> Self {
        Self::with_host_resolver(vibe_home, Arc::new(HostShells::detect))
    }

    #[must_use]
    pub fn with_host(vibe_home: impl Into<PathBuf>, host: HostShells) -> Self {
        Self::with_host_resolver(vibe_home, Arc::new(move || host.clone()))
    }

    #[must_use]
    pub fn with_host_resolver(vibe_home: impl Into<PathBuf>, host: HostResolver) -> Self {
        Self {
            vibe_home: vibe_home.into(),
            host,
            sessions: Arc::new(StdMutex::new(BTreeMap::new())),
            environments: Arc::new(StdMutex::new(BTreeMap::new())),
        }
    }

    pub fn set_session_environment(&self, session_id: &str, environment: BTreeMap<String, String>) {
        let held = self.base_environment(session_id);
        *sync::lock(&held) = environment;
    }

    fn base_environment(&self, session_id: &str) -> BaseEnvironment {
        sync::lock(&self.environments)
            .entry(session_id.to_owned())
            .or_default()
            .clone()
    }

    pub fn register(
        &self,
        session_id: &str,
        working_directory: &Path,
        registry: &ToolRegistry,
        client_io: Option<ClientToolIo>,
        guard: &ToolGuard,
    ) -> Result<Vec<RegistrationOutcome>, ToolError> {
        let ToolGuard {
            policy,
            approval,
            config,
            scratchpad,
        } = guard;
        let host = (self.host)();
        let rollout = ShellRollout::from_config(config);
        let Some((family, rolled_out)) = published_family(&host, rollout) else {
            return Ok(Vec::new());
        };
        let managed = rolled_out
            && !client_io
                .as_ref()
                .is_some_and(ClientToolIo::supports_terminal);
        let Some(shell_config) = family_config(family, &host) else {
            return Ok(Vec::new());
        };
        let config = config.clone().with_posix_shell(
            family.uses_posix_shell() && shell_config.flavor != crate::shell::ShellFlavor::Cmd,
        );
        let shell = self.session_shell(session_id, family);
        let platform = host.platform;
        let working_directory = working_directory.to_path_buf();
        let condition: Option<ToolCondition> = match family {
            ShellFamily::Bash => None,
            ShellFamily::GitBash | ShellFamily::PowerShell => {
                let resolver = self.host.clone();
                let tool_config = config.clone();
                Some(Arc::new(move || {
                    published_family(&resolver(), ShellRollout::from_config(&tool_config))
                        .is_some_and(|(published, _)| published == family)
                }))
            }
        };
        let publish = |spec, handler| match &condition {
            Some(condition) => registry.register_conditional(spec, handler, condition.clone()),
            None => registry.register(spec, handler),
        };
        let mut outcomes = vec![publish(
            command_spec(family, false),
            guarded_command(CommandWiring {
                family,
                shell: shell.clone(),
                shell_config: shell_config.clone(),
                tool_config: config.clone(),
                working_directory: working_directory.clone(),
                platform,
                policy: policy.clone(),
                approval: approval.clone(),
                managed: false,
                client_io: client_io.clone(),
                scratchpad: scratchpad.clone(),
            }),
        )?];
        if !managed {
            return Ok(outcomes);
        }
        let flavor = shell_config.flavor;
        outcomes.push(publish(
            command_spec(family, true),
            guarded_command(CommandWiring {
                family,
                shell: shell.clone(),
                shell_config,
                tool_config: config.clone(),
                working_directory,
                platform,
                policy: policy.clone(),
                approval: approval.clone(),
                managed: true,
                client_io,
                scratchpad: scratchpad.clone(),
            }),
        )?);
        outcomes.push(publish(
            output_spec(family),
            guarded_session(
                family.tool_name("output"),
                policy,
                approval,
                session_handler(
                    shell.clone(),
                    config.clone(),
                    family.tool_name("output"),
                    run_output,
                ),
            ),
        )?);
        let stdin_shell = shell.clone();
        outcomes.push(publish(
            stdin_spec(family),
            Arc::new(PolicyGuardedTool::new(
                family.tool_name("stdin"),
                policy.clone(),
                approval.clone(),
                Arc::new(move |invocation| {
                    Ok(stdin_requirements(
                        &stdin_shell,
                        flavor,
                        &invocation.arguments,
                    ))
                }),
                session_handler(
                    shell.clone(),
                    config.clone(),
                    family.tool_name("stdin"),
                    run_stdin,
                ),
            )),
        )?);
        outcomes.push(publish(
            sessions_spec(family),
            guarded_session(
                family.tool_name("sessions"),
                policy,
                approval,
                session_handler(
                    shell.clone(),
                    config.clone(),
                    family.tool_name("sessions"),
                    run_sessions,
                ),
            ),
        )?);
        outcomes.push(publish(
            log_file_spec(family),
            Arc::new(PolicyGuardedTool::new(
                family.tool_name("log_file"),
                policy.clone(),
                approval.clone(),
                Arc::new(|invocation| Ok(log_file_requirements(&invocation.arguments))),
                session_handler(
                    shell,
                    config.clone(),
                    family.tool_name("log_file"),
                    run_log_file,
                ),
            )),
        )?);
        Ok(outcomes)
    }

    pub async fn close_session(&self, session_id: &str) -> Result<(), ToolError> {
        let Some(shell) = self.take_session_shell(session_id) else {
            return Ok(());
        };
        let sessions = shell
            .managed
            .lock()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for session in &sessions {
            let _ = kill_managed_session(&shell, session, SessionStatus::Killed).await;
        }
        shell.managed.lock().await.clear();
        shell
            .terminals
            .cleanup_all()
            .await
            .map(drop)
            .map_err(|error| ToolError::Execution(error.to_string()))
    }

    fn session_shell(&self, session_id: &str, family: ShellFamily) -> Arc<SessionShell> {
        sync::lock(&self.sessions)
            .entry(session_id.to_owned())
            .or_insert_with(|| {
                let shell = Arc::new(SessionShell {
                    family,
                    terminals: TerminalManager::default(),
                    managed: Mutex::new(BTreeMap::new()),
                    orphaned: StdMutex::new(BTreeMap::new()),
                    log_root: self.vibe_home.join(LOG_DIRECTORY),
                    base_environment: self.base_environment(session_id),
                });
                shell.load_orphaned_manifests();
                shell
            })
            .clone()
    }

    fn take_session_shell(&self, session_id: &str) -> Option<Arc<SessionShell>> {
        sync::lock(&self.sessions).remove(session_id)
    }
}

struct TerminalGuard {
    terminals: TerminalManager,
    terminal_id: Option<String>,
}

impl TerminalGuard {
    fn new(terminals: TerminalManager, terminal_id: String) -> Self {
        Self {
            terminals,
            terminal_id: Some(terminal_id),
        }
    }

    fn disarm(&mut self) {
        self.terminal_id = None;
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let Some(terminal_id) = self.terminal_id.take() else {
            return;
        };
        let terminals = self.terminals.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = terminals.interrupt(&terminal_id).await;
                let _ = terminals.release(&terminal_id).await;
            });
        }
    }
}

fn command_handler(
    shell: Arc<SessionShell>,
    config: ShellConfig,
    tool_config: ToolConfigResolver,
    tool_name: String,
    working_directory: PathBuf,
    managed: bool,
    client_io: Option<ClientToolIo>,
) -> Arc<dyn ToolHandler> {
    Arc::new(
        move |invocation: &ToolInvocation, output: ToolOutputSink| -> OwnedToolHandlerFuture {
            let shell = shell.clone();
            let config = config.clone();
            let settings: ShellCommandConfig = tool_config.view(&tool_name);
            let working_directory = working_directory.clone();
            let arguments = invocation.arguments.clone();
            let client = client_io.clone();
            let call_id = invocation.call_id.clone();
            Box::pin(async move {
                let call = ShellCallArguments::read(&arguments)?;
                if !managed
                    && shell.family == ShellFamily::Bash
                    && let Some(delegated) = delegated_command(
                        client.as_ref(),
                        &working_directory,
                        &call,
                        &settings,
                        &output,
                        &call_id,
                    )
                    .await?
                {
                    return Ok(delegated);
                }
                if !managed && shell.family != ShellFamily::Bash {
                    return run_windows_fallback(
                        &shell,
                        &config,
                        &working_directory,
                        &call,
                        &settings,
                        client.as_ref(),
                        &call_id,
                    )
                    .await;
                }
                if managed {
                    run_managed_command(
                        &shell,
                        &config,
                        &working_directory,
                        &call,
                        &settings,
                        &output,
                    )
                    .await
                } else {
                    run_legacy_command(&shell, &config, &working_directory, &call, &settings).await
                }
            })
        },
    )
}

async fn delegated_command(
    client: Option<&ClientToolIo>,
    working_directory: &Path,
    call: &ShellCallArguments,
    settings: &ShellCommandConfig,
    output: &ToolOutputSink,
    call_id: &str,
) -> Result<Option<ToolExecutionOutput>, ToolError> {
    let Some(client) = client.filter(|client| client.supports_terminal()) else {
        return Ok(None);
    };
    let command = call.command.clone();
    let timeout = call.legacy_wait(settings);
    let limit = settings
        .max_output_bytes
        .min(output.remaining_bytes().max(1));
    let (stdout, stderr, status) = run_on_client(
        client,
        ClientShellRequest {
            tool_call_id: Some(call_id.to_owned()),
            command: command.clone(),
            args: None,
            env: None,
            cwd: working_directory.to_string_lossy().into_owned(),
            output_byte_limit: u64::try_from(limit).unwrap_or(u64::MAX),
            timeout: Duration::from_secs(timeout),
        },
        &command,
        limit,
    )
    .await?;
    command_output(&command, stdout, stderr, status).map(Some)
}

async fn run_on_client(
    client: &ClientToolIo,
    request: ClientShellRequest,
    command: &str,
    limit: usize,
) -> Result<(String, String, i32), ToolError> {
    let result = client.run_shell(request).await.map_err(|error| {
        ToolError::Execution(format!("the client terminal failed: {error}: `{command}`"))
    })?;
    let cut = |text: String| match text.char_indices().nth(limit) {
        Some((end, _)) => text[..end].to_owned(),
        None => text,
    };
    Ok((cut(result.stdout), cut(result.stderr), result.returncode))
}

async fn run_to_completion(
    shell: &SessionShell,
    spec: ProcessSpec,
    timeout: Duration,
) -> Result<Option<ProcessRead>, ToolError> {
    let terminal_id = shell.terminals.run(spec).await.map_err(process_error)?;
    let mut guard = TerminalGuard::new(shell.terminals.clone(), terminal_id.clone());
    shell
        .terminals
        .close_stdin(&terminal_id)
        .await
        .map_err(process_error)?;
    let Ok(read) = tokio::time::timeout(timeout, shell.terminals.wait(&terminal_id)).await else {
        shell
            .terminals
            .interrupt(&terminal_id)
            .await
            .map_err(process_error)?;
        let _ = shell.terminals.release(&terminal_id).await;
        guard.disarm();
        return Ok(None);
    };
    let read = read.map_err(process_error)?;
    guard.disarm();
    let _ = shell.terminals.release(&terminal_id).await;
    Ok(Some(read))
}

async fn run_legacy_command(
    shell: &SessionShell,
    config: &ShellConfig,
    working_directory: &Path,
    call: &ShellCallArguments,
    settings: &ShellCommandConfig,
) -> Result<ToolExecutionOutput, ToolError> {
    let command = &call.command;
    let timeout = call.legacy_wait(settings);
    let mut config = config.clone();
    if shell.family == ShellFamily::Bash && config.flavor == crate::shell::ShellFlavor::Posix {
        config.executable = host::legacy_posix_shell();
    }
    let limit = settings.max_output_bytes;
    let spec = process_spec(
        shell,
        &config,
        working_directory,
        command,
        &[],
        limit.saturating_mul(4),
        false,
    );
    let Some(read) = run_to_completion(shell, spec, Duration::from_secs(timeout)).await? else {
        return Err(ToolError::Execution(format!(
            "the command timed out after {timeout}s and its process group was terminated: \
             `{command}`"
        )));
    };

    let stdout = render_stream_chars(&read.chunks, ProcessStream::Stdout, limit);
    let stderr = render_stream_chars(&read.chunks, ProcessStream::Stderr, limit);
    let status = exit_status(&read.state);
    command_output(command, stdout, stderr, status)
}

async fn run_windows_fallback(
    shell: &SessionShell,
    config: &ShellConfig,
    working_directory: &Path,
    call: &ShellCallArguments,
    settings: &ShellCommandConfig,
    client: Option<&ClientToolIo>,
    call_id: &str,
) -> Result<ToolExecutionOutput, ToolError> {
    let command = &call.command;
    let timeout = call.wait(settings);
    let cwd = call
        .cwd
        .as_deref()
        .filter(|cwd| !cwd.is_empty())
        .map_or_else(
            || working_directory.to_path_buf(),
            |cwd| crate::platform::resolve_lenient(&working_directory.join(cwd)),
        );
    let resolved = host::resolve_session_shell(
        shell.family,
        config,
        call.shell.as_deref(),
        settings.shell.as_deref(),
    )?;
    let executable = resolved.executable.to_string_lossy().into_owned();
    let limit = settings.max_output_bytes;
    let overrides = &call.environment;
    if let Some(client) = client.filter(|client| client.supports_terminal()) {
        let mut environment = shell
            .family
            .environment(false)
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        environment.extend(overrides.iter().cloned());
        let (stdout, stderr, status) = run_on_client(
            client,
            ClientShellRequest {
                tool_call_id: Some(call_id.to_owned()),
                command: executable.clone(),
                args: Some(
                    resolved
                        .arguments
                        .iter()
                        .cloned()
                        .chain(std::iter::once(command.clone()))
                        .collect(),
                ),
                env: Some(environment.into_iter().collect()),
                cwd: cwd.to_string_lossy().into_owned(),
                output_byte_limit: u64::try_from(limit).unwrap_or(u64::MAX),
                timeout,
            },
            command,
            limit,
        )
        .await?;
        return command_output_with_shell(command, &executable, stdout, stderr, status);
    }
    let spec = process_spec(shell, &resolved, &cwd, command, overrides, limit, false);
    let Some(read) = run_to_completion(shell, spec, timeout).await? else {
        return Err(ToolError::Execution(format!(
            "the command timed out after {}s: `{command}`",
            render_seconds(timeout)
        )));
    };
    let stdout = render_stream_bytes(&read.chunks, ProcessStream::Stdout, limit);
    let stderr = render_stream_bytes(&read.chunks, ProcessStream::Stderr, limit);
    command_output_with_shell(
        command,
        &executable,
        stdout,
        stderr,
        exit_status(&read.state),
    )
}

fn command_output(
    command: &str,
    stdout: String,
    stderr: String,
    status: i32,
) -> Result<ToolExecutionOutput, ToolError> {
    command_output_with_shell(command, "", stdout, stderr, status)
}

fn command_output_with_shell(
    command: &str,
    shell: &str,
    stdout: String,
    stderr: String,
    status: i32,
) -> Result<ToolExecutionOutput, ToolError> {
    if status != 0 {
        return Err(ToolError::Execution(format!(
            "the command failed with exit status {status}: `{command}`\nstderr:\n{stderr}\n\
             stdout:\n{stdout}"
        )));
    }
    Ok(Document::new()
        .field("command", command)
        .field("shell", shell)
        .field("exit_code", status)
        .field("stdout", stdout)
        .field("stderr", stderr)
        .field("returncode", status)
        .into_output(json!({"kind": "shell", "command": command})))
}

fn process_spec(
    shell: &SessionShell,
    config: &ShellConfig,
    working_directory: &Path,
    command: &str,
    overrides: &[(String, String)],
    max_output_bytes: usize,
    managed: bool,
) -> ProcessSpec {
    let mut spec = ProcessSpec::new(&config.executable, working_directory);
    spec.arguments = config
        .arguments
        .iter()
        .cloned()
        .chain(std::iter::once(command.to_owned()))
        .collect();
    spec.max_output_bytes = if managed {
        usize::MAX
    } else {
        max_output_bytes.saturating_mul(2)
    };
    spec.terminal = managed;
    let family = shell.family;
    spec.environment.extend(
        sync::lock(&shell.base_environment)
            .iter()
            .map(|(key, value)| (key.clone(), value.clone())),
    );
    spec.unset_environment = family.unset_environment(managed);
    for (key, value) in family.environment(managed) {
        spec.environment.insert(key, value);
    }
    spec.environment.extend(overrides.iter().cloned());
    spec
}

fn process_error(error: ProcessError) -> ToolError {
    ToolError::Execution(error.to_string())
}

fn exit_status(state: &TerminalState) -> i32 {
    match state {
        TerminalState::Exited { code, signal, .. }
        | TerminalState::Interrupted { code, signal } => {
            code.or_else(|| signal.map(|signal| -signal)).unwrap_or(-1)
        }
        TerminalState::Running => 0,
        TerminalState::Failed { .. } => -1,
    }
}

#[cfg(test)]
mod shell_tests;
