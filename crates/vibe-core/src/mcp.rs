use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;
use tokio::sync::{Mutex, watch};
use url::Url;

use crate::policy::{ApprovalAgent, PermissionStore};
use crate::remote_tools::{sanitize_mcp_name, set_all, tool_availability};
use crate::text::canonical_url;

use crate::tools::{ToolAvailability, ToolExecutionOutput, ToolRegistry, ToolSource};

mod auth;
pub mod authorization;
pub mod descriptor_cache;
pub(crate) mod render;
mod session;

use render::McpToolResult;
use session::{Endpoint, Session, SessionError};

const MAX_MCP_SERVERS: usize = 256;
const MCP_OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
pub const DEFAULT_MCP_STARTUP_TIMEOUT_MS: u64 = 10_000;
pub const DEFAULT_MCP_TOOL_TIMEOUT_MS: u64 = 60_000;
const MAX_MCP_TIMEOUT_MS: u64 = 10 * 60 * 1_000;

pub use auth::{
    DEFAULT_MCP_API_KEY_FORMAT, DEFAULT_MCP_API_KEY_HEADER, DEFAULT_MCP_OAUTH_REDIRECT_PORT,
    MCP_TOKEN_PLACEHOLDER, McpAuthConfig, McpOAuthConfig, McpStaticAuth,
};
pub use authorization::{
    McpAuthenticationError, McpAuthenticationService, McpAuthorization, McpAuthorizationKind,
    McpAuthorizationReason, McpAuthorizationRef, McpAuthorizationRequired,
    McpAuthorizationSnapshot, McpCatalogOwner, McpCredentialRemoval, McpEnvironment,
    McpServerRemoveError, authorization_kind,
};
pub use descriptor_cache::McpDescriptorCache;

pub type McpFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, McpError>> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingMessage {
    pub role: SamplingRole,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplingRole {
    System,
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingRequest {
    pub messages: Vec<SamplingMessage>,
    pub max_tokens: Option<u32>,
    pub temperature_millis: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingResponse {
    pub text: String,
    pub model: String,
}

pub trait SamplingHandler: Send + Sync {
    fn complete<'a>(&'a self, request: SamplingRequest) -> McpFuture<'a, SamplingResponse>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "kebab-case")]
pub enum McpTransportConfig {
    Http {
        url: Url,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    StreamableHttp {
        url: Url,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    Stdio {
        command: String,
        #[serde(default)]
        arguments: Vec<String>,
        #[serde(default)]
        environment: BTreeMap<String, String>,
        #[serde(default)]
        working_directory: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum McpDeclaredCommand {
    Text(String),
    Argv(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpDeclared {
    #[serde(default)]
    pub command: Option<McpDeclaredCommand>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerConfig {
    pub alias: String,
    pub transport: McpTransportConfig,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub disabled_tools: BTreeSet<String>,
    #[serde(default = "default_startup_timeout_ms")]
    pub startup_timeout_ms: u64,
    #[serde(default = "default_tool_timeout_ms")]
    pub tool_timeout_ms: u64,
    #[serde(default)]
    pub auth: McpAuthConfig,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default = "default_sampling_enabled")]
    pub sampling_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declared: Option<McpDeclared>,
}

impl McpServerConfig {
    #[must_use]
    pub(crate) fn declared_url(&self) -> String {
        self.declared
            .as_ref()
            .and_then(|declared| declared.url.clone())
            .or_else(|| transport_url(&self.transport).map(ToString::to_string))
            .unwrap_or_default()
    }
}

const fn default_startup_timeout_ms() -> u64 {
    DEFAULT_MCP_STARTUP_TIMEOUT_MS
}

const fn default_tool_timeout_ms() -> u64 {
    DEFAULT_MCP_TOOL_TIMEOUT_MS
}

const fn default_sampling_enabled() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub input_schema: Value,
    #[serde(default)]
    pub output_schema: Option<Value>,
    #[serde(default)]
    pub annotations: Value,
}

pub trait McpPeer: Send + Sync {
    fn discover<'a>(
        &'a self,
        headers: &'a BTreeMap<String, String>,
    ) -> McpFuture<'a, Vec<RemoteTool>>;
    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        headers: &'a BTreeMap<String, String>,
    ) -> McpFuture<'a, ToolExecutionOutput>;
    fn close<'a>(&'a self) -> McpFuture<'a, ()>;
}

pub trait McpPeerFactory: Send + Sync {
    fn connect<'a>(&'a self, config: &'a McpServerConfig) -> McpFuture<'a, Arc<dyn McpPeer>>;
}

#[derive(Clone, Default)]
pub struct DefaultMcpPeerFactory {
    sampling: Option<Arc<dyn SamplingHandler>>,
}

impl DefaultMcpPeerFactory {
    #[must_use]
    pub fn with_sampling(handler: Arc<dyn SamplingHandler>) -> Self {
        Self {
            sampling: Some(handler),
        }
    }
}

impl McpPeerFactory for DefaultMcpPeerFactory {
    fn connect<'a>(&'a self, config: &'a McpServerConfig) -> McpFuture<'a, Arc<dyn McpPeer>> {
        let sampling = self.sampling.clone();
        Box::pin(async move {
            validate_config(config)?;
            Ok(Arc::new(ServerPeer::new(config, sampling)) as Arc<dyn McpPeer>)
        })
    }
}

struct ServerPeer {
    config: McpServerConfig,
    label: String,
    startup_timeout: Duration,
    tool_timeout: Duration,
    sampling: Option<Arc<dyn SamplingHandler>>,
    pooled: Mutex<Option<Session>>,
}

impl ServerPeer {
    fn new(config: &McpServerConfig, sampling: Option<Arc<dyn SamplingHandler>>) -> Self {
        let label = match &config.transport {
            McpTransportConfig::Stdio {
                command, arguments, ..
            } => {
                let mut argv = vec![command.as_str()];
                argv.extend(arguments.iter().map(String::as_str));
                format!("stdio:{}", argv.join(" "))
            }
            McpTransportConfig::Http { .. } | McpTransportConfig::StreamableHttp { .. } => {
                config.declared_url()
            }
        };
        Self {
            config: config.clone(),
            label,
            startup_timeout: Duration::from_millis(config.startup_timeout_ms),
            tool_timeout: Duration::from_millis(config.tool_timeout_ms),
            sampling: sampling.filter(|_| config.sampling_enabled),
            pooled: Mutex::new(None),
        }
    }

    fn endpoint<'a>(&'a self, headers: &'a BTreeMap<String, String>) -> Endpoint<'a> {
        match &self.config.transport {
            McpTransportConfig::Stdio {
                command,
                arguments,
                environment,
                working_directory,
            } => Endpoint::Stdio {
                program: command,
                arguments,
                environment,
                working_directory: working_directory.as_deref(),
            },
            McpTransportConfig::Http { url, .. }
            | McpTransportConfig::StreamableHttp { url, .. } => Endpoint::Http { url, headers },
        }
    }

    const fn is_stdio(&self) -> bool {
        matches!(self.config.transport, McpTransportConfig::Stdio { .. })
    }

    async fn discover_tools(
        &self,
        headers: &BTreeMap<String, String>,
    ) -> Result<Vec<RemoteTool>, McpError> {
        let mut session = Session::open(self.endpoint(headers), Some(self.startup_timeout), None)
            .await
            .map_err(session_error)?;
        let listed = session.list_tools().await;
        let terminate = listed.as_ref().err().is_none_or(Session::terminates);
        session.close(terminate).await;
        listed.map_err(session_error)
    }

    async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        headers: &BTreeMap<String, String>,
    ) -> Result<ToolExecutionOutput, McpError> {
        let answer = if self.is_stdio() {
            let mut pooled = self.pooled.lock().await;
            if pooled.as_ref().is_some_and(Session::is_dead)
                && let Some(dead) = pooled.take()
            {
                dead.close(true).await;
            }
            if pooled.is_none() {
                *pooled = Some(
                    Session::open(
                        self.endpoint(headers),
                        Some(self.startup_timeout),
                        self.sampling.clone(),
                    )
                    .await
                    .map_err(session_error)?,
                );
            }
            let Some(session) = pooled.as_mut() else {
                return Err(McpError::Transport(
                    "the stdio session is missing".to_owned(),
                ));
            };
            session
                .call_tool(name, arguments, Some(self.tool_timeout))
                .await
        } else {
            let mut session = Session::open(
                self.endpoint(headers),
                Some(self.startup_timeout),
                self.sampling.clone(),
            )
            .await
            .map_err(session_error)?;
            let answer = session
                .call_tool(name, arguments, Some(self.tool_timeout))
                .await;
            let terminate = answer.as_ref().err().is_none_or(Session::terminates);
            session.close(terminate).await;
            answer
        }
        .map_err(session_error)?;
        Ok(
            McpToolResult::parse(self.label.clone(), name.to_owned(), &answer)
                .document()
                .into_output(json!({"kind": "mcp", "isError": false}))
                .from_remote(answer),
        )
    }
}

impl McpPeer for ServerPeer {
    fn discover<'a>(
        &'a self,
        headers: &'a BTreeMap<String, String>,
    ) -> McpFuture<'a, Vec<RemoteTool>> {
        Box::pin(self.discover_tools(headers))
    }

    fn call<'a>(
        &'a self,
        name: &'a str,
        arguments: Value,
        headers: &'a BTreeMap<String, String>,
    ) -> McpFuture<'a, ToolExecutionOutput> {
        Box::pin(self.call_tool(name, arguments, headers))
    }

    fn close<'a>(&'a self) -> McpFuture<'a, ()> {
        Box::pin(async move {
            if let Some(session) = self.pooled.lock().await.take() {
                session.close(true).await;
            }
            Ok(())
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeDiscoveryFailure {
    Unauthorized,
    Failed(&'static str),
}

const MAX_TOOLS_LIST_PAGES: usize = 1_000;
const MAX_DISCOVERED_TOOLS: usize = 1_000;

pub async fn discover_every_page(
    config: &McpServerConfig,
    headers: &BTreeMap<String, String>,
) -> Result<Vec<RemoteTool>, RuntimeDiscoveryFailure> {
    let peer = ServerPeer::new(config, None);
    let mut session = Session::open(peer.endpoint(headers), Some(peer.startup_timeout), None)
        .await
        .map_err(runtime_failure)?;
    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    let mut seen = BTreeSet::new();
    let listed = loop {
        if seen.len() >= MAX_TOOLS_LIST_PAGES {
            break Err(RuntimeDiscoveryFailure::Failed("mcp_pagination_limit"));
        }
        let (page, next) = match session.list_tools_page(cursor.as_deref()).await {
            Ok(page) => page,
            Err(error) => {
                let terminate = Session::terminates(&error);
                session.close(terminate).await;
                return Err(runtime_failure(error));
            }
        };
        tools.extend(page);
        if tools.len() > MAX_DISCOVERED_TOOLS {
            break Err(RuntimeDiscoveryFailure::Failed("mcp_descriptor_limit"));
        }
        match next {
            None => break Ok(()),
            Some(next) if !seen.insert(next.clone()) => {
                break Err(RuntimeDiscoveryFailure::Failed("mcp_invalid_pagination"));
            }
            Some(next) => cursor = Some(next),
        }
    };
    session.close(true).await;
    listed.map(|()| tools)
}

fn runtime_failure(error: SessionError) -> RuntimeDiscoveryFailure {
    RuntimeDiscoveryFailure::Failed(match error {
        SessionError::Unauthorized => return RuntimeDiscoveryFailure::Unauthorized,
        SessionError::Status(_) => "mcp_http_error",
        SessionError::Timeout(_) => "mcp_timeout",
        SessionError::Rpc { .. }
        | SessionError::Closed
        | SessionError::Transport(_)
        | SessionError::Protocol(_) => "mcp_transport_failed",
    })
}

fn session_error(error: SessionError) -> McpError {
    match error {
        SessionError::Unauthorized => McpError::AuthRequired,
        other => McpError::Transport(other.to_string()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GatewayFailure {
    Status(u16),
    Timeout,
    Unreachable(String),
    Failed(String),
}

pub async fn call_connector_gateway(
    url: &Url,
    api_key: &str,
    name: &str,
    arguments: Value,
) -> Result<ToolExecutionOutput, GatewayFailure> {
    let headers = BTreeMap::from([("Authorization".to_owned(), format!("Bearer {api_key}"))]);
    let failure = |error: SessionError| match error {
        SessionError::Unauthorized => GatewayFailure::Status(401),
        SessionError::Status(status) => GatewayFailure::Status(status),
        SessionError::Timeout(_) => GatewayFailure::Timeout,
        SessionError::Transport(message) => GatewayFailure::Unreachable(message),
        other => GatewayFailure::Failed(other.to_string()),
    };
    let mut session = Session::open(
        Endpoint::Http {
            url,
            headers: &headers,
        },
        None,
        None,
    )
    .await
    .map_err(failure)?;
    let answer = session.call_tool(name, arguments, None).await;
    let terminate = answer.as_ref().err().is_none_or(Session::terminates);
    session.close(terminate).await;
    let answer = answer.map_err(failure)?;
    Ok(
        McpToolResult::parse(url.to_string(), name.to_owned(), &answer)
            .document()
            .into_output(json!({"kind": "mcp", "isError": false}))
            .from_remote(answer),
    )
}

pub(crate) async fn sampling_answer(handler: &Arc<dyn SamplingHandler>, request: &Value) -> Value {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let parameters = request.get("params").cloned().unwrap_or(Value::Null);
    match tokio::time::timeout(
        MCP_OPERATION_TIMEOUT,
        handler.complete(sampling_request(&parameters)),
    )
    .await
    {
        Ok(Ok(response)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "role": "assistant",
                "content": {"type": "text", "text": response.text},
                "model": response.model,
                "stopReason": "endTurn",
            },
        }),
        Ok(Err(error)) => sampling_error(&id, &error.to_string()),
        Err(_) => sampling_error(
            &id,
            &format!(
                "the model did not answer within {}s",
                MCP_OPERATION_TIMEOUT.as_secs()
            ),
        ),
    }
}

fn sampling_request(parameters: &Value) -> SamplingRequest {
    let mut messages = Vec::new();
    if let Some(system) = parameters
        .get("systemPrompt")
        .and_then(Value::as_str)
        .filter(|prompt| !prompt.is_empty())
    {
        messages.push(SamplingMessage {
            role: SamplingRole::System,
            content: system.to_owned(),
        });
    }
    if let Some(inbound) = parameters.get("messages").and_then(Value::as_array) {
        messages.extend(inbound.iter().map(|message| SamplingMessage {
            role: match message.get("role").and_then(Value::as_str) {
                Some("user") => SamplingRole::User,
                _ => SamplingRole::Assistant,
            },
            content: sampling_text(message.get("content")),
        }));
    }
    SamplingRequest {
        messages,
        max_tokens: parameters
            .get("maxTokens")
            .and_then(Value::as_u64)
            .and_then(|tokens| u32::try_from(tokens).ok()),
        temperature_millis: parameters
            .get("temperature")
            .and_then(Value::as_f64)
            .map(|temperature| (temperature * 1_000.0).round())
            .filter(|millis| *millis >= 0.0)
            .and_then(|millis| u16::try_from(millis as u64).ok()),
    }
}

fn sampling_text(content: Option<&Value>) -> String {
    let block_text = |block: &Value| {
        (block.get("type").and_then(Value::as_str) == Some("text"))
            .then(|| {
                block
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
            })
            .map(str::to_owned)
    };
    match content {
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter_map(block_text)
            .collect::<Vec<_>>()
            .join("\n"),
        Some(block) => block_text(block).unwrap_or_default(),
        None => String::new(),
    }
}

fn sampling_error(id: &Value, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -1,
            "message": format!("sampling failed: {message}"),
        },
    })
}

mod registry;
pub use registry::{
    McpAuthStatus, McpAuthorizationSink, McpRegistry, McpServerStatus, McpServerView,
};

#[derive(Debug, Error)]
pub enum McpError {
    #[error("invalid MCP configuration: {0}")]
    InvalidConfig(String),
    #[error("MCP server is disabled")]
    Disabled,
    #[error("MCP authorization is required")]
    AuthRequired,
    #[error("unknown MCP server `{0}`")]
    UnknownServer(String),
    #[error("MCP server must be reconnected before it can be enabled or refreshed")]
    ReconnectRequired,
    #[error("MCP transport failed: {0}")]
    Transport(String),
    #[error("MCP tool contract failed: {0}")]
    Tool(String),
    #[error("MCP registry capacity of {0} servers was reached")]
    RegistryFull(usize),
}

pub fn validate_config(config: &McpServerConfig) -> Result<(), McpError> {
    if sanitize_mcp_name(&config.alias) != config.alias || config.alias.is_empty() {
        return Err(McpError::InvalidConfig(format!(
            "invalid alias `{}`",
            config.alias
        )));
    }
    if !(1..=MAX_MCP_TIMEOUT_MS).contains(&config.startup_timeout_ms)
        || !(1..=MAX_MCP_TIMEOUT_MS).contains(&config.tool_timeout_ms)
    {
        return Err(McpError::InvalidConfig(format!(
            "timeouts must be between 1 and {MAX_MCP_TIMEOUT_MS} milliseconds"
        )));
    }
    match &config.transport {
        McpTransportConfig::Http { url, headers }
        | McpTransportConfig::StreamableHttp { url, headers } => {
            require_web_url(url, "server")?;
            validate_headers(headers)?;
        }
        McpTransportConfig::Stdio {
            command,
            environment,
            ..
        } => {
            if command.is_empty() {
                return Err(McpError::InvalidConfig("stdio command is empty".to_owned()));
            }
            if environment
                .keys()
                .any(|key| key.is_empty() || key.contains(['=', '\0']))
            {
                return Err(McpError::InvalidConfig(
                    "stdio environment contains an invalid name".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

fn validate_remote_tool(tool: &RemoteTool, transport: &McpTransportConfig) -> Result<(), McpError> {
    if tool.name.is_empty() || tool.name.len() > 128 {
        return Err(McpError::Tool("invalid remote tool name".to_owned()));
    }
    if !tool.input_schema.is_object() {
        return Err(McpError::Tool("input schema must be an object".to_owned()));
    }
    if matches!(
        transport,
        McpTransportConfig::Http { .. } | McpTransportConfig::StreamableHttp { .. }
    ) {
        let mut names = BTreeSet::new();
        validate_header_annotations(&tool.input_schema, &mut names)?;
    }
    Ok(())
}

fn validate_header_annotations(
    schema: &Value,
    names: &mut BTreeSet<String>,
) -> Result<(), McpError> {
    if let Some(header) = schema.get("x-mcp-header") {
        let name = header
            .as_str()
            .ok_or_else(|| McpError::Tool("x-mcp-header must be a string".to_owned()))?;
        let primitive = schema
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| matches!(kind, "string" | "integer" | "boolean"));
        if !primitive || !is_header_name(name) || !names.insert(name.to_ascii_lowercase()) {
            return Err(McpError::Tool(
                "invalid or duplicate x-mcp-header annotation".to_owned(),
            ));
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for property in properties.values() {
            validate_header_annotations(property, names)?;
        }
    }
    Ok(())
}

fn validate_headers(headers: &BTreeMap<String, String>) -> Result<(), McpError> {
    if headers
        .iter()
        .any(|(name, value)| !is_header_name(name) || value.contains(['\r', '\n']))
    {
        return Err(McpError::InvalidConfig(
            "invalid static HTTP header".to_owned(),
        ));
    }
    Ok(())
}

fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn require_web_url(url: &Url, field: &str) -> Result<(), McpError> {
    if url.fragment().is_some() {
        return Err(McpError::InvalidConfig(format!(
            "{field} URL must not contain a fragment"
        )));
    }
    if matches!(url.scheme(), "http" | "https") {
        Ok(())
    } else {
        Err(McpError::InvalidConfig(format!(
            "{field} URL must use HTTP or HTTPS"
        )))
    }
}

pub(crate) fn transport_url(transport: &McpTransportConfig) -> Option<&Url> {
    match transport {
        McpTransportConfig::Http { url, .. } | McpTransportConfig::StreamableHttp { url, .. } => {
            Some(url)
        }
        McpTransportConfig::Stdio { .. } => None,
    }
}

#[must_use]
pub fn transport_name(transport: &McpTransportConfig) -> &'static str {
    match transport {
        McpTransportConfig::Http { .. } => "http",
        McpTransportConfig::StreamableHttp { .. } => "streamable-http",
        McpTransportConfig::Stdio { .. } => "stdio",
    }
}

fn canonical_diagnostic(alias: &str, error: &McpError) -> String {
    let message = error.to_string();
    let redacted = crate::integrations::redact(&message);
    format!("MCP `{alias}`: {redacted}")
}

fn default_enabled() -> bool {
    true
}

#[cfg(test)]
mod mcp_tests;
