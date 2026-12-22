use super::*;

impl AppServer {
    pub(crate) fn agent_workspace(&self, session: &SessionRuntime) -> WorkspaceService {
        self.workspace
            .scoped_to_agents(
                PathBuf::from(&session.working_directory),
                session.intent.trusted,
                &session.intent.add_directories,
                session.intent.project_file_trust,
                &session.intent.forced_agents,
            )
            .with_seeded_skills(self.plugin_skill_seed_of(session))
    }

    pub(crate) fn overlay_session_connectors(
        &self,
        session_id: &str,
        mcp: Option<&mut Value>,
    ) -> Option<Value> {
        let settings = self
            .workspace
            .config_snapshot()
            .map(|snapshot| crate::connector_catalog::connector_settings(&snapshot))
            .unwrap_or_default();
        let unified = self.unified_session(session_id).is_some();
        let (connector_sources, counts, load_error) = {
            let sessions = self.lock_sessions();
            let session = sessions.get(session_id)?;
            let (sources, counts) = if unified {
                session.connectors.unified_sources()
            } else {
                (
                    session.connectors.mcp_sources(&settings),
                    session.connectors.runtime_counts(),
                )
            };
            (sources, counts, session.connectors.load_error.clone())
        };
        if let Some(Value::Object(mcp)) = mcp {
            if let Some(error) = load_error {
                mcp.insert("connectorError".to_owned(), Value::String(error));
            }
            let mut replaced = Vec::new();
            if let Some(Value::Array(sources)) = mcp.get_mut("sources") {
                sources.retain(|source| {
                    let connector = source["kind"] == "connector";
                    if connector && let Some(name) = source["name"].as_str() {
                        replaced.push(name.to_owned());
                    }
                    !connector
                });
                sources.extend(connector_sources);
            }
            if let Some(Value::Object(errors)) = mcp.get_mut("discoveryErrors") {
                errors.retain(|name, _| !replaced.contains(name));
            }
        }
        Some(counts)
    }

    fn unified_tool_rows(&self, session_id: &str, snapshot: &mut serde_json::Map<String, Value>) {
        let Some(registry) = lock(&self.resources).session_tool_registry(session_id) else {
            return;
        };
        let specs = registry.list();
        if let Some(Value::Array(tools)) = snapshot.get_mut("tools") {
            tools.retain(|tool| {
                specs
                    .iter()
                    .find(|spec| tool["name"] == spec.name.as_str())
                    .is_none_or(|spec| spec.source == vibe_core::tools::ToolSource::BuiltIn)
            });
        }
        let published: Vec<(String, String)> = specs
            .iter()
            .filter(|spec| spec.source == vibe_core::tools::ToolSource::Mcp)
            .filter_map(|spec| registry.remote_origin(&spec.name))
            .map(|origin| (origin.provider, origin.remote_name))
            .collect();
        let Some(Value::Array(sources)) = snapshot
            .get_mut("mcp")
            .and_then(|mcp| mcp.get_mut("sources"))
        else {
            return;
        };
        for source in sources
            .iter_mut()
            .filter(|source| source["kind"] == "server" && source["pluginName"].is_null())
        {
            let name = source["name"].as_str().unwrap_or_default().to_owned();
            if let Some(Value::Array(rows)) = source.get_mut("tools") {
                rows.sort_by_key(|row| {
                    published
                        .iter()
                        .position(|(provider, remote)| {
                            *provider == name && row["name"] == remote.as_str()
                        })
                        .unwrap_or(usize::MAX)
                });
            }
        }
    }

    pub(crate) fn runtime_snapshot(&self, session_id: &str) -> Option<Value> {
        let mut snapshot = lock(&self.resources).runtime(session_id).ok()?;
        let (agents, active_agent, stats, context_window, pinned, hooks, plugins, tool_filters) = {
            let sessions = self.lock_sessions();
            let session = sessions.get(session_id);
            (
                session.map(|session| self.agent_workspace(session)),
                session.and_then(|session| session.intent.agent.clone()),
                public_stats(session),
                session.map_or(0, |session| session.context_window),
                session.is_some_and(|session| session.pinned_model.is_some()),
                session
                    .map(|session| session.hooks.clone())
                    .unwrap_or_default(),
                session.and_then(|session| self.plugins_of(session)),
                session.map(|session| {
                    (
                        session.intent.enabled_tools.clone(),
                        session.intent.disabled_tools.clone(),
                    )
                }),
            )
        };
        if let (Some((enabled, disabled)), Some(Value::Array(tools))) =
            (&tool_filters, snapshot.get_mut("tools"))
        {
            publish_session_tools(tools, enabled, disabled);
        }
        if let (Some(plugins), Some(mcp)) = (&plugins, snapshot.get_mut("mcp")) {
            crate::resources::overlay_plugin_sources(mcp, &plugins.mcp_sources);
        }
        if self.unified_session(session_id).is_some() {
            self.unified_tool_rows(session_id, &mut snapshot);
        }
        if let Some(counts) = self.overlay_session_connectors(session_id, snapshot.get_mut("mcp")) {
            snapshot.insert("connectors".to_owned(), counts);
        }
        let stats = priced(stats, self.workspace.active_model_pricing());
        let projection = agents
            .as_ref()
            .unwrap_or(&self.workspace)
            .runtime_projection(active_agent.as_deref());
        if let Some(Value::Array(issues)) = snapshot.get_mut("issues") {
            if let Some(plugins) = &plugins {
                let mut ordered = crate::plugins::runtime_plugin_issues(plugins);
                ordered.append(issues);
                ordered.extend(projection.issues);
                ordered.extend(hooks.issues());
                *issues = ordered;
            } else {
                let mut hook_issues: Vec<Value> = hooks.issues();
                hook_issues.append(issues);
                *issues = hook_issues;
                issues.extend(projection.issues);
            }
        }
        let mut config = projection.config;
        if pinned && let Some(fields) = config.as_object_mut() {
            fields.insert("activeModelPinned".to_owned(), json!(true));
        }
        snapshot.insert("config".to_owned(), config);
        snapshot.insert(
            "bypassToolPermissions".to_owned(),
            json!(projection.bypass_tool_permissions),
        );
        snapshot.insert(
            "experimentalHarness".to_owned(),
            json!(self.harness_selection().use_unified),
        );
        snapshot.insert("activeAgent".to_owned(), projection.active_agent);
        snapshot.insert("agents".to_owned(), Value::Array(projection.agents));
        let skills = match &plugins {
            Some(plugins) => crate::plugins::order_skill_rows(plugins, projection.skills),
            None => projection.skills,
        };
        snapshot.insert("skills".to_owned(), Value::Array(skills));
        snapshot.insert("hooksCount".to_owned(), json!(hooks.count()));
        snapshot.insert("stats".to_owned(), stats);
        snapshot.insert("contextWindow".to_owned(), json!(context_window));
        Some(Value::Object(snapshot))
    }

    pub(crate) fn stripped_history_images(&self, session_id: &str) -> usize {
        if self.workspace.active_model_supports_images() {
            return 0;
        }
        self.lock_sessions()
            .get(session_id)
            .and_then(|session| session.snapshot.as_ref())
            .map(|snapshot| {
                snapshot
                    .history
                    .iter()
                    .filter_map(|entry| match entry {
                        PublicHistoryEntry::Message { content, .. } => Some(content),
                        _ => None,
                    })
                    .flatten()
                    .filter(|block| matches!(block, PublicContentBlock::Image { .. }))
                    .count()
            })
            .unwrap_or(0)
    }

    pub(crate) fn session_log_summary(&self, session_id: &str) -> Value {
        let enabled = self.workspace.session_logging_enabled();
        if let Some(unified) = self.unified_session(session_id) {
            return unified.session_log(enabled);
        }
        let store = self.workspace.session_store();
        let (held, snapshot_title) = self
            .lock_sessions()
            .get(session_id)
            .map(|session| {
                (
                    session.persisted.clone(),
                    session
                        .snapshot
                        .as_ref()
                        .and_then(|snapshot| snapshot.title.clone()),
                )
            })
            .unwrap_or_default();
        let metadata = store
            .open(session_id)
            .ok()
            .or(held)
            .map(|hydrated| hydrated.metadata);
        let written = metadata.as_ref().filter(|metadata| {
            !self.workspace.is_draft(&metadata.id) && metadata.is_persisted(&store)
        });
        let title = metadata
            .as_ref()
            .and_then(|metadata| metadata.title.clone())
            .or(snapshot_title);
        json!({
            "enabled": enabled,
            "sessionId": metadata.as_ref().map_or(session_id, |metadata| metadata.id.as_str()),
            "persisted": written.is_some(),
            "path": written
                .map(|metadata| metadata.directory.as_str())
                .filter(|directory| !directory.is_empty())
                .map(|directory| self.workspace.session_path(directory)),
            "title": title,
            "needsInitialAutoTitle": title.is_none(),
        })
    }
}
