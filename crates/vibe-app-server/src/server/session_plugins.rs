use super::*;

impl AppServer {
    #[must_use]
    pub fn session_plugins(&self, session_id: &str) -> Option<Arc<crate::plugins::SessionPlugins>> {
        let table = lock(&self.session_plugins);
        if let Some(plugins) = table.get(session_id) {
            return Some(plugins.clone());
        }
        drop(table);
        let key = self.lock_sessions().key(session_id)?.to_owned();
        lock(&self.session_plugins).get(&key).cloned()
    }

    pub(crate) fn plugins_of(
        &self,
        session: &SessionRuntime,
    ) -> Option<Arc<crate::plugins::SessionPlugins>> {
        let table = lock(&self.session_plugins);
        std::iter::once(&session.id)
            .chain(session.aliases.iter())
            .find_map(|id| table.get(id).cloned())
    }

    pub(crate) fn set_session_plugins(
        &self,
        session_id: &str,
        plugins: crate::plugins::SessionPlugins,
    ) {
        lock(&self.session_plugins).insert(session_id.to_owned(), Arc::new(plugins));
    }

    pub(crate) fn open_session_plugins(
        &self,
        session_id: &str,
        working_directory: &std::path::Path,
        project_trusted: bool,
        add_directories: &[String],
        mcp_configs: &[vibe_core::mcp::McpServerConfig],
    ) {
        if !self.harness_selection().use_unified || lock(&self.pluginless).contains(session_id) {
            return;
        }
        let sources = self.workspace.plugin_sources(
            working_directory,
            project_trusted,
            add_directories,
            mcp_configs
                .iter()
                .map(|config| config.alias.clone())
                .collect(),
        );
        if let Some(plugins) = crate::plugins::start_discovering(&sources, session_id) {
            self.set_session_plugins(session_id, plugins);
        }
    }

    pub(crate) fn bind_no_plugins(&self, session_id: &str) {
        lock(&self.pluginless).insert(session_id.to_owned());
    }

    pub(crate) fn reload_session_plugins(
        &self,
        session_id: &str,
        previous: &crate::plugins::SessionPlugins,
    ) -> Result<Arc<crate::plugins::SessionPlugins>, ServerError> {
        let (key, working_directory, trusted, add_directories) = {
            let sessions = self.lock_sessions();
            let key = sessions
                .key(session_id)
                .ok_or_else(|| ServerError::SessionNotFound(session_id.to_owned()))?
                .to_owned();
            let session = sessions
                .get(&key)
                .ok_or_else(|| ServerError::SessionNotFound(session_id.to_owned()))?;
            (
                key,
                PathBuf::from(&session.working_directory),
                session.intent.trusted,
                session.intent.add_directories.clone(),
            )
        };
        let configured = self
            .workspace
            .mcp_servers_for_session(&working_directory, trusted, &[])
            .unwrap_or_default();
        let sources = self.workspace.plugin_sources(
            &working_directory,
            trusted,
            &add_directories,
            configured
                .iter()
                .map(|config| config.alias.clone())
                .collect(),
        );
        let reloaded = crate::plugins::reload_discovering(&sources, &key, previous)
            .ok_or_else(|| ServerError::Resource("the plugin rescan could not run".to_owned()))?;
        let reloaded = Arc::new(reloaded);
        {
            let mut sessions = self.lock_sessions();
            if let Some(session) = sessions.get_mut(&key) {
                let mut map = lock(&self.session_plugins);
                map.insert(key.clone(), reloaded.clone());
                map.insert(session.id.clone(), reloaded.clone());
                drop(map);
                session.system_prompt = None;
            }
        }
        self.bind_plugin_mcp(&key);
        self.refresh_session_workspace_tools(session_id)?;
        Ok(reloaded)
    }

    pub(crate) fn bind_plugin_mcp(&self, session_id: &str) {
        let sources = lock(&self.session_plugins)
            .get(session_id)
            .map(|plugins| plugins.mcp_sources.clone());
        if let (Some(sources), Some(backend)) = (sources, &self.resource_backend) {
            backend.set_plugin_mcp(session_id, sources);
        }
        let environment = lock(&self.session_plugins)
            .get(session_id)
            .map(|plugins| plugins.runtime_environment.clone());
        if let Some(environment) = environment {
            self.shell_tools
                .set_session_environment(session_id, environment);
        }
    }

    pub(crate) fn forget_session_plugins(&self, session: &SessionRuntime) {
        let mut map = lock(&self.session_plugins);
        map.remove(&session.id);
        for alias in &session.aliases {
            map.remove(alias);
        }
    }

    pub(crate) fn rekey_session_plugins(&self, session: &SessionRuntime) {
        let Some(plugins) = self.plugins_of(session) else {
            return;
        };
        lock(&self.session_plugins)
            .entry(session.id.clone())
            .or_insert(plugins);
    }

    pub(crate) fn plugin_skill_seed(
        &self,
        session_id: &str,
    ) -> Option<Arc<BTreeMap<String, vibe_core::extensions::SkillDefinition>>> {
        let plugins = lock(&self.session_plugins).get(session_id).cloned()?;
        Some(skill_seed(&plugins))
    }

    pub(crate) fn plugin_skill_seed_of(
        &self,
        session: &SessionRuntime,
    ) -> Option<Arc<BTreeMap<String, vibe_core::extensions::SkillDefinition>>> {
        self.plugins_of(session).map(|plugins| skill_seed(&plugins))
    }
}

fn skill_seed(
    plugins: &crate::plugins::SessionPlugins,
) -> Arc<BTreeMap<String, vibe_core::extensions::SkillDefinition>> {
    Arc::new(
        plugins
            .materialized
            .resolution
            .skills
            .iter()
            .map(|(alias, skill)| (alias.clone(), skill.clone()))
            .collect(),
    )
}
