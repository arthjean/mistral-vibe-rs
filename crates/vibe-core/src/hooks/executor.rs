use std::io;
use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;

use super::models::{HookConfig, HookExecutionResult};
use crate::child::ChildGroup;

const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

pub(crate) async fn run_hook(hook: &HookConfig, stdin: &[u8], cwd: &Path) -> HookExecutionResult {
    let failed = |message: String| HookExecutionResult {
        hook_name: hook.name.clone(),
        exit_code: Some(1),
        stdout: String::new(),
        stderr: message,
        timed_out: false,
    };
    let mut command = shell_command(&hook.command);
    command
        .current_dir(cwd)
        .envs(crate::config::inherited_by_children());
    let (mut child, pipes) = match ChildGroup::spawn(&mut command) {
        Ok(spawned) => spawned,
        Err(error) => {
            return failed(format!(
                "Failed to start: {}",
                crate::pycompat::os_error(&error, Some(cwd))
            ));
        }
    };
    let Some(mut child_stdin) = pipes.stdin else {
        let _ = child.signal(true);
        let _ = child.wait().await;
        return failed("Failed to start: stdin stream unavailable".to_owned());
    };
    let stdout = pipes.stdout;
    let stderr = pipes.stderr;
    #[cfg(unix)]
    let mut abandoned = AbandonedGroup(child.group());
    let exchange = async {
        let written = async {
            child_stdin.write_all(stdin).await?;
            child_stdin.flush().await
        }
        .await;
        drop(child_stdin);
        if let Err(error) = written
            && !matches!(
                error.kind(),
                io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
            )
        {
            return Err(error);
        }
        let (stdout, stderr) = tokio::join!(read_capped(stdout), read_capped(stderr));
        let status = child.wait().await?;
        Ok((stdout?, stderr?, status))
    };
    let deadline = timeout_duration(hook.timeout);
    let outcome = match deadline {
        Some(deadline) => tokio::time::timeout(deadline, exchange).await.ok(),
        None => Some(exchange.await),
    };
    #[cfg(unix)]
    abandoned.0.take();
    match outcome {
        Some(Ok((stdout, stderr, status))) => HookExecutionResult {
            hook_name: hook.name.clone(),
            exit_code: status.code.or_else(|| status.signal.map(|signal| -signal)),
            stdout: decode_console(&stdout).trim().to_owned(),
            stderr: decode_console(&stderr).trim().to_owned(),
            timed_out: false,
        },
        Some(Err(error)) => {
            let _ = child.signal(true);
            let _ = child.wait().await;
            failed(format!("Failed to start: {error}"))
        }
        None => {
            let _ = child.signal(true);
            let _ = child.wait().await;
            HookExecutionResult {
                hook_name: hook.name.clone(),
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                timed_out: true,
            }
        }
    }
}

#[cfg(unix)]
struct AbandonedGroup(Option<i32>);

#[cfg(unix)]
impl Drop for AbandonedGroup {
    fn drop(&mut self) {
        if let Some(group) = self.0 {
            let _ = crate::child::signal_group(group, true);
        }
    }
}

fn timeout_duration(seconds: f64) -> Option<Duration> {
    if seconds.is_nan() || seconds.is_infinite() && seconds > 0.0 {
        return None;
    }
    Some(Duration::try_from_secs_f64(seconds.max(0.0)).unwrap_or(Duration::MAX))
}

fn shell_command(command_line: &str) -> Command {
    #[cfg(unix)]
    {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(command_line);
        command
    }
    #[cfg(windows)]
    {
        let shell = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
        let mut command = Command::new(shell);
        command.raw_arg(format!("/c {command_line}"));
        command
    }
}

async fn read_capped(stream: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let Some(mut stream) = stream else {
        return Ok(Vec::new());
    };
    let mut kept = Vec::new();
    let mut buffer = vec![0_u8; 65_536];
    loop {
        let read = stream.read(&mut buffer).await?;
        if read == 0 {
            break;
        }
        let room = MAX_OUTPUT_BYTES.saturating_sub(kept.len()).min(read);
        kept.extend_from_slice(buffer.get(..room).unwrap_or_default());
    }
    Ok(kept)
}

pub(crate) fn decode_console(bytes: &[u8]) -> String {
    let marked = if let Some(rest) = bytes.strip_prefix(b"\xef\xbb\xbf") {
        std::str::from_utf8(rest).ok().map(str::to_owned)
    } else if let Some(rest) = bytes.strip_prefix(b"\xff\xfe\x00\x00") {
        decode_utf32(rest, u32::from_le_bytes)
    } else if let Some(rest) = bytes.strip_prefix(b"\x00\x00\xfe\xff") {
        decode_utf32(rest, u32::from_be_bytes)
    } else if let Some(rest) = bytes.strip_prefix(b"\xff\xfe") {
        decode_utf16(rest, u16::from_le_bytes)
    } else if let Some(rest) = bytes.strip_prefix(b"\xfe\xff") {
        decode_utf16(rest, u16::from_be_bytes)
    } else {
        None
    };
    if let Some(text) = marked {
        return text;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Option<String> {
    let units = bytes
        .chunks(2)
        .map(|pair| <[u8; 2]>::try_from(pair).ok().map(unit))
        .collect::<Option<Vec<_>>>()?;
    String::from_utf16(&units).ok()
}

fn decode_utf32(bytes: &[u8], unit: fn([u8; 4]) -> u32) -> Option<String> {
    bytes
        .chunks(4)
        .map(|quad| {
            <[u8; 4]>::try_from(quad)
                .ok()
                .map(unit)
                .and_then(char::from_u32)
        })
        .collect()
}
