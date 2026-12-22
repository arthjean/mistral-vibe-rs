use super::*;

#[derive(Clone)]
pub(in crate::client) struct SessionToolExecutor {
    tools: ToolRegistry,
    filters: Arc<std::sync::RwLock<SessionToolFilters>>,
    allowed: Option<BTreeSet<String>>,
    refused: BTreeMap<String, String>,
}

#[derive(Clone)]
struct SessionToolFilters {
    enabled: Option<NameFilter>,
    disabled: NameFilter,
}

impl SessionToolFilters {
    fn of(intent: &SessionIntent) -> Self {
        Self {
            enabled: (!intent.enabled_tools.is_empty())
                .then(|| NameFilter::new(&intent.enabled_tools)),
            disabled: NameFilter::new(&intent.disabled_tools),
        }
    }
}

impl SessionToolExecutor {
    pub(in crate::client) fn new(tools: ToolRegistry, intent: &SessionIntent) -> Self {
        Self {
            tools,
            filters: Arc::new(std::sync::RwLock::new(SessionToolFilters::of(intent))),
            allowed: None,
            refused: BTreeMap::new(),
        }
    }

    pub(super) fn retarget(&self, intent: &SessionIntent) {
        *vibe_core::sync::write(&self.filters) = SessionToolFilters::of(intent);
    }

    fn filters(&self) -> SessionToolFilters {
        vibe_core::sync::read(&self.filters).clone()
    }

    pub(super) fn with_allowed_tools(mut self, allowed: BTreeSet<String>) -> Self {
        self.allowed = Some(allowed);
        self
    }

    pub(super) fn refusing(mut self, name: &str, reason: String) -> Self {
        self.refused.insert(name.to_owned(), reason);
        self
    }

    fn refusal(&self, name: &str) -> Option<String> {
        self.refused.get(name).cloned()
    }

    pub(super) fn permits(&self, name: &str) -> bool {
        let filters = self.filters();
        filters
            .enabled
            .as_ref()
            .is_none_or(|enabled| enabled.matches(name))
            && !filters.disabled.matches(name)
            && self
                .allowed
                .as_ref()
                .is_none_or(|allowed| allowed.contains(name))
    }

    pub(in crate::client) fn definitions(&self) -> Vec<ToolDefinition> {
        let filters = self.filters();
        self.tools
            .available(filters.enabled.as_ref(), &filters.disabled)
            .into_iter()
            .filter(|definition| self.permits(&definition.name))
            .map(|spec| ToolDefinition {
                name: spec.name,
                description: spec.description,
                input_schema: spec.input_schema,
            })
            .collect()
    }
}

impl ToolExecutor for SessionToolExecutor {
    fn remote_origin(&self, name: &str) -> Option<RemoteToolOrigin> {
        self.tools.remote_origin(name)
    }

    fn prepare_arguments(&self, name: &str, arguments: &str) -> Result<serde_json::Value, String> {
        ToolExecutor::prepare_arguments(&self.tools, name, arguments)
    }

    fn execute<'a>(&'a self, name: &'a str, arguments: &'a str) -> ToolFuture<'a> {
        if !self.permits(name) {
            return Box::pin(
                async move { Err(format!("tool `{name}` is disabled for this session")) },
            );
        }
        if let Some(reason) = self.refusal(name) {
            return Box::pin(async move { Err(reason) });
        }
        self.tools.execute(name, arguments)
    }

    fn execute_stream<'a>(
        &'a self,
        name: &'a str,
        arguments: &'a str,
        output: ToolStreamSink,
    ) -> ToolFuture<'a> {
        self.execute_call("", name, arguments, output)
    }

    fn publishes(&self, name: &str) -> bool {
        self.permits(name) && ToolExecutor::publishes(&self.tools, name)
    }

    fn execute_call<'a>(
        &'a self,
        call_id: &'a str,
        name: &'a str,
        arguments: &'a str,
        output: ToolStreamSink,
    ) -> ToolFuture<'a> {
        if !self.permits(name) {
            return Box::pin(
                async move { Err(format!("tool `{name}` is disabled for this session")) },
            );
        }
        if let Some(reason) = self.refusal(name) {
            return Box::pin(async move { Err(reason) });
        }
        self.tools.execute_call(call_id, name, arguments, output)
    }
}
