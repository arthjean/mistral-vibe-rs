use std::future::Future;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};

#[cfg(windows)]
use command_group::{AsyncCommandGroup, AsyncGroupChild};
#[cfg(not(windows))]
use tokio::process::Child;

#[cfg(windows)]
type PlatformChild = AsyncGroupChild;
#[cfg(not(windows))]
type PlatformChild = Child;

pub(crate) const GROUP_POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChildExit {
    pub(crate) code: Option<i32>,
    pub(crate) success: bool,
    pub(crate) signal: Option<i32>,
}

impl From<ExitStatus> for ChildExit {
    fn from(status: ExitStatus) -> Self {
        #[cfg(unix)]
        let signal = std::os::unix::process::ExitStatusExt::signal(&status);
        #[cfg(not(unix))]
        let signal = None;
        Self {
            code: status.code(),
            success: status.success(),
            signal,
        }
    }
}

pub(crate) struct ChildPipes {
    pub(crate) stdin: Option<ChildStdin>,
    pub(crate) stdout: Option<ChildStdout>,
    pub(crate) stderr: Option<ChildStderr>,
}

pub(crate) type LeaderFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub(crate) trait Leader: Send {
    fn try_wait(&mut self) -> std::io::Result<Option<ChildExit>>;

    fn wait(&mut self) -> LeaderFuture<'_, std::io::Result<ChildExit>>;

    fn kill(&mut self) -> Result<(), TerminationError>;

    fn close_console(
        &mut self,
        _grace: Duration,
    ) -> LeaderFuture<'_, Result<(), TerminationError>> {
        Box::pin(async { Ok(()) })
    }
}

#[cfg(not(windows))]
impl Leader for Child {
    fn try_wait(&mut self) -> std::io::Result<Option<ChildExit>> {
        Child::try_wait(self).map(|status| status.map(ChildExit::from))
    }

    fn wait(&mut self) -> LeaderFuture<'_, std::io::Result<ChildExit>> {
        Box::pin(async move { Child::wait(self).await.map(ChildExit::from) })
    }

    fn kill(&mut self) -> Result<(), TerminationError> {
        self.start_kill()
            .map_err(|error| TerminationError::Signal(error.to_string()))
    }
}

#[cfg(windows)]
impl Leader for AsyncGroupChild {
    fn try_wait(&mut self) -> std::io::Result<Option<ChildExit>> {
        self.inner()
            .try_wait()
            .map(|status| status.map(ChildExit::from))
    }

    fn wait(&mut self) -> LeaderFuture<'_, std::io::Result<ChildExit>> {
        Box::pin(async move { self.inner().wait().await.map(ChildExit::from) })
    }

    fn kill(&mut self) -> Result<(), TerminationError> {
        self.start_kill()
            .map_err(|error| TerminationError::Signal(error.to_string()))
    }
}

pub(crate) struct ChildGroup<L: ?Sized = PlatformChild> {
    #[cfg_attr(
        not(unix),
        expect(dead_code, reason = "only the POSIX process-group signals read it")
    )]
    group: Option<i32>,
    child: L,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Rung {
    Wait,
    Terminate,
    Kill,
}

impl ChildGroup {
    pub(crate) fn spawn(command: &mut Command) -> std::io::Result<(Self, ChildPipes)> {
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);

        #[cfg(not(windows))]
        let mut child = command.spawn()?;
        #[cfg(windows)]
        let mut child = {
            let mut group = command.group();
            group
                .kill_on_drop(true)
                .creation_flags(crate::platform::background_creation_flags());
            group.spawn()?
        };
        let group = child.id().and_then(|id| i32::try_from(id).ok());
        #[cfg(not(windows))]
        let pipes = ChildPipes {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
        };
        #[cfg(windows)]
        let pipes = {
            let inner = child.inner();
            ChildPipes {
                stdin: inner.stdin.take(),
                stdout: inner.stdout.take(),
                stderr: inner.stderr.take(),
            }
        };
        Ok((Self::led_by(child, group), pipes))
    }
}

impl<L: Leader> ChildGroup<L> {
    pub(crate) const fn led_by(child: L, group: Option<i32>) -> Self {
        Self { group, child }
    }
}

impl<L: Leader + ?Sized> ChildGroup<L> {
    pub(crate) async fn wait(&mut self) -> std::io::Result<ChildExit> {
        self.child.wait().await
    }

    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ChildExit>> {
        self.child.try_wait()
    }

    pub(crate) async fn close_console(&mut self, grace: Duration) -> Result<(), TerminationError> {
        self.child.close_console(grace).await
    }

    #[cfg(all(test, windows))]
    pub(crate) fn leader(&mut self) -> &mut L {
        &mut self.child
    }

    pub(crate) async fn shut_down(
        &mut self,
        grace: Duration,
        from: Rung,
    ) -> Result<ChildExit, TerminationError> {
        for rung in [Rung::Wait, Rung::Terminate, Rung::Kill] {
            if rung < from {
                continue;
            }
            match rung {
                Rung::Wait => {}
                Rung::Terminate => self.signal(false)?,
                Rung::Kill => self.signal(true)?,
            }
            match tokio::time::timeout(grace, self.wait()).await {
                Ok(Ok(status)) => return Ok(status),
                Ok(Err(source)) => return Err(TerminationError::Wait(source.to_string())),
                Err(_) => {}
            }
        }
        Err(TerminationError::Deadline)
    }

    pub(crate) async fn reap_group(
        &mut self,
        grace: Duration,
        already_signaled: bool,
    ) -> Result<(), TerminationError> {
        #[cfg(unix)]
        {
            let Some(group) = self.group else {
                return Ok(());
            };
            if !group_alive(group)? {
                return Ok(());
            }
            if !already_signaled {
                self.signal(false)?;
            }
            if wait_for_group_exit(group, grace).await? {
                return Ok(());
            }
            self.signal(true)?;
            if wait_for_group_exit(group, grace).await? {
                return Ok(());
            }
            Err(TerminationError::Deadline)
        }
        #[cfg(windows)]
        {
            if !already_signaled {
                self.signal(true)?;
            }
            let exit = self.shut_down(grace, Rung::Wait).await.map(drop);
            let closed = self.close_console(grace).await;
            exit.and(closed)
        }
    }

    #[cfg(unix)]
    pub(crate) fn group(&self) -> Option<i32> {
        self.group
    }

    pub(crate) fn signal(&mut self, force: bool) -> Result<(), TerminationError> {
        #[cfg(unix)]
        if let Some(group) = self.group {
            return signal_group(group, force);
        }
        let _ = force;
        self.child.kill()
    }
}

#[cfg(unix)]
pub(crate) fn signal_group(group: i32, force: bool) -> Result<(), TerminationError> {
    use nix::errno::Errno;
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    let signal = if force {
        Signal::SIGKILL
    } else {
        Signal::SIGTERM
    };
    match killpg(Pid::from_raw(group), signal) {
        Ok(()) | Err(Errno::ESRCH) => Ok(()),
        Err(error) => Err(TerminationError::Signal(error.to_string())),
    }
}

#[cfg(unix)]
pub(crate) fn group_alive(group: i32) -> Result<bool, TerminationError> {
    use nix::errno::Errno;
    use nix::sys::signal::kill;
    use nix::unistd::Pid;

    match kill(Pid::from_raw(-group), None) {
        Ok(()) | Err(Errno::EPERM) => Ok(true),
        Err(Errno::ESRCH) => Ok(false),
        Err(error) => Err(TerminationError::Signal(error.to_string())),
    }
}

#[cfg(unix)]
pub(crate) async fn wait_for_group_exit(
    group: i32,
    grace: Duration,
) -> Result<bool, TerminationError> {
    let deadline = tokio::time::Instant::now() + grace;
    loop {
        if !group_alive(group)? {
            return Ok(true);
        }
        if tokio::time::Instant::now() >= deadline {
            return Ok(false);
        }
        tokio::time::sleep(GROUP_POLL_INTERVAL).await;
    }
}

#[derive(Debug, Error)]
pub(crate) enum TerminationError {
    #[error("cannot signal the process group: {0}")]
    Signal(String),
    #[error("cannot reap the process: {0}")]
    Wait(String),
    #[error("the process group did not exit before the cleanup deadline")]
    Deadline,
    #[error("the pseudoconsole did not close: {0}")]
    #[cfg_attr(
        not(windows),
        expect(dead_code, reason = "only a pseudoconsole is closed before it drops")
    )]
    Console(String),
}

pub(crate) fn wait_with_deadline(
    child: &mut std::process::Child,
    limit: Duration,
    poll: Duration,
) -> std::io::Result<Option<ExitStatus>> {
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(poll);
    }
}

pub(crate) fn output_with_deadline(
    command: &mut std::process::Command,
    limit: Duration,
    poll: Duration,
) -> std::io::Result<Option<std::process::Output>> {
    fn drain(
        stream: Option<impl std::io::Read + Send + 'static>,
    ) -> Option<std::thread::JoinHandle<Vec<u8>>> {
        stream.map(|mut stream| {
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = stream.read_to_end(&mut bytes);
                bytes
            })
        })
    }
    fn join(reader: Option<std::thread::JoinHandle<Vec<u8>>>) -> Vec<u8> {
        reader
            .and_then(|reader| reader.join().ok())
            .unwrap_or_default()
    }
    let mut child = command.spawn()?;
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = match wait_with_deadline(&mut child, limit, poll) {
        Ok(Some(status)) => status,
        Ok(None) => return Ok(None),
        Err(error) => {
            let _ = child.kill();
            return Err(error);
        }
    };
    Ok(Some(std::process::Output {
        status,
        stdout: join(stdout),
        stderr: join(stderr),
    }))
}
