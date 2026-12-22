use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::policy::{ApprovalAgent, PermissionContext, PermissionStore, PolicyGuardedTool};
use crate::process::{ProcessChunk, TerminalManager, TerminalState};
use crate::pycompat::{self, Dumps};
use crate::shell::ShellConfig;
use crate::sync;
use crate::time::UtcTimestamp;
use crate::tools::config::{
    ShellCommandConfig, ShellInlineConfig, ShellOutputConfig, ToolConfigResolver,
};
use crate::tools::{
    OwnedToolHandlerFuture, ToolError, ToolExecutionOutput, ToolHandler, ToolInvocation,
    ToolOutputSink,
};

use super::decode::read_file_window;
use super::host::{ShellFamily, resolve_session_shell};
use super::policy::{ShellCallArguments, render_seconds};
use super::session_info::{SessionHandle, SessionInfo, SessionWindow};
use super::{
    PUMP_INTERVAL, SESSIONS_DIRECTORY, exit_status, is_family_session_id, process_error,
    process_spec,
};

pub(super) struct SessionShell {
    pub(super) family: ShellFamily,
    pub(super) terminals: TerminalManager,
    pub(super) managed: Mutex<BTreeMap<String, Arc<ManagedSession>>>,
    pub(super) orphaned: StdMutex<BTreeMap<String, Value>>,
    pub(super) log_root: PathBuf,
    pub(super) base_environment: Arc<StdMutex<BTreeMap<String, String>>>,
}

impl SessionShell {
    pub(super) fn sessions_directory(&self) -> PathBuf {
        self.log_root.join(SESSIONS_DIRECTORY)
    }

    pub(super) fn load_orphaned_manifests(&self) {
        let directory = self.sessions_directory();
        let Ok(entries) = std::fs::read_dir(&directory) else {
            return;
        };
        let mut orphaned = BTreeMap::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|extension| extension.to_str()) != Some("json") {
                continue;
            }
            let Some(mut metadata) = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .filter(Value::is_object)
            else {
                continue;
            };
            let Some(id) = metadata
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|id| is_family_session_id(self.family, id))
                .map(str::to_owned)
            else {
                continue;
            };
            if metadata.get("status").and_then(Value::as_str)
                == Some(SessionStatus::Running.as_str())
            {
                metadata["status"] = Value::String(SessionStatus::Orphaned.as_str().to_owned());
                metadata["updated_at"] = Value::String(now_iso());
                if let Err(error) = write_manifest(&path, &metadata) {
                    metadata["reader_error"] = Value::String(error);
                }
            }
            orphaned.insert(id, metadata);
        }
        *sync::lock(&self.orphaned) = orphaned;
    }

    pub(super) fn orphan(&self, session_id: &str) -> Option<Value> {
        sync::lock(&self.orphaned).get(session_id).cloned()
    }

    pub(super) fn orphans(&self) -> Vec<(String, Value)> {
        sync::lock(&self.orphaned)
            .iter()
            .map(|(id, manifest)| (id.clone(), manifest.clone()))
            .collect()
    }

    pub(super) fn forget_orphan(&self, session_id: &str) {
        sync::lock(&self.orphaned).remove(session_id);
    }
}

pub(super) const DROPPED_OUTPUT: &str = "output was dropped while the session outran its buffer";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SessionStatus {
    Running,
    Completed,
    Killed,
    TimedOut,
    Orphaned,
}

impl SessionStatus {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Killed => "killed",
            Self::TimedOut => "timed_out",
            Self::Orphaned => "orphaned",
        }
    }
}

#[derive(Debug)]
pub(super) struct SessionState {
    status: SessionStatus,
    exit_code: Option<i32>,
    backpressure_dropped: bool,
    updated_at: String,
}

pub(super) struct ManagedSession {
    pub(super) id: String,
    pub(super) terminal_id: String,
    pub(super) command: String,
    working_directory: String,
    shell: String,
    pub(super) log_path: PathBuf,
    pub(super) manifest_path: PathBuf,
    created_at: String,
    pty_backend: Option<&'static str>,
    reader_error: Option<String>,
    state: StdMutex<SessionState>,
}

impl ManagedSession {
    pub(super) fn snapshot(&self) -> (SessionStatus, Option<i32>, bool) {
        let state = sync::lock(&self.state);
        (state.status, state.exit_code, state.backpressure_dropped)
    }

    pub(super) fn info(&self) -> SessionInfo {
        self.info_of(&sync::lock(&self.state))
    }

    fn info_of(&self, state: &SessionState) -> SessionInfo {
        let (status, exit_code, dropped, updated_at) = (
            state.status,
            state.exit_code,
            state.backpressure_dropped,
            state.updated_at.clone(),
        );
        let reader_error = self
            .reader_error
            .clone()
            .or_else(|| dropped.then(|| DROPPED_OUTPUT.to_owned()));
        SessionInfo {
            session_id: self.id.clone(),
            command: self.command.clone(),
            cwd: self.working_directory.clone(),
            shell: self.shell.clone(),
            pty_backend: self.pty_backend.map(str::to_owned),
            status,
            exit_code: exit_code.map(i64::from),
            output_path: self.log_path.to_string_lossy().into_owned(),
            created_at: self.created_at.clone(),
            updated_at,
            reader_error,
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.snapshot().0 == SessionStatus::Running
    }

    fn mark(&self, status: SessionStatus) {
        let mut state = sync::lock(&self.state);
        state.status = status;
        state.updated_at = now_iso();
    }

    fn record_exit(&self, exit_code: Option<i32>) {
        let mut state = sync::lock(&self.state);
        if state.exit_code.is_none() {
            state.exit_code = exit_code;
        }
    }

    pub(super) fn settle(&self, status: SessionStatus, exit_code: Option<i32>) {
        let mut state = sync::lock(&self.state);
        state.status = status;
        state.exit_code = exit_code;
        state.updated_at = now_iso();
        let _ = write_manifest(&self.manifest_path, &self.info_of(&state).typed());
    }

    pub(super) fn save_manifest(&self) {
        let _ = write_manifest(&self.manifest_path, &self.info().typed());
    }
}

fn write_manifest(path: &Path, metadata: &Value) -> Result<(), String> {
    let rendered = pycompat::dumps(
        metadata,
        Dumps {
            sort_keys: true,
            indent: Some(2),
            ..Dumps::DEFAULT
        },
    );
    std::fs::write(path, rendered).map_err(|error| error.to_string())
}

pub(super) fn now_iso() -> String {
    UtcTimestamp::now().to_iso8601()
}

pub(super) async fn run_managed_command(
    shell: &Arc<SessionShell>,
    config: &ShellConfig,
    working_directory: &Path,
    call: &ShellCallArguments,
    settings: &ShellCommandConfig,
    output: &ToolOutputSink,
) -> Result<ToolExecutionOutput, ToolError> {
    let command = &call.command;
    let requested_directory = call
        .cwd
        .as_ref()
        .map_or_else(|| working_directory.to_path_buf(), PathBuf::from);
    let config = resolve_session_shell(
        shell.family,
        config,
        call.shell.as_deref(),
        settings.shell.as_deref(),
    )?;
    let session = start_managed_session(
        shell,
        &config,
        &requested_directory,
        command,
        &call.environment,
        settings.max_output_bytes,
    )
    .await?;
    let limit = settings.max_output_bytes;
    let handle = SessionHandle::Live(session.clone());
    if call.background {
        let window = SessionWindow::read(&handle, 0, limit)?;
        return Ok(window.command_document(true).into_output(window.display()));
    }
    let hard_timeout = call.is_hard_timeout();
    let timeout = call.wait(settings);
    let deadline = Instant::now() + timeout;
    let mut abort = AbortKill::new(shell.clone(), session.clone());
    let mut stream = ForegroundStream::new(limit);
    while session.is_running() && Instant::now() < deadline {
        tokio::time::sleep(PUMP_INTERVAL).await;
        stream.pump(&session, output);
    }
    stream.pump(&session, output);
    if session.is_running() {
        if !hard_timeout {
            abort.disarm();
            let window = SessionWindow::read(&handle, 0, limit)?;
            return Ok(window.command_document(true).into_output(window.display()));
        }
        kill_managed_session(shell, &session, SessionStatus::TimedOut).await?;
        abort.disarm();
        stream.pump(&session, output);
        let window = SessionWindow::read(&handle, 0, limit)?;
        return Err(ToolError::Execution(format!(
            "the command timed out after {}s and its process group was terminated: \
             `{command}`\nsession_id: {}\noutput:\n{}",
            render_seconds(timeout),
            session.id,
            window.command_document(false).model_text()
        )));
    }
    abort.disarm();
    let window = SessionWindow::read(&handle, 0, limit)?;
    let document = window.command_document(false);
    let code = window.returncode();
    let status = window.info.status;
    if status != SessionStatus::Completed || code != 0 {
        return Err(ToolError::Execution(format!(
            "the command failed with exit status {code}: `{command}`\nsession_id: {}\nstatus: \
             {}\noutput:\n{}",
            session.id,
            status.as_str(),
            document.model_text()
        )));
    }
    Ok(document.into_output(window.display()))
}

struct ForegroundStream {
    cursor: u64,
    budget: usize,
    limit: usize,
}

impl ForegroundStream {
    fn new(limit: usize) -> Self {
        Self {
            cursor: 0,
            budget: limit,
            limit,
        }
    }

    fn pump(&mut self, session: &ManagedSession, output: &ToolOutputSink) {
        let Ok((text, next_cursor, _)) = read_file_window(
            &session.log_path,
            self.cursor,
            self.limit,
            session.is_running(),
        ) else {
            return;
        };
        self.cursor = next_cursor;
        let budget = self.budget.min(output.remaining_bytes());
        if budget == 0 || text.is_empty() {
            return;
        }
        let message = clip_to_bytes(&text, budget);
        if message.is_empty() {
            return;
        }
        self.budget = self.budget.saturating_sub(message.len());
        let _ = output.emit(message);
    }
}

fn clip_to_bytes(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

struct AbortKill {
    shell: Arc<SessionShell>,
    session: Option<Arc<ManagedSession>>,
}

impl AbortKill {
    fn new(shell: Arc<SessionShell>, session: Arc<ManagedSession>) -> Self {
        Self {
            shell,
            session: Some(session),
        }
    }

    fn disarm(&mut self) {
        self.session = None;
    }
}

impl Drop for AbortKill {
    fn drop(&mut self) {
        let Some(session) = self.session.take() else {
            return;
        };
        if !session.is_running() {
            return;
        }
        let shell = self.shell.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = kill_managed_session(&shell, &session, SessionStatus::Killed).await;
            });
        }
    }
}

pub(super) async fn start_managed_session(
    shell: &SessionShell,
    config: &ShellConfig,
    working_directory: &Path,
    command: &str,
    environment: &[(String, String)],
    max_output_bytes: usize,
) -> Result<Arc<ManagedSession>, ToolError> {
    if !working_directory.is_dir() {
        return Err(ToolError::Execution(format!(
            "`{}` is not a directory",
            working_directory.display()
        )));
    }
    let sessions_directory = shell.sessions_directory();
    std::fs::create_dir_all(&sessions_directory).map_err(|error| {
        ToolError::Execution(format!(
            "the session log directory `{}` cannot be created: {error}",
            sessions_directory.display()
        ))
    })?;
    let id = new_session_id(shell.family);
    let log_path = sessions_directory.join(format!("{id}.log"));
    let manifest_path = sessions_directory.join(format!("{id}.json"));
    std::fs::write(&log_path, b"").map_err(|error| {
        ToolError::Execution(format!(
            "the session log `{}` cannot be created: {error}",
            log_path.display()
        ))
    })?;
    let terminal_id = shell
        .terminals
        .run(process_spec(
            shell,
            config,
            working_directory,
            command,
            environment,
            max_output_bytes,
            true,
        ))
        .await
        .map_err(process_error)?;
    let backend = shell
        .terminals
        .backend(&terminal_id)
        .await
        .map_err(process_error)?;
    let created_at = now_iso();
    let session = Arc::new(ManagedSession {
        id,
        terminal_id,
        command: command.to_owned(),
        working_directory: working_directory.to_string_lossy().into_owned(),
        shell: config.executable.to_string_lossy().into_owned(),
        log_path,
        manifest_path,
        created_at: created_at.clone(),
        pty_backend: backend,
        reader_error: None,
        state: StdMutex::new(SessionState {
            status: SessionStatus::Running,
            exit_code: None,
            backpressure_dropped: false,
            updated_at: created_at,
        }),
    });
    session.save_manifest();
    shell.forget_orphan(&session.id);
    shell
        .managed
        .lock()
        .await
        .insert(session.id.clone(), session.clone());
    spawn_pump(shell.terminals.clone(), session.clone());
    Ok(session)
}

pub(super) fn spawn_pump(terminals: TerminalManager, session: Arc<ManagedSession>) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    tokio::spawn(async move {
        loop {
            let Ok(read) = terminals.read(&session.terminal_id).await else {
                if session.is_running() {
                    session.settle(SessionStatus::Killed, None);
                }
                return;
            };
            append_chunks(&session, &read.chunks, read.backpressure_dropped);
            if !matches!(read.state, TerminalState::Running) {
                if let Ok(final_read) = terminals.wait(&session.terminal_id).await {
                    append_chunks(
                        &session,
                        &final_read.chunks,
                        final_read.backpressure_dropped,
                    );
                    let code = Some(exit_status(&final_read.state));
                    if session.is_running() {
                        session.settle(SessionStatus::Completed, code);
                    } else {
                        session.record_exit(code);
                    }
                }
                let _ = terminals.release(&session.terminal_id).await;
                return;
            }
            tokio::time::sleep(PUMP_INTERVAL).await;
        }
    });
}

pub(super) fn append_chunks(session: &ManagedSession, chunks: &[ProcessChunk], dropped: bool) {
    if dropped {
        sync::lock(&session.state).backpressure_dropped = true;
    }
    if chunks.is_empty() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .append(true)
        .open(&session.log_path)
    else {
        return;
    };
    let mut ordered = chunks.iter().collect::<Vec<_>>();
    ordered.sort_by_key(|chunk| chunk.cursor);
    for chunk in ordered {
        let _ = file.write_all(&chunk.bytes);
    }
}

pub(super) fn new_session_id(family: ShellFamily) -> String {
    let now = UtcTimestamp::now();
    format!(
        "{}_{}_{}",
        family.name(),
        compact_stamp(now),
        crate::session_id::random_hex::<4>()
    )
}

fn compact_stamp(instant: UtcTimestamp) -> String {
    let iso = instant.to_iso8601();
    let slice = |range: std::ops::Range<usize>| iso.get(range).unwrap_or_default();
    format!(
        "{}{}{}_{}{}{}",
        slice(0..4),
        slice(5..7),
        slice(8..10),
        slice(11..13),
        slice(14..16),
        slice(17..19)
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct SessionLimits {
    pub(super) max_inline_bytes: usize,
    pub(super) max_poll_seconds: f64,
}

impl SessionLimits {
    pub(super) fn resolve(config: &ToolConfigResolver, tool: &str) -> Self {
        let inline: ShellInlineConfig = config.view(tool);
        let polling: ShellOutputConfig = config.view(tool);
        Self {
            max_inline_bytes: inline.max_inline_bytes,
            max_poll_seconds: polling.max_poll_seconds,
        }
    }
}

pub(super) fn session_handler<F, Fut>(
    shell: Arc<SessionShell>,
    config: ToolConfigResolver,
    tool: String,
    run: F,
) -> Arc<dyn ToolHandler>
where
    F: Fn(Arc<SessionShell>, Value, ToolOutputSink, SessionLimits) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<ToolExecutionOutput, ToolError>> + Send + 'static,
{
    Arc::new(
        move |invocation: &ToolInvocation, output: ToolOutputSink| -> OwnedToolHandlerFuture {
            let limits = SessionLimits::resolve(&config, &tool);
            let future = run(shell.clone(), invocation.arguments.clone(), output, limits);
            Box::pin(future)
        },
    )
}

pub(super) fn guarded_session(
    tool: String,
    policy: &PermissionStore,
    approval: &Arc<dyn ApprovalAgent>,
    inner: Arc<dyn ToolHandler>,
) -> Arc<dyn ToolHandler> {
    Arc::new(PolicyGuardedTool::new(
        tool,
        policy.clone(),
        approval.clone(),
        Arc::new(|_invocation| Ok(PermissionContext::deferred())),
        inner,
    ))
}

pub(super) async fn kill_managed_session(
    shell: &SessionShell,
    session: &ManagedSession,
    status: SessionStatus,
) -> Result<(), ToolError> {
    if !session.is_running() {
        return Ok(());
    }
    session.mark(status);
    let read = shell.terminals.interrupt(&session.terminal_id).await;
    let exit_code = match read {
        Ok(read) => {
            append_chunks(session, &read.chunks, read.backpressure_dropped);
            Some(exit_status(&read.state))
        }
        Err(_) => session.snapshot().1,
    };
    let _ = shell.terminals.release(&session.terminal_id).await;
    session.settle(status, exit_code);
    Ok(())
}
