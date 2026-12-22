use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteToolKind {
    Mcp,
    Connector,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteToolOrigin {
    pub kind: RemoteToolKind,
    pub remote_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provider: String,
}

impl RemoteToolOrigin {
    #[must_use]
    pub fn mcp(remote_name: impl Into<String>) -> Self {
        Self {
            kind: RemoteToolKind::Mcp,
            remote_name: remote_name.into(),
            provider: String::new(),
        }
    }

    #[must_use]
    pub fn connector(remote_name: impl Into<String>) -> Self {
        Self {
            kind: RemoteToolKind::Connector,
            remote_name: remote_name.into(),
            provider: String::new(),
        }
    }

    #[must_use]
    pub fn from_provider(mut self, provider: impl Into<String>) -> Self {
        self.provider = provider.into();
        self
    }

    #[must_use]
    pub(super) fn status_text(&self, published_name: &str) -> String {
        let named = if self.remote_name.is_empty() {
            published_name
        } else {
            &self.remote_name
        };
        match self.kind {
            RemoteToolKind::Mcp => format!("Calling MCP tool {named}"),
            RemoteToolKind::Connector => format!("Calling connector tool {named}"),
        }
    }

    pub(super) fn settled_subject(&self, answered: &str) -> String {
        match self.kind {
            RemoteToolKind::Mcp => answered.to_owned(),
            RemoteToolKind::Connector => format!("connector {answered}"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RemoteSettlement<'a> {
    pub error: &'a str,
    pub skipped: bool,
    pub skip_reason: &'a str,
    pub output: &'a Value,
}

impl<'a> RemoteSettlement<'a> {
    #[must_use]
    pub fn answered(output: &'a Value) -> Self {
        Self {
            error: "",
            skipped: false,
            skip_reason: "",
            output,
        }
    }

    #[must_use]
    pub fn failed(error: &'a str, output: &'a Value) -> Self {
        Self {
            error,
            skipped: false,
            skip_reason: "",
            output,
        }
    }

    #[must_use]
    pub fn skipped(skip_reason: &'a str, output: &'a Value) -> Self {
        Self {
            error: "",
            skipped: true,
            skip_reason,
            output,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct RemoteToolResult {
    #[serde(default = "remote_result_ok")]
    pub(super) ok: bool,
    #[serde(default)]
    pub(super) tool: Option<String>,
    #[serde(default)]
    server: Option<String>,
}

impl RemoteToolResult {
    pub(super) const fn is_the_proxys_own(&self) -> bool {
        self.server.is_some()
    }
}

const fn remote_result_ok() -> bool {
    true
}
