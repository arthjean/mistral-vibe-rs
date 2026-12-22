use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex as StdMutex};

use crate::params::{self, required_string, usize_param};
use crate::vocabulary::{McpSourceKind, McpSourceStatus};
use serde_json::{Map, Value, json};
use thiserror::Error;
use tokio::sync::Mutex;
use vibe_core::config::LayeredConfig;
use vibe_core::integrations::redact;
use vibe_core::mcp::{
    DefaultMcpPeerFactory, McpAuthenticationService, McpPeerFactory, McpRegistry, McpServerConfig,
    McpServerStatus, McpServerView, SamplingHandler,
};
use vibe_core::observability::{FileLog, LOG_DEFAULT_PAGE_LIMIT, LogLevel, entry_identity};
use vibe_core::policy::{
    ApprovalAgent, ApprovalDecision, ApprovalFuture, ApprovalRequest, PermissionStore,
    TrustDecision,
};
use vibe_core::tools::ToolRegistry;

mod core_backend;
pub mod mcp_catalog;
mod views;

use views::*;

pub use mcp_catalog::{
    McpCatalogCall, McpCatalogError, McpCatalogNotify, McpCatalogOutcome, McpCatalogTarget,
};

#[must_use]
pub fn production_mcp_factory(
    sampling: Option<Arc<dyn SamplingHandler>>,
) -> Arc<dyn McpPeerFactory> {
    Arc::new(
        sampling.map_or_else(DefaultMcpPeerFactory::default, |handler| {
            DefaultMcpPeerFactory::with_sampling(handler)
        }),
    )
}

#[must_use]
pub fn production_mcp_authentication() -> Arc<McpAuthenticationService> {
    Arc::new(McpAuthenticationService::new(Some(Arc::new(
        vibe_core::auth::McpOAuthStore::native(),
    ))))
}

pub const RESOURCE_METHODS: &[&str] = &[
    "account/read",
    "diagnostics/list",
    "diagnostics/logs/read",
    "feedback/record",
    "feedback/shouldShow",
    "identity/read",
    "narration/summarize",
    "review/approve",
    "review/baseline",
    "review/hunks",
    "review/revert",
    "review/state",
    "review/turnDiff",
    "runtime/read",
    "session/ready/read",
    "session/ready/wait",
    "stats/read",
    "telemetry/record",
    "tools/list",
];

const MAX_RESOURCE_RECORDS: usize = 1_024;
const MAX_RESOURCE_SESSIONS: usize = 256;
const MAX_FEEDBACK_ACTIONS: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub struct ResourceDispatch {
    pub result: BTreeMap<String, Value>,
    pub signals: ResourceSignals,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResourceSignals {
    pub runtime_updated: bool,
    pub warnings: Vec<String>,
    pub auth_required: Vec<Map<String, Value>>,
    pub integrations: Option<IntegrationState>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct IntegrationState {
    pub mcp: Value,
}

#[derive(Clone)]
pub struct ResourceSession {
    pub session_id: String,
    pub generation: u64,
    pub working_directory: String,
    pub project_trusted: bool,
    pub policy: PermissionStore,
    pub tools: ToolRegistry,
}

pub type ResourceFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, ResourceError>> + Send + 'a>>;

pub type McpCatalogFuture<'a> =
    Pin<Box<dyn Future<Output = Result<McpCatalogOutcome, McpCatalogError>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginMcpSource {
    pub name: String,
    pub plugin_name: String,
    pub transport: String,
    pub status: &'static str,
    pub tools: Vec<(String, Option<String>)>,
    pub connection: Option<PluginMcpConnection>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginMcpConnection {
    pub status: &'static str,
    pub tools: Vec<(String, Option<String>)>,
    pub schemas: BTreeMap<String, Value>,
    pub error: Option<&'static str>,
}

pub trait ResourceBackend: Send + Sync {
    fn open_session(&self, session: ResourceSession) -> Result<(), ResourceError>;

    fn set_plugin_mcp(&self, _session_id: &str, _sources: Vec<PluginMcpSource>) {}

    fn configure_mcp<'a>(
        &'a self,
        _session_id: &'a str,
        _configs: Vec<McpServerConfig>,
    ) -> ResourceFuture<'a, ResourceDispatch> {
        Box::pin(async {
            Err(ResourceError::Unavailable(
                "MCP transport backend is not configured".to_owned(),
            ))
        })
    }

    fn mcp_catalog<'a>(
        &'a self,
        _call: McpCatalogCall,
        _target: McpCatalogTarget,
        _notify: McpCatalogNotify,
    ) -> McpCatalogFuture<'a> {
        Box::pin(async {
            Err(McpCatalogError::refused(
                vibe_protocol::ProtocolErrorCode::NotImplemented,
                "The MCP catalog is not available on this server",
            ))
        })
    }

    fn close_session<'a>(
        &'a self,
        _session_id: &'a str,
        _generation: u64,
    ) -> ResourceFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }
}

pub use core_backend::CoreResourceBackend;
pub(crate) use core_backend::overlay_plugin_sources;

#[derive(Clone, Default)]
pub struct ResourceService {
    ready: bool,
    backend_integrations: BTreeMap<String, IntegrationState>,
    diagnostics: Vec<(String, String)>,
    log: Option<FileLog>,
    feedback_actions: Vec<String>,
    policy_stores: BTreeMap<String, PermissionStore>,
    tool_registries: BTreeMap<String, ToolRegistry>,
    init_durations: BTreeMap<String, u64>,
}

impl ResourceService {
    pub fn record_init_duration(&mut self, session_id: &str, milliseconds: u64) {
        self.init_durations
            .insert(session_id.to_owned(), milliseconds);
    }

    #[must_use]
    pub fn logging_to(mut self, log: FileLog) -> Self {
        self.set_log(log);
        self
    }

    pub fn set_log(&mut self, log: FileLog) {
        self.log = Some(log);
    }

    pub fn dispatch(
        &mut self,
        method: &str,
        params: &BTreeMap<String, Value>,
    ) -> Result<ResourceDispatch, ResourceError> {
        match method {
            "diagnostics/list" => Ok(read_only([
                ("issues", Value::Array(self.reported_issues(None))),
                ("hooksCount", json!(0)),
            ])),
            "diagnostics/logs/read" => self.logs_read(params),
            "feedback/record" => self.feedback_record(params),
            "feedback/shouldShow" => Ok(read_only([(
                "show",
                json!(self.feedback_actions.is_empty()),
            )])),
            "session/ready/read" => Ok(read_only([("ready", json!(self.ready))])),
            "session/ready/wait" => {
                let duration = params
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .and_then(|session_id| self.init_durations.get(session_id));
                Ok(read_only([
                    ("ready", json!(self.ready)),
                    ("initDurationMs", json!(duration)),
                ]))
            }
            "tools/list" => Ok(read_only([(
                "tools",
                self.tool_list(required_string(params, "sessionId")?)?,
            )])),
            _ => Err(ResourceError::MethodNotFound(method.to_owned())),
        }
    }

    pub(crate) fn record_integrations(&mut self, session_id: &str, state: IntegrationState) {
        if !self.backend_integrations.contains_key(session_id)
            && self.backend_integrations.len() >= MAX_RESOURCE_SESSIONS
            && let Some(oldest) = self.backend_integrations.keys().next().cloned()
        {
            self.backend_integrations.remove(&oldest);
        }
        self.backend_integrations
            .insert(session_id.to_owned(), state);
    }

    pub(crate) const fn is_ready(&self) -> bool {
        self.ready
    }

    pub fn record_diagnostic(&mut self, file: &str, message: &str) {
        push_bounded(
            &mut self.diagnostics,
            MAX_RESOURCE_RECORDS,
            (bounded(file), redact(message)),
        );
    }

    pub fn record_diagnostic_once(&mut self, file: &str, message: &str) {
        let entry = (bounded(file), redact(message));
        if self.diagnostics.contains(&entry) {
            return;
        }
        push_bounded(&mut self.diagnostics, MAX_RESOURCE_RECORDS, entry);
    }

    pub fn record_log(&self, level: LogLevel, message: &str) {
        if let Some(log) = &self.log {
            drop(log.write(level, &redact(message), None));
        }
    }

    pub fn close_session(&mut self, session_id: &str) {
        self.backend_integrations.remove(session_id);
        self.policy_stores.remove(session_id);
        self.tool_registries.remove(session_id);
        self.init_durations.remove(session_id);
        self.ready = !self.policy_stores.is_empty();
    }

    pub(crate) fn rekey_session(&mut self, from: &str, to: &str) {
        if let Some(state) = self.backend_integrations.remove(from) {
            self.backend_integrations.insert(to.to_owned(), state);
        }
        if let Some(store) = self.policy_stores.remove(from) {
            self.policy_stores.insert(to.to_owned(), store);
        }
        if let Some(tools) = self.tool_registries.remove(from) {
            self.tool_registries.insert(to.to_owned(), tools);
        }
        if let Some(duration) = self.init_durations.remove(from) {
            self.init_durations.insert(to.to_owned(), duration);
        }
    }

    pub fn open_session(
        &mut self,
        session_id: &str,
        policy: PermissionStore,
        tools: ToolRegistry,
    ) -> Result<(), ResourceError> {
        if !self.policy_stores.contains_key(session_id)
            && self.policy_stores.len() >= MAX_RESOURCE_SESSIONS
        {
            return Err(ResourceError::Conflict(
                "resource session capacity was reached".to_owned(),
            ));
        }
        self.policy_stores.insert(session_id.to_owned(), policy);
        self.tool_registries.insert(session_id.to_owned(), tools);
        self.ready = true;
        Ok(())
    }

    fn reported_issues(&self, session: Option<&str>) -> Vec<Value> {
        let stores = self
            .policy_stores
            .iter()
            .filter(move |(id, _)| session.is_none_or(|session| session == id.as_str()))
            .map(|(_, store)| store);
        self.diagnostics
            .iter()
            .map(|(file, message)| json!({"file": file, "message": redact(message)}))
            .chain(
                stores
                    .flat_map(PermissionStore::diagnostics)
                    .map(|message| {
                        json!({"file": crate::server::CONFIG_FILE_LABEL, "message": redact(&message)})
                    }),
            )
            .take(MAX_RESOURCE_RECORDS)
            .collect()
    }

    fn logs_read(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<ResourceDispatch, ResourceError> {
        let offset = usize_param(params, "offset", 0, 0, usize::MAX)?;
        let limit = usize_param(params, "limit", LOG_DEFAULT_PAGE_LIMIT, 1, 500)?;
        let page = self
            .log
            .as_ref()
            .map(|log| log.reader().get_logs(limit, offset))
            .unwrap_or_default();
        let entries = page
            .entries
            .iter()
            .map(|entry| {
                json!({
                    "id": entry_identity(&entry.raw_line),
                    "timestamp": entry.timestamp,
                    "ppid": entry.ppid,
                    "pid": entry.pid,
                    "level": entry.level,
                    "message": redact(&entry.message),
                    "rawLine": redact(&entry.raw_line)
                })
            })
            .collect::<Vec<_>>();
        Ok(read_only([(
            "logs",
            json!({
                "entries": entries,
                "hasMore": page.has_more,
                "cursor": page.cursor
            }),
        )]))
    }

    fn feedback_record(
        &mut self,
        params: &BTreeMap<String, Value>,
    ) -> Result<ResourceDispatch, ResourceError> {
        let action = required_string(params, "action")?;
        if !matches!(action, "asked" | "given" | "snoozed") {
            return Err(ResourceError::InvalidParams(
                "action must be asked, given, or snoozed".to_owned(),
            ));
        }
        push_bounded(
            &mut self.feedback_actions,
            MAX_FEEDBACK_ACTIONS,
            action.to_owned(),
        );
        Ok(read_only([]))
    }

    pub(crate) fn session_tool_registry(&self, session_id: &str) -> Option<ToolRegistry> {
        self.tool_registries.get(session_id).cloned()
    }

    fn tool_list(&self, session_id: &str) -> Result<Value, ResourceError> {
        let registry = self.tool_registries.get(session_id).ok_or_else(|| {
            ResourceError::NotFound(format!("session `{session_id}` was not found"))
        })?;
        let tools = registry.list();
        Ok(Value::Array(
            tools
                .into_iter()
                .map(|spec| json!({"name": spec.name, "isCustom": false}))
                .collect(),
        ))
    }

    pub(crate) fn runtime(&self, session_id: &str) -> Result<Map<String, Value>, ResourceError> {
        let recorded = self.backend_integrations.get(session_id);
        Ok([
            ("tools".to_owned(), self.tool_list(session_id)?),
            (
                "issues".to_owned(),
                Value::Array(self.reported_issues(Some(session_id))),
            ),
            ("connectors".to_owned(), json!({"connected": 0, "total": 0})),
            (
                "mcp".to_owned(),
                recorded.map_or_else(empty_mcp_state, |state| state.mcp.clone()),
            ),
        ]
        .into_iter()
        .collect())
    }
}

fn empty_mcp_state() -> Value {
    json!({
        "sources": [],
        "discoveryErrors": {},
        "connectorError": null,
        "manageConnectorsUrl": null,
    })
}

impl From<params::ParamError> for ResourceError {
    fn from(error: params::ParamError) -> Self {
        Self::InvalidParams(error.message())
    }
}

#[derive(Debug, Error)]
pub enum ResourceError {
    #[error("resource method `{0}` was not found")]
    MethodNotFound(String),
    #[error("{0}")]
    InvalidParams(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    Unavailable(String),
}

fn bounded(value: &str) -> String {
    value.chars().take(2_048).collect()
}

fn push_bounded<T>(values: &mut Vec<T>, limit: usize, value: T) {
    if values.len() == limit {
        values.remove(0);
    }
    values.push(value);
}

#[cfg(test)]
mod resources_tests;
