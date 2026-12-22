use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::tools::ToolError;
use crate::tools::document::Document;

use super::decode::read_file_window;
use super::session::{ManagedSession, SessionShell, SessionStatus};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct SessionInfo {
    pub(super) session_id: String,
    pub(super) command: String,
    pub(super) cwd: String,
    pub(super) shell: String,
    #[serde(default)]
    pub(super) pty_backend: Option<String>,
    pub(super) status: SessionStatus,
    #[serde(default)]
    pub(super) exit_code: Option<i64>,
    pub(super) output_path: String,
    pub(super) created_at: String,
    pub(super) updated_at: String,
    #[serde(default)]
    pub(super) reader_error: Option<String>,
}

impl SessionInfo {
    pub(super) fn from_manifest(session_id: &str, manifest: &Value) -> Result<Self, ToolError> {
        Self::deserialize(manifest).map_err(|error| {
            ToolError::Execution(format!(
                "the manifest of session `{session_id}` is not a session record: {error}"
            ))
        })
    }

    #[allow(clippy::expect_used)]
    pub(super) fn typed(&self) -> Value {
        serde_json::to_value(self)
            .expect("a session record serializes: its fields are strings, integers and nulls")
    }
}

pub(super) enum SessionHandle {
    Live(Arc<ManagedSession>),
    Orphaned(Box<SessionInfo>),
}

impl SessionHandle {
    pub(super) fn info(&self) -> SessionInfo {
        match self {
            Self::Live(session) => session.info(),
            Self::Orphaned(info) => (**info).clone(),
        }
    }

    pub(super) fn log_path(&self) -> PathBuf {
        match self {
            Self::Live(session) => session.log_path.clone(),
            Self::Orphaned(info) => PathBuf::from(&info.output_path),
        }
    }

    pub(super) fn is_running(&self) -> bool {
        matches!(self, Self::Live(session) if session.is_running())
    }
}

pub(super) async fn session_handle(
    shell: &SessionShell,
    session_id: &str,
) -> Result<SessionHandle, ToolError> {
    let sessions = shell.managed.lock().await;
    if let Some(session) = sessions.get(session_id) {
        return Ok(SessionHandle::Live(session.clone()));
    }
    drop(sessions);
    if let Some(manifest) = shell.orphan(session_id) {
        return SessionInfo::from_manifest(session_id, &manifest)
            .map(|info| SessionHandle::Orphaned(Box::new(info)));
    }
    let active = shell
        .managed
        .lock()
        .await
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    let listed = if active.is_empty() {
        "none".to_owned()
    } else {
        active.join(", ")
    };
    Err(ToolError::Execution(format!(
        "unknown session `{session_id}`; active sessions: {listed}"
    )))
}

pub(super) async fn managed_session(
    shell: &SessionShell,
    session_id: &str,
) -> Result<Arc<ManagedSession>, ToolError> {
    match session_handle(shell, session_id).await? {
        SessionHandle::Live(session) => Ok(session),
        SessionHandle::Orphaned(_) => Err(ToolError::Execution(format!(
            "session `{session_id}` was left running by a previous process and has no live \
             terminal; read its log instead"
        ))),
    }
}

pub(super) struct SessionWindow {
    pub(super) info: SessionInfo,
    log_path: PathBuf,
    output: String,
    next_cursor: u64,
    truncated: bool,
}

impl SessionWindow {
    pub(super) fn read(
        handle: &SessionHandle,
        cursor: u64,
        limit: usize,
    ) -> Result<Self, ToolError> {
        let log_path = handle.log_path();
        let (output, next_cursor, truncated) =
            read_file_window(&log_path, cursor, limit, handle.is_running())?;
        Ok(Self {
            info: handle.info(),
            log_path,
            output,
            next_cursor,
            truncated,
        })
    }

    pub(super) fn display(&self) -> Value {
        json!({"kind": "shell", "command": self.info.command})
    }

    pub(super) fn returncode(&self) -> i64 {
        self.info.exit_code.unwrap_or(0)
    }

    pub(super) fn command_document(&self, background: bool) -> Document {
        Document::new()
            .field("command", self.info.command.clone())
            .field("session_id", self.info.session_id.clone())
            .field("status", self.info.status.as_str())
            .field("exit_code", self.info.exit_code)
            .field("shell", self.info.shell.clone())
            .field("background", background)
            .field("output", self.output.clone())
            .field("next_cursor", self.next_cursor)
            .field("truncated", self.truncated)
            .field("output_path", self.log_path.to_string_lossy().into_owned())
            .field("returncode", self.returncode())
    }

    pub(super) fn poll_document(&self) -> Document {
        Document::new()
            .field("session_id", self.info.session_id.clone())
            .field("status", self.info.status.as_str())
            .field("exit_code", self.info.exit_code)
            .field("output", self.output.clone())
            .field("next_cursor", self.next_cursor)
            .field("truncated", self.truncated)
            .field("output_path", self.log_path.to_string_lossy().into_owned())
    }
}
