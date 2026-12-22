use super::authorization::authorization_kind;
use super::*;
use crate::time::UtcTimestamp;

mod credentials;
mod discovery;
mod tools;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpServerStatus {
    Healthy,
    Disabled,
    Failed,
    AuthRequired,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerView {
    pub alias: String,
    pub transport: String,
    pub enabled: bool,
    pub status: McpServerStatus,
    pub tools: Vec<String>,
    #[serde(default)]
    pub disabled_tools: BTreeSet<String>,
    pub diagnostic: Option<String>,
    #[serde(default)]
    pub remote_names: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpAuthStatus {
    Ok,
    NeedsAuth,
    Static,
    Stdio,
}

impl McpAuthStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NeedsAuth => "needs_auth",
            Self::Static => "static",
            Self::Stdio => "stdio",
        }
    }
}

pub type McpAuthorizationSink = Arc<dyn Fn(&str, &McpAuthorizationRequired) + Send + Sync>;

#[derive(Clone)]
struct AuthorizationSetup {
    service: Arc<McpAuthenticationService>,
    references: BTreeMap<String, McpAuthorizationRef>,
    sink: Option<McpAuthorizationSink>,
}

struct MemoryRecord {
    discovered_at: UtcTimestamp,
    descriptors: Vec<RemoteTool>,
}

struct Published {
    config: McpServerConfig,
    view: McpServerView,
}

struct ServerState {
    published: Option<Published>,
    peer: Option<Arc<dyn McpPeer>>,
    epoch: watch::Sender<u64>,
    memory: BTreeMap<String, MemoryRecord>,
    needs_auth: bool,
    descriptor_revision: Option<String>,
    force_refresh: bool,
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            published: None,
            peer: None,
            epoch: watch::channel(0).0,
            memory: BTreeMap::new(),
            needs_auth: false,
            descriptor_revision: None,
            force_refresh: false,
        }
    }
}

impl ServerState {
    fn end_running_calls(&self) {
        self.epoch
            .send_modify(|value| *value = value.saturating_add(1));
    }
}

#[derive(Default)]
struct McpRegistryState {
    servers: BTreeMap<String, ServerState>,
    runtime: Option<McpRuntime>,
    authorization: Option<AuthorizationSetup>,
    cache: Option<Arc<McpDescriptorCache>>,
    failed: BTreeMap<String, String>,
    published_tools: Vec<String>,
}

impl McpRegistryState {
    fn server(&mut self, alias: &str) -> &mut ServerState {
        self.servers.entry(alias.to_owned()).or_default()
    }

    fn published(&self, alias: &str) -> Option<&Published> {
        self.servers.get(alias)?.published.as_ref()
    }

    fn published_mut(&mut self, alias: &str) -> Option<&mut Published> {
        self.servers.get_mut(alias)?.published.as_mut()
    }

    fn configured(&self) -> impl Iterator<Item = &Published> {
        self.servers
            .values()
            .filter_map(|server| server.published.as_ref())
    }

    fn drop_memory(&mut self, alias: &str) {
        if let Some(server) = self.servers.get_mut(alias) {
            server.memory.clear();
        }
    }

    fn tools(&self) -> Option<ToolRegistry> {
        self.runtime.as_ref().map(|runtime| runtime.tools.clone())
    }
}

#[derive(Clone)]
struct McpRuntime {
    factory: Arc<dyn McpPeerFactory>,
    tools: ToolRegistry,
    policy: PermissionStore,
    approval: Arc<dyn ApprovalAgent>,
}

#[derive(Clone, Default)]
pub struct McpRegistry {
    state: Arc<Mutex<McpRegistryState>>,
    mutation: Arc<Mutex<()>>,
}

impl McpRegistry {
    pub async fn configure_authorization(
        &self,
        service: Arc<McpAuthenticationService>,
        references: BTreeMap<String, McpAuthorizationRef>,
        sink: Option<McpAuthorizationSink>,
    ) {
        self.state.lock().await.authorization = Some(AuthorizationSetup {
            service,
            references,
            sink,
        });
    }

    pub async fn configure_descriptor_cache(&self, cache: Option<Arc<McpDescriptorCache>>) {
        self.state.lock().await.cache = cache;
    }

    pub async fn discover_all(
        &self,
        configs: Vec<McpServerConfig>,
        factory: Arc<dyn McpPeerFactory>,
        tools: &ToolRegistry,
        policy: PermissionStore,
        approval: Arc<dyn ApprovalAgent>,
    ) -> Vec<String> {
        let _mutation = self.mutation.lock().await;
        let runtime = McpRuntime {
            factory,
            tools: tools.clone(),
            policy,
            approval,
        };
        self.state.lock().await.runtime = Some(runtime.clone());
        let mut diagnostics = Vec::new();
        let exceeded_limit = configs.len() > MAX_MCP_SERVERS;
        let mut aliases = BTreeSet::new();
        let mut accepted = Vec::new();
        for config in configs.into_iter().take(MAX_MCP_SERVERS) {
            if !aliases.insert(config.alias.clone()) {
                let alias = config.alias.chars().take(128).collect::<String>();
                diagnostics.push(crate::integrations::redact(&format!(
                    "MCP `{alias}`: duplicate server alias was ignored"
                )));
                continue;
            }
            accepted.push(config);
        }
        if exceeded_limit {
            diagnostics.push(format!(
                "MCP registry: server count exceeds limit of {MAX_MCP_SERVERS}"
            ));
        }
        diagnostics.extend(self.discover_locked(accepted, &runtime).await);
        diagnostics.sort();
        diagnostics
    }

    pub async fn read(&self) -> Vec<McpServerView> {
        self.state
            .lock()
            .await
            .configured()
            .map(|published| published.view.clone())
            .collect()
    }

    pub async fn published(&self) -> Vec<String> {
        self.state.lock().await.published_tools.clone()
    }

    pub async fn needs_auth(&self) -> BTreeSet<String> {
        self.state
            .lock()
            .await
            .servers
            .iter()
            .filter(|(_, server)| server.needs_auth)
            .map(|(alias, _)| alias.clone())
            .collect()
    }

    pub async fn descriptor_revision(&self, alias: &str) -> String {
        self.state
            .lock()
            .await
            .servers
            .get(alias)
            .and_then(|server| server.descriptor_revision.clone())
            .unwrap_or_default()
    }

    pub async fn pop_failed(&self) -> BTreeMap<String, String> {
        std::mem::take(&mut self.state.lock().await.failed)
    }

    pub async fn auth_status(&self) -> BTreeMap<String, McpAuthStatus> {
        let state = self.state.lock().await;
        state
            .servers
            .iter()
            .filter_map(|(alias, server)| {
                let published = server.published.as_ref()?;
                let status = match authorization_kind(&published.config) {
                    McpAuthorizationKind::None => McpAuthStatus::Stdio,
                    McpAuthorizationKind::Static => McpAuthStatus::Static,
                    McpAuthorizationKind::Oauth if server.needs_auth => McpAuthStatus::NeedsAuth,
                    McpAuthorizationKind::Oauth => McpAuthStatus::Ok,
                };
                Some((alias.clone(), status))
            })
            .collect()
    }

    pub async fn invalidate(&self, alias: &str) {
        let mut state = self.state.lock().await;
        let server = state.server(alias);
        server.memory.clear();
        server.force_refresh = true;
    }

    pub async fn preflight_add(&self, config: &McpServerConfig) -> Result<(), McpError> {
        validate_config(config)?;
        let state = self.state.lock().await;
        if state.published(&config.alias).is_some() {
            return Err(McpError::InvalidConfig(format!(
                "MCP server name `{}` is already registered",
                config.alias
            )));
        }
        let Some(url) = transport_url(&config.transport) else {
            return Ok(());
        };
        if state.configured().any(|existing| {
            transport_url(&existing.config.transport)
                .is_some_and(|existing| canonical_url(existing) == canonical_url(url))
        }) {
            return Err(McpError::InvalidConfig(
                "an MCP server with this URL is already registered".to_owned(),
            ));
        }
        Ok(())
    }

    pub async fn config(&self, alias: &str) -> Result<McpServerConfig, McpError> {
        self.state
            .lock()
            .await
            .published(alias)
            .map(|published| published.config.clone())
            .ok_or_else(|| McpError::UnknownServer(alias.to_owned()))
    }

    pub async fn configs(&self) -> Vec<McpServerConfig> {
        self.state
            .lock()
            .await
            .configured()
            .map(|published| published.config.clone())
            .collect()
    }

    pub async fn toggle(&self, alias: &str, enabled: bool) -> Result<McpServerView, McpError> {
        let _mutation = self.mutation.lock().await;
        if enabled {
            return self.rediscover_locked(alias, true).await;
        }
        let unknown = || McpError::UnknownServer(alias.to_owned());
        let (tool_names, tools) = {
            let state = self.state.lock().await;
            let published = state.published(alias).ok_or_else(unknown)?;
            (published.view.tools.clone(), state.tools())
        };
        if let Some(tools) = tools
            && !set_all(
                &tools,
                ToolSource::Mcp,
                &tool_names,
                ToolAvailability::Disabled,
            )
        {
            return Err(McpError::Tool(
                "MCP tool registry changed during server disable".to_owned(),
            ));
        }
        let peer = {
            let mut state = self.state.lock().await;
            let server = state.servers.get_mut(alias).ok_or_else(unknown)?;
            let published = server.published.as_mut().ok_or_else(unknown)?;
            published.config.enabled = false;
            published.view.enabled = false;
            published.view.status = McpServerStatus::Disabled;
            published.view.diagnostic = None;
            server.end_running_calls();
            server.peer.take()
        };
        if let Some(peer) = peer
            && let Err(error) = within(peer.close(), MCP_OPERATION_TIMEOUT).await
        {
            self.set_diagnostic(alias, canonical_diagnostic(alias, &error))
                .await?;
        }
        self.view(alias).await
    }

    pub async fn toggle_tool(
        &self,
        alias: &str,
        tool_name: &str,
        enabled: bool,
    ) -> Result<McpServerView, McpError> {
        let _mutation = self.mutation.lock().await;
        let mut state = self.state.lock().await;
        let tools = state.tools().ok_or(McpError::ReconnectRequired)?;
        let published = state
            .published_mut(alias)
            .ok_or_else(|| McpError::UnknownServer(alias.to_owned()))?;
        let view = &mut published.view;
        if !view.enabled || view.status != McpServerStatus::Healthy {
            return Err(McpError::Disabled);
        }
        if !view.tools.iter().any(|candidate| candidate == tool_name) {
            return Err(McpError::Tool(format!(
                "MCP server `{alias}` has no tool `{tool_name}`"
            )));
        }
        let availability = tool_availability(enabled, &BTreeSet::new(), tool_name);
        if !tools.set_availability(tool_name, ToolSource::Mcp, availability) {
            return Err(McpError::Tool(format!(
                "MCP tool `{tool_name}` is no longer registered"
            )));
        }
        if enabled {
            view.disabled_tools.remove(tool_name);
        } else {
            view.disabled_tools.insert(tool_name.to_owned());
        }
        published
            .config
            .disabled_tools
            .clone_from(&published.view.disabled_tools);
        Ok(published.view.clone())
    }

    pub async fn clear_auth(&self, alias: &str) -> Result<McpServerView, McpError> {
        let _mutation = self.mutation.lock().await;
        let unknown = || McpError::UnknownServer(alias.to_owned());
        let (tool_names, tools, availability) = {
            let mut state = self.state.lock().await;
            state.drop_memory(alias);
            let tools = state.tools();
            let server = state.servers.get_mut(alias).ok_or_else(unknown)?;
            let view = &mut server.published.as_mut().ok_or_else(unknown)?.view;
            view.status = if view.enabled {
                McpServerStatus::AuthRequired
            } else {
                McpServerStatus::Disabled
            };
            view.diagnostic = None;
            let availability = if view.enabled {
                ToolAvailability::Unavailable
            } else {
                ToolAvailability::Disabled
            };
            let tool_names = view.tools.clone();
            server.end_running_calls();
            (tool_names, tools, availability)
        };
        let mut cleanup_diagnostic = None;
        if let Some(tools) = tools {
            for tool_name in tool_names {
                if !tools.set_availability(&tool_name, ToolSource::Mcp, availability) {
                    cleanup_diagnostic = Some(format!(
                        "MCP `{alias}`: tool registry changed during authentication cleanup"
                    ));
                }
            }
        }
        if let Some(diagnostic) = cleanup_diagnostic {
            self.set_diagnostic(alias, diagnostic).await?;
        }
        self.view(alias).await
    }

    pub async fn refresh(&self, alias: &str) -> Result<McpServerView, McpError> {
        let _mutation = self.mutation.lock().await;
        let enabled = self
            .state
            .lock()
            .await
            .published(alias)
            .map(|published| published.view.enabled)
            .ok_or_else(|| McpError::UnknownServer(alias.to_owned()))?;
        if !enabled {
            return Err(McpError::Disabled);
        }
        self.rediscover_locked(alias, false).await
    }

    async fn rediscover_locked(
        &self,
        alias: &str,
        enable: bool,
    ) -> Result<McpServerView, McpError> {
        let unknown = || McpError::UnknownServer(alias.to_owned());
        let (runtime, configs) = {
            let mut state = self.state.lock().await;
            let runtime = state.runtime.clone().ok_or(McpError::ReconnectRequired)?;
            let mut configs = state
                .configured()
                .map(|published| published.config.clone())
                .collect::<Vec<_>>();
            let config = configs
                .iter_mut()
                .find(|config| config.alias == alias)
                .ok_or_else(unknown)?;
            if enable {
                config.enabled = true;
            }
            let server = state.server(alias);
            server.memory.clear();
            server.force_refresh = true;
            (runtime, configs)
        };
        let _ = self.discover_locked(configs, &runtime).await;
        let view = self.view(alias).await?;
        match view.status {
            McpServerStatus::Healthy | McpServerStatus::Disabled => Ok(view),
            McpServerStatus::AuthRequired => Err(McpError::AuthRequired),
            McpServerStatus::Failed => Err(McpError::Transport(
                view.diagnostic
                    .unwrap_or_else(|| "MCP discovery failed".to_owned()),
            )),
        }
    }

    async fn view(&self, alias: &str) -> Result<McpServerView, McpError> {
        self.state
            .lock()
            .await
            .published(alias)
            .map(|published| published.view.clone())
            .ok_or_else(|| McpError::UnknownServer(alias.to_owned()))
    }

    async fn set_diagnostic(&self, alias: &str, diagnostic: String) -> Result<(), McpError> {
        self.state
            .lock()
            .await
            .published_mut(alias)
            .ok_or_else(|| McpError::UnknownServer(alias.to_owned()))?
            .view
            .diagnostic = Some(diagnostic);
        Ok(())
    }

    pub async fn close(&self) -> Vec<String> {
        let _mutation = self.mutation.lock().await;
        let (peers, tools, tool_names) = {
            let mut state = self.state.lock().await;
            let tools = state.tools();
            let mut peers = Vec::new();
            let mut tool_names = Vec::new();
            for (alias, server) in &mut state.servers {
                if let Some(published) = &mut server.published {
                    tool_names.extend(published.view.tools.iter().cloned());
                    published.view.enabled = false;
                    published.view.status = McpServerStatus::Disabled;
                }
                server.end_running_calls();
                if let Some(peer) = server.peer.take() {
                    peers.push((alias.clone(), peer));
                }
            }
            (peers, tools, tool_names)
        };
        if let Some(tools) = tools {
            let _ = set_all(
                &tools,
                ToolSource::Mcp,
                &tool_names,
                ToolAvailability::Disabled,
            );
        }
        let mut diagnostics = Vec::new();
        for (alias, peer) in peers {
            if let Err(error) = within(peer.close(), MCP_OPERATION_TIMEOUT).await {
                diagnostics.push(canonical_diagnostic(&alias, &error));
            }
        }
        diagnostics
    }
}

async fn within<T>(future: McpFuture<'_, T>, timeout: Duration) -> Result<T, McpError> {
    tokio::time::timeout(timeout, future)
        .await
        .map_err(|_| McpError::Transport("operation timed out".to_owned()))?
}
