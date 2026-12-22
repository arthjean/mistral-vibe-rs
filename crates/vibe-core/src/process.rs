use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream::FuturesUnordered};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{ChildStdin, Command};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::child::{ChildGroup, Leader, Rung, TerminationError};
use crate::pty::{PtySpec, PtyWriter};
use crate::workspace::{GitInspector, GitInspectorFuture, GitState, WorkspaceError};

const DEFAULT_MAX_OUTPUT_BYTES: usize = 1_048_576;
pub(super) const DEFAULT_CLEANUP_GRACE: Duration = Duration::from_secs(2);
pub const DEFAULT_CLIENT_TOOL_TIMEOUT: Duration = Duration::from_secs(30);

mod client;

pub use client::{
    ClientShellRequest, ClientToolCapability, ClientToolIo, ClientToolPort, ClientToolRequest,
    ToolIoError,
};

pub type ToolIoFuture<'a> = Pin<Box<dyn Future<Output = Result<Value, ToolIoError>> + Send + 'a>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessChunk {
    pub cursor: u64,
    pub stream: ProcessStream,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum TerminalState {
    Running,
    Exited {
        code: Option<i32>,
        success: bool,
        #[serde(default, skip)]
        signal: Option<i32>,
    },
    Interrupted {
        code: Option<i32>,
        #[serde(default, skip)]
        signal: Option<i32>,
    },
    Failed {
        message: String,
    },
}

impl TerminalState {
    fn is_terminal(&self) -> bool {
        !matches!(self, Self::Running)
    }
}

#[derive(Debug, Clone)]
pub struct ProcessSpec {
    pub program: PathBuf,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
    pub environment: BTreeMap<String, String>,
    pub unset_environment: Vec<String>,
    pub max_output_bytes: usize,
    pub terminal: bool,
}

impl ProcessSpec {
    #[must_use]
    pub fn new(program: impl Into<PathBuf>, working_directory: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            arguments: Vec::new(),
            working_directory: working_directory.into(),
            environment: BTreeMap::new(),
            unset_environment: Vec::new(),
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
            terminal: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessRead {
    pub terminal_id: String,
    pub chunks: Vec<ProcessChunk>,
    pub state: TerminalState,
    pub backpressure_dropped: bool,
}

struct ManagedProcess {
    id: String,
    child: Mutex<Box<ChildGroup<dyn Leader>>>,
    stdin: Mutex<Option<TerminalInput>>,
    chunks: Mutex<mpsc::UnboundedReceiver<ProcessChunk>>,
    readers: Mutex<Vec<JoinHandle<()>>>,
    state: Mutex<TerminalState>,
    output_dropped: Arc<AtomicBool>,
    backend: Option<&'static str>,
}

enum TerminalInput {
    Piped(ChildStdin),
    Terminal(PtyWriter),
}

#[derive(Clone)]
pub struct TerminalManager {
    processes: Arc<Mutex<BTreeMap<String, Arc<ManagedProcess>>>>,
    next_terminal: Arc<AtomicU64>,
    cleanup_grace: Duration,
}

impl Default for TerminalManager {
    fn default() -> Self {
        Self {
            processes: Arc::new(Mutex::new(BTreeMap::new())),
            next_terminal: Arc::new(AtomicU64::new(1)),
            cleanup_grace: DEFAULT_CLEANUP_GRACE,
        }
    }
}

impl TerminalManager {
    #[must_use]
    pub fn with_cleanup_grace(cleanup_grace: Duration) -> Self {
        Self {
            cleanup_grace,
            ..Self::default()
        }
    }

    pub async fn run(&self, spec: ProcessSpec) -> Result<String, ProcessError> {
        if spec.program.as_os_str().is_empty() {
            return Err(ProcessError::InvalidProgram);
        }
        let (sender, receiver) = mpsc::unbounded_channel();
        let output_dropped = Arc::new(AtomicBool::new(false));
        let sink = OutputSink {
            sender,
            cursor: Arc::new(AtomicU64::new(0)),
            output_bytes: Arc::new(AtomicUsize::new(0)),
            output_dropped: output_dropped.clone(),
            max_output_bytes: spec.max_output_bytes,
        };
        let mut backend = None;
        let started = if spec.terminal {
            let (name, child, streams) = crate::pty::spawn(PtySpec {
                program: &spec.program,
                arguments: &spec.arguments,
                working_directory: &spec.working_directory,
                environment: &spec.environment,
                unset_environment: &spec.unset_environment,
            })
            .map_err(|failures| ProcessError::Terminal {
                program: spec.program.clone(),
                failures: failures
                    .into_iter()
                    .map(|(backend, reason)| format!("{backend}: {reason}"))
                    .collect(),
            })?;
            backend = Some(name);
            let reader = spawn_terminal_reader(streams.reader, sink.clone());
            Some((
                Box::new(child) as Box<ChildGroup<dyn Leader>>,
                Some(TerminalInput::Terminal(streams.writer)),
                vec![reader],
            ))
        } else {
            None
        };
        let (child, stdin, readers) = match started {
            Some(started) => started,
            None => {
                let mut command = Command::new(&spec.program);
                pass_arguments(&mut command, &spec.program, &spec.arguments);
                command
                    .current_dir(&spec.working_directory)
                    .envs(crate::config::inherited_by_children());
                for key in &spec.unset_environment {
                    command.env_remove(key);
                }
                command.envs(&spec.environment);
                let (child, pipes) =
                    ChildGroup::spawn(&mut command).map_err(|source| ProcessError::Spawn {
                        program: spec.program.clone(),
                        source,
                    })?;
                let stdout = pipes.stdout.ok_or(ProcessError::MissingPipe("stdout"))?;
                let stderr = pipes.stderr.ok_or(ProcessError::MissingPipe("stderr"))?;
                let readers = vec![
                    tokio::spawn(read_stream(stdout, ProcessStream::Stdout, sink.clone())),
                    tokio::spawn(read_stream(stderr, ProcessStream::Stderr, sink)),
                ];
                (
                    Box::new(child) as Box<ChildGroup<dyn Leader>>,
                    pipes.stdin.map(TerminalInput::Piped),
                    readers,
                )
            }
        };
        let terminal_sequence = self.next_terminal.fetch_add(1, Ordering::Relaxed);
        let terminal_id = format!("terminal-{terminal_sequence}");
        let process = Arc::new(ManagedProcess {
            id: terminal_id.clone(),
            child: Mutex::new(child),
            stdin: Mutex::new(stdin),
            chunks: Mutex::new(receiver),
            readers: Mutex::new(readers),
            state: Mutex::new(TerminalState::Running),
            output_dropped,
            backend,
        });
        self.processes
            .lock()
            .await
            .insert(terminal_id.clone(), process);
        Ok(terminal_id)
    }

    pub async fn backend(&self, terminal_id: &str) -> Result<Option<&'static str>, ProcessError> {
        self.process(terminal_id)
            .await
            .map(|process| process.backend)
    }

    pub async fn write(&self, terminal_id: &str, bytes: &[u8]) -> Result<(), ProcessError> {
        let process = self.process(terminal_id).await?;
        if process.state.lock().await.is_terminal() {
            return Err(ProcessError::NotRunning(terminal_id.to_owned()));
        }
        let mut stdin = process.stdin.lock().await;
        let input = stdin
            .as_mut()
            .ok_or_else(|| ProcessError::StdinClosed(terminal_id.to_owned()))?;
        match input {
            TerminalInput::Piped(input) => input.write_all(bytes).await,
            TerminalInput::Terminal(writer) => writer.write_all(bytes.to_vec()).await,
        }
        .map_err(|source| ProcessError::Io {
            terminal_id: terminal_id.to_owned(),
            source,
        })
    }

    pub async fn close_stdin(&self, terminal_id: &str) -> Result<(), ProcessError> {
        let process = self.process(terminal_id).await?;
        if let Some(TerminalInput::Terminal(writer)) = process.stdin.lock().await.take() {
            writer.close();
        }
        Ok(())
    }

    pub async fn read(&self, terminal_id: &str) -> Result<ProcessRead, ProcessError> {
        let process = self.process(terminal_id).await?;
        let mut chunks = Vec::new();
        {
            let mut receiver = process.chunks.lock().await;
            while let Ok(chunk) = receiver.try_recv() {
                chunks.push(chunk);
            }
        }
        self.refresh_state(&process).await?;
        Ok(ProcessRead {
            terminal_id: terminal_id.to_owned(),
            chunks,
            state: process.state.lock().await.clone(),
            backpressure_dropped: process.output_dropped.swap(false, Ordering::AcqRel),
        })
    }

    pub async fn wait(&self, terminal_id: &str) -> Result<ProcessRead, ProcessError> {
        let process = self.process(terminal_id).await?;
        loop {
            self.refresh_state(&process).await?;
            if process.state.lock().await.is_terminal() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.join_readers(&process).await;
        self.read(terminal_id).await
    }

    pub async fn list(&self) -> Vec<(String, TerminalState)> {
        let processes = self
            .processes
            .lock()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut output = Vec::with_capacity(processes.len());
        for process in processes {
            let _ = self.refresh_state(&process).await;
            output.push((process.id.clone(), process.state.lock().await.clone()));
        }
        output.sort_by(|left, right| left.0.cmp(&right.0));
        output
    }

    pub async fn interrupt(&self, terminal_id: &str) -> Result<ProcessRead, ProcessError> {
        let process = self.process(terminal_id).await?;
        if process.state.lock().await.is_terminal() {
            return self.read(terminal_id).await;
        }
        self.interrupt_running(&process).await?;
        self.join_readers(&process).await;
        self.read(terminal_id).await
    }

    async fn interrupt_running(&self, process: &ManagedProcess) -> Result<(), ProcessError> {
        let status = process
            .child
            .lock()
            .await
            .shut_down(self.cleanup_grace, Rung::Terminate)
            .await
            .map_err(|error| process.termination_error(error))?;
        process
            .child
            .lock()
            .await
            .reap_group(self.cleanup_grace, true)
            .await
            .map_err(|error| process.termination_error(error))?;
        *process.state.lock().await = TerminalState::Interrupted {
            code: status.code,
            signal: status.signal,
        };
        Ok(())
    }

    pub async fn release(&self, terminal_id: &str) -> Result<(), ProcessError> {
        let process = self.process(terminal_id).await?;
        self.refresh_state(&process).await?;
        if !process.state.lock().await.is_terminal() {
            return Err(ProcessError::NotRunning(terminal_id.to_owned()));
        }
        process
            .child
            .lock()
            .await
            .reap_group(self.cleanup_grace, false)
            .await
            .map_err(|error| process.termination_error(error))?;
        self.join_readers(&process).await;
        self.processes.lock().await.remove(terminal_id);
        Ok(())
    }

    pub async fn cleanup_all(&self) -> Result<Vec<ProcessRead>, ProcessError> {
        let processes = self
            .processes
            .lock()
            .await
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let mut waits = FuturesUnordered::new();
        for process in processes {
            let manager = self.clone();
            waits.push(async move {
                let id = process.id.clone();
                (id, manager.finish_cleanup(process).await)
            });
        }
        let mut output = Vec::new();
        let mut failures = Vec::new();
        while let Some((id, result)) = waits.next().await {
            match result {
                Ok(read) => {
                    self.processes.lock().await.remove(&id);
                    output.push(read);
                }
                Err(error) => failures.push(format!("{id}: {error}")),
            }
        }
        output.sort_by(|left, right| left.terminal_id.cmp(&right.terminal_id));
        failures.sort();
        if failures.is_empty() {
            Ok(output)
        } else {
            Err(ProcessError::CleanupFailures(failures))
        }
    }

    async fn finish_cleanup(
        &self,
        process: Arc<ManagedProcess>,
    ) -> Result<ProcessRead, ProcessError> {
        let was_running = !process.state.lock().await.is_terminal();
        if was_running {
            self.interrupt_running(&process).await?;
        } else {
            process
                .child
                .lock()
                .await
                .reap_group(self.cleanup_grace, false)
                .await
                .map_err(|error| process.termination_error(error))?;
        }
        self.join_readers(&process).await;
        self.read(&process.id).await
    }

    async fn process(&self, terminal_id: &str) -> Result<Arc<ManagedProcess>, ProcessError> {
        self.processes
            .lock()
            .await
            .get(terminal_id)
            .cloned()
            .ok_or_else(|| ProcessError::NotFound(terminal_id.to_owned()))
    }

    async fn refresh_state(&self, process: &ManagedProcess) -> Result<(), ProcessError> {
        if process.state.lock().await.is_terminal() {
            return Ok(());
        }
        let status = process
            .child
            .lock()
            .await
            .try_wait()
            .map_err(|source| ProcessError::Io {
                terminal_id: process.id.clone(),
                source,
            })?;
        if let Some(status) = status {
            *process.state.lock().await = TerminalState::Exited {
                code: status.code,
                success: status.success,
                signal: status.signal,
            };
        }
        Ok(())
    }

    async fn join_readers(&self, process: &ManagedProcess) {
        if process
            .child
            .lock()
            .await
            .close_console(self.cleanup_grace)
            .await
            .is_err()
        {
            process.output_dropped.store(true, Ordering::Release);
        }
        let readers = std::mem::take(&mut *process.readers.lock().await);
        for mut reader in readers {
            if tokio::time::timeout(self.cleanup_grace, &mut reader)
                .await
                .is_err()
            {
                reader.abort();
                let _ = reader.await;
                process.output_dropped.store(true, Ordering::Release);
            }
        }
    }
}

impl ManagedProcess {
    fn termination_error(&self, error: TerminationError) -> ProcessError {
        match error {
            TerminationError::Deadline => ProcessError::CleanupDeadline(self.id.clone()),
            TerminationError::Signal(message) | TerminationError::Wait(message) => {
                ProcessError::Signal {
                    terminal_id: self.id.clone(),
                    message,
                }
            }
            error @ TerminationError::Console(_) => ProcessError::Signal {
                terminal_id: self.id.clone(),
                message: error.to_string(),
            },
        }
    }
}

impl GitInspector for TerminalManager {
    fn inspect<'a>(&'a self, root: &'a std::path::Path) -> GitInspectorFuture<'a> {
        Box::pin(async move {
            let mut spec = ProcessSpec::new("git", root);
            spec.arguments = vec![
                "-C".to_owned(),
                root.to_string_lossy().into_owned(),
                "status".to_owned(),
                "--porcelain=v1".to_owned(),
                "--branch".to_owned(),
            ];
            let terminal_id = self
                .run(spec)
                .await
                .map_err(|error| WorkspaceError::GitInspection(error.to_string()))?;
            let output = self
                .wait(&terminal_id)
                .await
                .map_err(|error| WorkspaceError::GitInspection(error.to_string()))?;
            let _ = self.release(&terminal_id).await;
            let bytes = output
                .chunks
                .iter()
                .filter(|chunk| chunk.stream == ProcessStream::Stdout)
                .flat_map(|chunk| chunk.bytes.iter().copied())
                .collect::<Vec<_>>();
            let text = String::from_utf8(bytes).map_err(|_| {
                WorkspaceError::GitInspection("git status output is not valid UTF-8".to_owned())
            })?;
            Ok(GitState::from_porcelain(&text))
        })
    }
}

fn pass_arguments(command: &mut Command, program: &std::path::Path, arguments: &[String]) {
    #[cfg(windows)]
    if crate::tools::shell::is_cmd(program) {
        command.raw_arg(arguments.join(" "));
        return;
    }
    let _ = program;
    command.args(arguments);
}

#[derive(Clone)]
struct OutputSink {
    sender: mpsc::UnboundedSender<ProcessChunk>,
    cursor: Arc<AtomicU64>,
    output_bytes: Arc<AtomicUsize>,
    output_dropped: Arc<AtomicBool>,
    max_output_bytes: usize,
}

impl OutputSink {
    fn push(&self, stream: ProcessStream, bytes: &[u8]) {
        let read = bytes.len();
        let previous = self.output_bytes.fetch_add(read, Ordering::AcqRel);
        if previous >= self.max_output_bytes {
            self.output_dropped.store(true, Ordering::Release);
            return;
        }
        let accepted = read.min(self.max_output_bytes.saturating_sub(previous));
        if accepted < read {
            self.output_dropped.store(true, Ordering::Release);
        }
        let cursor = self.cursor.fetch_add(1, Ordering::Relaxed);
        if self
            .sender
            .send(ProcessChunk {
                cursor,
                stream,
                bytes: bytes[..accepted].to_vec(),
            })
            .is_err()
        {
            self.output_dropped.store(true, Ordering::Release);
        }
    }
}

fn spawn_terminal_reader(
    mut reader: Box<dyn std::io::Read + Send>,
    sink: OutputSink,
) -> JoinHandle<()> {
    let (finished, wait) = oneshot::channel();
    std::thread::spawn(move || {
        use std::io::Read as _;

        let mut buffer = vec![0_u8; 8_192];
        loop {
            let read = match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            sink.push(ProcessStream::Stdout, &buffer[..read]);
        }
        let _ = finished.send(());
    });
    tokio::spawn(async move {
        let _ = wait.await;
    })
}

async fn read_stream<R>(mut reader: R, stream: ProcessStream, sink: OutputSink)
where
    R: AsyncRead + Unpin,
{
    let mut buffer = vec![0_u8; 8_192];
    loop {
        let read = match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        sink.push(stream, &buffer[..read]);
    }
}

#[derive(Debug, Error)]
pub enum ProcessError {
    #[error("process program is empty")]
    InvalidProgram,
    #[error("failed to spawn `{program}`: {source}")]
    Spawn {
        program: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("no terminal could start `{program}`: {}", failures.join("; "))]
    Terminal {
        program: PathBuf,
        failures: Vec<String>,
    },
    #[error("spawned process has no {0} pipe")]
    MissingPipe(&'static str),
    #[error("terminal `{0}` does not exist")]
    NotFound(String),
    #[error("terminal `{0}` is not running")]
    NotRunning(String),
    #[error("terminal `{0}` stdin is closed")]
    StdinClosed(String),
    #[error("terminal `{terminal_id}` I/O failed: {source}")]
    Io {
        terminal_id: String,
        #[source]
        source: std::io::Error,
    },
    #[error("terminal `{terminal_id}` signal failed: {message}")]
    Signal {
        terminal_id: String,
        message: String,
    },
    #[error("terminal `{0}` has no owned process group")]
    MissingProcessGroup(String),
    #[error("terminal `{0}` exceeded its cleanup deadline and remains running")]
    CleanupDeadline(String),
    #[error("one or more terminals failed cleanup: {0:?}")]
    CleanupFailures(Vec<String>),
}

#[cfg(unix)]
pub fn suspend_current_process() -> Result<(), String> {
    nix::sys::signal::kill(nix::unistd::Pid::this(), nix::sys::signal::Signal::SIGTSTP)
        .map_err(|error| format!("suspend failed: {error}"))
}

#[cfg(not(unix))]
pub fn suspend_current_process() -> Result<(), String> {
    Err("suspend is unsupported on this platform".to_owned())
}

#[cfg(all(test, windows))]
mod conpty_tests;

#[cfg(all(test, unix))]
mod process_tests;
