use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex as StdMutex};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

use crate::child::{
    ChildExit, ChildGroup, GROUP_POLL_INTERVAL, Leader, LeaderFuture, TerminationError,
};
use crate::sync::lock;

mod console;
#[cfg(test)]
mod pty_tests;

pub use console::pseudoconsole_streams;

pub(crate) const POSIX_BACKENDS: &[&str] = &["posix"];
pub(crate) const WINDOWS_BACKENDS: &[&str] = &["ConPTY"];

pub(crate) const PTY_BACKENDS: &[&str] = if cfg!(windows) {
    WINDOWS_BACKENDS
} else {
    POSIX_BACKENDS
};

const DEFAULT_COLUMNS: u16 = 120;
const DEFAULT_ROWS: u16 = 40;

pub(crate) struct PtySpec<'a> {
    pub(crate) program: &'a Path,
    pub(crate) arguments: &'a [String],
    pub(crate) working_directory: &'a Path,
    pub(crate) environment: &'a BTreeMap<String, String>,
    pub(crate) unset_environment: &'a [String],
}

pub(crate) struct PtyStreams {
    pub(crate) reader: Box<dyn std::io::Read + Send>,
    pub(crate) writer: PtyWriter,
}

pub(crate) type PtyTerminal = ChildGroup<PtyChild>;

pub(crate) struct PtyChild {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    #[cfg_attr(
        not(windows),
        expect(
            dead_code,
            reason = "only a pseudoconsole is closed before the terminal drops"
        )
    )]
    master: Option<Box<dyn Send>>,
    exit: Option<ChildExit>,
}

#[derive(Clone)]
pub(crate) struct PtyWriter {
    inner: Arc<StdMutex<Option<Box<dyn Write + Send>>>>,
}

impl PtyWriter {
    fn new(writer: Box<dyn Write + Send>) -> Self {
        Self {
            inner: Arc::new(StdMutex::new(Some(writer))),
        }
    }

    pub(crate) async fn write_all(&self, bytes: Vec<u8>) -> std::io::Result<()> {
        let inner = self.inner.clone();
        let written = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
            let mut guard = lock(&inner);
            let writer = guard
                .as_mut()
                .ok_or_else(|| std::io::Error::other("the terminal writer is closed"))?;
            writer.write_all(&bytes)?;
            writer.flush()
        })
        .await;
        match written {
            Ok(result) => result,
            Err(error) => Err(std::io::Error::other(error.to_string())),
        }
    }

    pub(crate) fn close(&self) {
        lock(&self.inner).take();
    }
}

pub(crate) type StartedTerminal = (&'static str, PtyTerminal, PtyStreams);

pub(crate) type PtyFailure = (&'static str, String);

pub(crate) fn spawn(spec: PtySpec<'_>) -> Result<StartedTerminal, Vec<PtyFailure>> {
    let mut failures = Vec::new();
    for backend in PTY_BACKENDS {
        match open(&spec) {
            Ok((terminal, streams)) => return Ok((*backend, terminal, streams)),
            Err(reason) => failures.push((*backend, reason)),
        }
    }
    Err(failures)
}

fn open(spec: &PtySpec<'_>) -> Result<(PtyTerminal, PtyStreams), String> {
    let size = PtySize {
        rows: dimension(spec.environment, "LINES", DEFAULT_ROWS),
        cols: dimension(spec.environment, "COLUMNS", DEFAULT_COLUMNS),
        pixel_width: 0,
        pixel_height: 0,
    };
    let pair = native_pty_system()
        .openpty(size)
        .map_err(|error| format!("no terminal could be opened: {error}"))?;
    let mut builder = CommandBuilder::new(spec.program);
    for argument in spec.arguments {
        builder.arg(argument);
    }
    builder.cwd(spec.working_directory);
    if cfg!(windows) {
        builder.env_clear();
        for (key, value) in std::env::vars_os() {
            builder.env(key, value);
        }
    }
    for (key, value) in crate::config::inherited_by_children() {
        builder.env(key, value);
    }
    for key in spec.unset_environment {
        builder.env_remove(key);
    }
    for (key, value) in spec.environment {
        builder.env(key, value);
    }
    let child = pair
        .slave
        .spawn_command(builder)
        .map_err(|error| format!("no terminal child could be started: {error}"))?;
    drop(pair.slave);
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|error| format!("the terminal cannot be read: {error}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|error| format!("the terminal cannot be written: {error}"))?;
    let (reader, writer) = pseudoconsole_streams(reader, writer);
    let group = child.process_id().and_then(|id| i32::try_from(id).ok());
    Ok((
        ChildGroup::led_by(
            PtyChild {
                child,
                master: Some(Box::new(pair.master)),
                exit: None,
            },
            group,
        ),
        PtyStreams {
            reader,
            writer: PtyWriter::new(writer),
        },
    ))
}

#[cfg(windows)]
pub fn kill_tree(pid: u32) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt as _;

    let program = std::env::var_os("SystemRoot").map_or_else(
        || std::path::PathBuf::from("taskkill.exe"),
        |root| {
            std::path::PathBuf::from(root)
                .join("System32")
                .join("taskkill.exe")
        },
    );
    std::process::Command::new(program)
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(crate::platform::CREATE_NO_WINDOW)
        .status()
        .map(drop)
}

fn exit_of(status: portable_pty::ExitStatus) -> ChildExit {
    if let Some(description) = status.signal() {
        return ChildExit {
            code: None,
            success: false,
            signal: signal_number(description),
        };
    }
    ChildExit {
        code: i32::try_from(status.exit_code()).ok(),
        success: status.success(),
        signal: None,
    }
}

#[cfg(unix)]
fn signal_number(description: &str) -> Option<i32> {
    use nix::sys::signal::Signal;
    let named = match description {
        "Hangup" => Some(Signal::SIGHUP),
        "Interrupt" => Some(Signal::SIGINT),
        "Quit" => Some(Signal::SIGQUIT),
        "Illegal instruction" => Some(Signal::SIGILL),
        "Trace/breakpoint trap" | "Trace/BPT trap" => Some(Signal::SIGTRAP),
        "Aborted" | "Abort trap" => Some(Signal::SIGABRT),
        "Bus error" => Some(Signal::SIGBUS),
        "Floating point exception" => Some(Signal::SIGFPE),
        "Killed" => Some(Signal::SIGKILL),
        "User defined signal 1" => Some(Signal::SIGUSR1),
        "Segmentation fault" => Some(Signal::SIGSEGV),
        "User defined signal 2" => Some(Signal::SIGUSR2),
        "Broken pipe" => Some(Signal::SIGPIPE),
        "Alarm clock" => Some(Signal::SIGALRM),
        "Terminated" => Some(Signal::SIGTERM),
        "Child exited" => Some(Signal::SIGCHLD),
        "Continued" => Some(Signal::SIGCONT),
        "Stopped (signal)" | "Suspended (signal)" => Some(Signal::SIGSTOP),
        "Stopped" | "Suspended" => Some(Signal::SIGTSTP),
        "Stopped (tty input)" => Some(Signal::SIGTTIN),
        "Stopped (tty output)" => Some(Signal::SIGTTOU),
        "Urgent I/O condition" => Some(Signal::SIGURG),
        "CPU time limit exceeded" | "Cputime limit exceeded" => Some(Signal::SIGXCPU),
        "File size limit exceeded" | "Filesize limit exceeded" => Some(Signal::SIGXFSZ),
        "Virtual timer expired" => Some(Signal::SIGVTALRM),
        "Profiling timer expired" => Some(Signal::SIGPROF),
        "Window changed" | "Window size changes" => Some(Signal::SIGWINCH),
        "I/O possible" => Some(Signal::SIGIO),
        "Bad system call" => Some(Signal::SIGSYS),
        _ => None,
    };
    named.map(|signal| signal as i32).or_else(|| {
        description
            .rsplit(' ')
            .next()
            .and_then(|number| number.parse::<i32>().ok())
    })
}

#[cfg(not(unix))]
fn signal_number(_description: &str) -> Option<i32> {
    None
}

fn dimension(environment: &BTreeMap<String, String>, key: &str, fallback: u16) -> u16 {
    environment
        .get(key)
        .and_then(|value| value.parse::<u16>().ok())
        .filter(|value| *value > 0)
        .unwrap_or(fallback)
}

impl Leader for PtyChild {
    fn try_wait(&mut self) -> std::io::Result<Option<ChildExit>> {
        if let Some(exit) = self.exit {
            return Ok(Some(exit));
        }
        let status = self.child.try_wait()?;
        let exit = status.map(exit_of);
        self.exit = exit;
        Ok(exit)
    }

    fn wait(&mut self) -> LeaderFuture<'_, std::io::Result<ChildExit>> {
        Box::pin(async move {
            loop {
                if let Some(exit) = self.try_wait()? {
                    return Ok(exit);
                }
                tokio::time::sleep(GROUP_POLL_INTERVAL).await;
            }
        })
    }

    fn kill(&mut self) -> Result<(), TerminationError> {
        #[cfg(windows)]
        {
            if matches!(self.try_wait(), Ok(Some(_))) {
                return Ok(());
            }
            if let Some(pid) = self.child.process_id() {
                kill_tree(pid).map_err(|error| TerminationError::Signal(error.to_string()))?;
            }
            if matches!(self.try_wait(), Ok(Some(_))) {
                return Ok(());
            }
        }
        self.child.kill().or_else(|error| {
            if matches!(self.try_wait(), Ok(Some(_))) {
                Ok(())
            } else {
                Err(TerminationError::Signal(error.to_string()))
            }
        })
    }

    #[cfg(windows)]
    fn close_console(
        &mut self,
        grace: std::time::Duration,
    ) -> LeaderFuture<'_, Result<(), TerminationError>> {
        let master = self.master.take();
        Box::pin(async move {
            let Some(master) = master else {
                return Ok(());
            };
            let (closed, closing) = tokio::sync::oneshot::channel();
            std::thread::spawn(move || {
                drop(master);
                let _ = closed.send(());
            });
            match tokio::time::timeout(grace, closing).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(TerminationError::Console(error.to_string())),
                Err(_) => Err(TerminationError::Console(
                    "ClosePseudoConsole did not return before the cleanup deadline".to_owned(),
                )),
            }
        })
    }
}
