use std::io::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};

use crate::platform::resolve_lenient;
use crate::sync;
use crate::tools::document::Document;
use crate::tools::{ToolError, ToolExecutionOutput, ToolOutputSink};

use super::decode::{read_file_window, skip_utf8_continuation_prefix};
use super::host::ShellFamily;
use super::policy::{byte_limit, string_argument};
use super::session::{
    ManagedSession, SessionLimits, SessionShell, SessionStatus, kill_managed_session,
};
use super::session_info::{
    SessionHandle, SessionInfo, SessionWindow, managed_session, session_handle,
};
use super::specs::CONTROL_KEYS;
use super::{PUMP_INTERVAL, process_error};

pub(super) async fn run_output(
    shell: Arc<SessionShell>,
    arguments: Value,
    output: ToolOutputSink,
    limits: SessionLimits,
) -> Result<ToolExecutionOutput, ToolError> {
    let session_id = string_argument(&arguments, "session_id")
        .unwrap_or_default()
        .to_owned();
    let cursor = arguments["cursor"].as_u64().unwrap_or(0);
    let limit = byte_limit(&arguments, &output, limits.max_inline_bytes);
    let handle = session_handle(&shell, &session_id).await?;
    if let SessionHandle::Live(session) = &handle {
        let wait = arguments["wait_seconds"]
            .as_f64()
            .unwrap_or(0.0)
            .clamp(0.0, limits.max_poll_seconds);
        let deadline = Instant::now() + Duration::from_secs_f64(wait);
        while Instant::now() < deadline
            && session.is_running()
            && log_size(&session.log_path).saturating_sub(cursor) < limit as u64
        {
            tokio::time::sleep(PUMP_INTERVAL).await;
        }
    }
    let window = SessionWindow::read(&handle, cursor, limit)?;
    Ok(window.poll_document().into_output(window.display()))
}

pub(super) fn log_size(path: &Path) -> u64 {
    std::fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or_default()
}

pub(super) async fn run_stdin(
    shell: Arc<SessionShell>,
    arguments: Value,
    _output: ToolOutputSink,
    _limits: SessionLimits,
) -> Result<ToolExecutionOutput, ToolError> {
    let session_id = string_argument(&arguments, "session_id")
        .unwrap_or_default()
        .to_owned();
    let bytes = stdin_bytes(shell.family, &arguments)?;
    if bytes.is_empty() {
        return Err(ToolError::Execution(
            "the stdin payload is empty; send at least one byte".to_owned(),
        ));
    }
    let session = managed_session(&shell, &session_id).await?;
    if !session.is_running() {
        return Err(ToolError::Execution(format!(
            "session `{session_id}` has exited and no longer reads input"
        )));
    }
    shell
        .terminals
        .write(&session.terminal_id, &bytes)
        .await
        .map_err(process_error)?;
    Ok(Document::new()
        .field("session_id", session_id)
        .field("bytes_written", bytes.len())
        .field("status", session.snapshot().0.as_str())
        .into_output(json!({"kind": "shell", "command": session.command})))
}

pub(super) fn stdin_bytes(family: ShellFamily, arguments: &Value) -> Result<Vec<u8>, ToolError> {
    let text = string_argument(arguments, "text");
    let control = arguments
        .get("control")
        .and_then(Value::as_array)
        .filter(|keys| !keys.is_empty());
    let encoded = string_argument(arguments, "bytes_base64");
    let supplied = usize::from(text.is_some())
        + usize::from(control.is_some())
        + usize::from(encoded.is_some());
    if supplied != 1 {
        return Err(ToolError::SchemaViolation {
            path: "/".to_owned(),
            message: "provide a single input: text, control or bytes_base64".to_owned(),
        });
    }
    if let Some(text) = text {
        if family == ShellFamily::PowerShell {
            return Ok(text.replace("\r\n", "\n").replace('\n', "\r").into_bytes());
        }
        return Ok(text.as_bytes().to_vec());
    }
    if let Some(keys) = control {
        let mut bytes = Vec::new();
        for (index, key) in keys.iter().enumerate() {
            let name = key.as_str().unwrap_or_default();
            let Some((_, sequence)) = CONTROL_KEYS.iter().find(|(known, _)| *known == name) else {
                return Err(ToolError::SchemaViolation {
                    path: format!("/control/{index}"),
                    message: format!("`{name}` is not a control key"),
                });
            };
            bytes.extend_from_slice(sequence);
        }
        return Ok(bytes);
    }
    let encoded = encoded.unwrap_or_default();
    base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|error| ToolError::SchemaViolation {
            path: "/bytes_base64".to_owned(),
            message: format!("is not valid base64: {error}"),
        })
}

#[derive(Default)]
struct SessionsResult {
    sessions: Vec<Value>,
    session: Option<Value>,
    output: Option<String>,
    next_cursor: Option<u64>,
    truncated: Option<bool>,
    message: Option<String>,
}

impl SessionsResult {
    fn document(self, action: &str) -> Document {
        Document::new()
            .field("action", action)
            .field("sessions", self.sessions)
            .field("session", self.session)
            .field("output", json!(self.output))
            .field("next_cursor", json!(self.next_cursor))
            .field("truncated", json!(self.truncated))
            .field("message", json!(self.message))
    }
}

pub(super) async fn run_sessions(
    shell: Arc<SessionShell>,
    arguments: Value,
    output: ToolOutputSink,
    limits: SessionLimits,
) -> Result<ToolExecutionOutput, ToolError> {
    let action = string_argument(&arguments, "action").unwrap_or("list");
    let limit = byte_limit(&arguments, &output, limits.max_inline_bytes);
    match action {
        "list" => {
            let sessions = shell.managed.lock().await;
            let mut infos = sessions
                .values()
                .map(|session| session.info())
                .collect::<Vec<_>>();
            for (id, manifest) in shell.orphans() {
                if !sessions.contains_key(&id) {
                    infos.push(SessionInfo::from_manifest(&id, &manifest)?);
                }
            }
            infos.sort_by(|left, right| {
                left.created_at
                    .cmp(&right.created_at)
                    .then_with(|| left.session_id.cmp(&right.session_id))
            });
            Ok(SessionsResult {
                sessions: infos.iter().map(SessionInfo::typed).collect(),
                ..SessionsResult::default()
            }
            .document("list")
            .into_output(json!({
                "kind": "shell",
                "command": shell.family.tool_name("sessions list"),
            })))
        }
        "inspect" => {
            let handle = required_handle(&shell, &arguments, "inspect").await?;
            let info = handle.info();
            let log_path = handle.log_path();
            let cursor = skip_utf8_continuation_prefix(
                &log_path,
                log_size(&log_path).saturating_sub(limit as u64),
            );
            let (output, next_cursor, truncated) =
                read_file_window(&log_path, cursor, limit, handle.is_running())?;
            Ok(SessionsResult {
                session: Some(info.typed()),
                output: Some(output),
                next_cursor: Some(next_cursor),
                truncated: Some(truncated),
                ..SessionsResult::default()
            }
            .document("inspect")
            .into_output(json!({"kind": "shell", "command": info.command})))
        }
        "kill" => {
            let session = required_session(&shell, &arguments, "kill").await?;
            kill_managed_session(&shell, &session, SessionStatus::Killed).await?;
            let display = json!({"kind": "shell", "command": session.command});
            Ok(SessionsResult {
                session: Some(session.info().typed()),
                message: Some(format!("Killed session {}", session.id)),
                ..SessionsResult::default()
            }
            .document("kill")
            .into_output(display))
        }
        "reset" => {
            let sessions = shell
                .managed
                .lock()
                .await
                .values()
                .cloned()
                .collect::<Vec<_>>();
            let mut killed = Vec::new();
            for session in &sessions {
                if session.is_running() {
                    kill_managed_session(&shell, session, SessionStatus::Killed).await?;
                    killed.push(session.info());
                }
            }
            if arguments["clear_logs"].as_bool().unwrap_or(false) {
                shell.managed.lock().await.clear();
                sync::lock(&shell.orphaned).clear();
                let prefix = format!("{}_", shell.family.name());
                if let Ok(entries) = std::fs::read_dir(shell.sessions_directory()) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        let owned = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .is_some_and(|name| name.starts_with(&prefix));
                        if owned && path.is_file() {
                            let _ = std::fs::remove_file(&path);
                        }
                    }
                }
            }
            let message = format!("Stopped {} {} sessions", killed.len(), shell.family.name());
            Ok(SessionsResult {
                sessions: killed.iter().map(SessionInfo::typed).collect(),
                message: Some(message),
                ..SessionsResult::default()
            }
            .document("reset")
            .into_output(json!({
                "kind": "shell",
                "command": shell.family.tool_name("sessions reset"),
            })))
        }
        other => Err(ToolError::SchemaViolation {
            path: "/action".to_owned(),
            message: format!(
                "`{other}` is not a {} action",
                shell.family.tool_name("sessions")
            ),
        }),
    }
}

async fn required_session(
    shell: &SessionShell,
    arguments: &Value,
    action: &str,
) -> Result<Arc<ManagedSession>, ToolError> {
    managed_session(shell, required_session_id(arguments, action)?).await
}

async fn required_handle(
    shell: &SessionShell,
    arguments: &Value,
    action: &str,
) -> Result<SessionHandle, ToolError> {
    session_handle(shell, required_session_id(arguments, action)?).await
}

fn required_session_id<'a>(arguments: &'a Value, action: &str) -> Result<&'a str, ToolError> {
    string_argument(arguments, "session_id").ok_or_else(|| ToolError::SchemaViolation {
        path: "/session_id".to_owned(),
        message: format!("is required by the `{action}` action"),
    })
}

pub(super) async fn run_log_file(
    shell: Arc<SessionShell>,
    arguments: Value,
    output: ToolOutputSink,
    limits: SessionLimits,
) -> Result<ToolExecutionOutput, ToolError> {
    let action = string_argument(&arguments, "action").unwrap_or_default();
    let path = log_path_of(&shell, &arguments).await?;
    match action {
        "read" => {
            let offset = arguments["offset"].as_u64().unwrap_or(0);
            let limit = byte_limit(&arguments, &output, limits.max_inline_bytes);
            let running = is_running_log(&shell, &path).await;
            let (content, next_cursor, truncated) =
                read_file_window(&path, offset, limit, running)?;
            Ok(log_file_document(
                "read",
                &path,
                LogFileResult {
                    content: Some(content),
                    next_cursor: Some(next_cursor),
                    truncated: Some(truncated),
                    ..LogFileResult::default()
                },
            )
            .into_output(json!({
                "kind": "shell",
                "command": shell.family.tool_name("log_file read"),
            })))
        }
        "write" | "append" => {
            let Some(content) = string_argument(&arguments, "content") else {
                return Err(ToolError::Execution(format!(
                    "`content` is required to {action} a log"
                )));
            };
            refuse_live_session_log(&shell, &path).await?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|error| {
                    ToolError::Execution(format!(
                        "`{}` cannot be created: {error}",
                        parent.display()
                    ))
                })?;
            }
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .append(action == "append")
                .truncate(action == "write")
                .open(&path)
                .map_err(|error| {
                    ToolError::Execution(format!("`{}` cannot be written: {error}", path.display()))
                })?;
            file.write_all(content.as_bytes()).map_err(|error| {
                ToolError::Execution(format!("`{}` cannot be written: {error}", path.display()))
            })?;
            Ok(log_file_document(
                action,
                &path,
                LogFileResult {
                    bytes_written: Some(content.len()),
                    ..LogFileResult::default()
                },
            )
            .into_output(json!({
                "kind": "shell",
                "command": shell.family.tool_name(&format!("log_file {action}")),
            })))
        }
        other => Err(ToolError::SchemaViolation {
            path: "/action".to_owned(),
            message: format!(
                "`{other}` is not a {} action",
                shell.family.tool_name("log_file")
            ),
        }),
    }
}

#[derive(Default)]
struct LogFileResult {
    content: Option<String>,
    next_cursor: Option<u64>,
    truncated: Option<bool>,
    bytes_written: Option<usize>,
}

fn log_file_document(action: &str, path: &Path, result: LogFileResult) -> Document {
    Document::new()
        .field("action", action)
        .field("path", path.to_string_lossy().into_owned())
        .field("content", json!(result.content))
        .field("next_cursor", json!(result.next_cursor))
        .field("truncated", json!(result.truncated))
        .field("bytes_written", json!(result.bytes_written))
}

async fn log_path_of(shell: &SessionShell, arguments: &Value) -> Result<PathBuf, ToolError> {
    let Some(session_id) = string_argument(arguments, "session_id") else {
        return resolve_log_path(shell, arguments);
    };
    if !is_family_session_id(shell.family, session_id) {
        return Err(ToolError::Execution(format!(
            "the log path must name a {} session file",
            shell.family.name()
        )));
    }
    let path = session_handle(shell, session_id).await?.log_path();
    if path.parent() != Some(shell.sessions_directory().as_path())
        || !path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".log"))
            .is_some_and(|name| is_family_session_id(shell.family, name))
    {
        return Err(ToolError::Execution(format!(
            "session `{session_id}` records a log outside the {} session directory",
            shell.family.name()
        )));
    }
    Ok(path)
}

fn resolve_log_path(shell: &SessionShell, arguments: &Value) -> Result<PathBuf, ToolError> {
    let Some(relative) =
        string_argument(arguments, "relative_path").filter(|path| !path.is_empty())
    else {
        return Err(ToolError::SchemaViolation {
            path: "/relative_path".to_owned(),
            message: "is required when session_id is absent".to_owned(),
        });
    };
    let base = resolve_lenient(&shell.log_root);
    let candidate = resolve_lenient(&shell.log_root.join(relative));
    if !candidate.starts_with(&base) {
        return Err(ToolError::Execution(
            "the log path escapes the session log directory".to_owned(),
        ));
    }
    refuse_other_family_session_log(shell, &candidate)?;
    Ok(candidate)
}

fn refuse_other_family_session_log(shell: &SessionShell, path: &Path) -> Result<(), ToolError> {
    if !path.starts_with(resolve_lenient(&shell.sessions_directory())) {
        return Ok(());
    }
    let prefix = format!("{}_", shell.family.name());
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(&prefix))
    {
        return Ok(());
    }
    Err(ToolError::Execution(format!(
        "the log path must name a {} session file",
        shell.family.name()
    )))
}

pub(super) fn is_family_session_id(family: ShellFamily, candidate: &str) -> bool {
    let mut components = Path::new(candidate).components();
    matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none()
        && candidate.starts_with(&format!("{}_", family.name()))
}

async fn is_running_log(shell: &SessionShell, path: &Path) -> bool {
    shell
        .managed
        .lock()
        .await
        .values()
        .any(|session| session.log_path == path && session.is_running())
}

async fn refuse_live_session_log(shell: &SessionShell, path: &Path) -> Result<(), ToolError> {
    if is_running_log(shell, path).await {
        return Err(ToolError::Execution(format!(
            "a live session log cannot be written; use {} or wait for the session to exit",
            shell.family.tool_name("stdin")
        )));
    }
    Ok(())
}
