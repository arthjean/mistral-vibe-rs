use super::*;

pub(super) struct Retired {
    pub(super) session_id: String,
    working_directory: PathBuf,
    unstarted_worktree: bool,
    scratchpad: Option<Arc<Scratchpad>>,
}

impl Retired {
    pub(super) fn of(session: &mut SessionRuntime) -> Self {
        let unstarted_worktree =
            session.created_worktree.is_some() && session.latest_turn.is_none();
        if unstarted_worktree {
            session.release_workspace();
        }
        Self {
            session_id: session.id.clone(),
            working_directory: PathBuf::from(&session.working_directory),
            unstarted_worktree,
            scratchpad: session.scratchpad.take(),
        }
    }
}

impl ServerConnection {
    pub(super) fn record_tool_surface_diagnostics(
        &self,
        intent: &SessionIntent,
        tools: &ToolRegistry,
    ) {
        let mut issues = Vec::new();
        for entry in NameFilter::new(&intent.enabled_tools).invalid() {
            issues.push(format!(
                "enabled_tools entry `{entry}` is not a valid regular expression and is ignored"
            ));
        }
        for entry in NameFilter::new(&intent.disabled_tools).invalid() {
            issues.push(format!(
                "disabled_tools entry `{entry}` is not a valid regular expression and is ignored"
            ));
        }
        for name in tools.withheld() {
            issues.push(format!(
                "tool `{name}` is withheld: its runtime prerequisite is missing"
            ));
        }
        if issues.is_empty() {
            return;
        }
        let mut resources = lock(&self.server.resources);
        for issue in issues {
            resources.record_diagnostic(CONFIG_FILE_LABEL, &issue);
        }
    }

    pub(super) fn record_skill_diagnostics(&self) {
        let issues = self.server.workspace.skill_issues();
        if issues.is_empty() {
            return;
        }
        let mut resources = lock(&self.server.resources);
        for (file, message) in issues {
            resources.record_diagnostic_once(&file, &message);
        }
    }

    pub(super) fn session_start(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.start_session(request))
    }

    fn start_session(&mut self, request: ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let mut params = from_params::<SessionStartParams>(&request.params)?;
        let (session_id, state, mcp_configs) = self.start_in_worktree(&mut params)?;
        let mut batch = success_batch(request.id, result_map([("state", state)]));
        batch.outbound.extend(self.attachment_frames(&session_id));
        if !mcp_configs.is_empty() {
            batch.deferred.push(DeferredWork::ConfigureMcp {
                session_id,
                configs: mcp_configs,
            });
        }
        Ok(batch)
    }

    pub(in crate::server) fn start_in_worktree(
        &mut self,
        params: &mut SessionStartParams,
    ) -> Result<(String, Value, Vec<McpServerConfig>), ProtocolFault> {
        let mut resolution = self.resolve_worktree(params)?;
        self.open_resolved_session(params, &mut resolution)
            .inspect_err(|_| self.undo_worktree(&resolution))
    }

    pub(crate) fn session_worktrees(&self) -> SessionWorktrees {
        SessionWorktrees::new(self.server.workspace.managed_worktrees())
    }

    pub(crate) fn resolve_worktree(
        &self,
        params: &mut SessionStartParams,
    ) -> Result<WorktreeResolution, ProtocolFault> {
        let Some(input) = params.worktree.take() else {
            return Ok(WorktreeResolution::default());
        };
        if params.resume.is_some() || params.continue_session {
            return Err(ProtocolFault::invalid_params(worktrees::REOPEN_REFUSAL));
        }
        let provider = self.server.utility_provider.clone();
        let launch = self.launch.clone();
        let resolution = worktrees::resolve(
            Some(&input),
            params.working_directory.as_deref(),
            &self.session_worktrees(),
            |prompt| {
                naming_model::suggest_worktree_name_blocking(
                    prompt,
                    provider.as_deref(),
                    launch.as_ref(),
                )
            },
        )
        .map_err(|error| ProtocolFault::invalid_params(error.to_string()))?;
        if let Some(cwd) = &resolution.cwd {
            params.add_directories = worktrees::moved_roots(
                cwd,
                params.working_directory.as_deref(),
                &params.add_directories,
            );
            params.working_directory = Some(cwd.clone());
        }
        Ok(resolution)
    }

    fn undo_worktree(&self, resolution: &WorktreeResolution) {
        let Some(note) = self.session_worktrees().cleanup(
            resolution.prepared.as_ref(),
            resolution.pending_hold.as_ref(),
        ) else {
            return;
        };
        lock(&self.server.resources).record_diagnostic(worktrees::WORKTREE_LABEL, &note);
    }

    fn open_resolved_session(
        &mut self,
        params: &SessionStartParams,
        resolution: &mut WorktreeResolution,
    ) -> Result<(String, Value, Vec<McpServerConfig>), ProtocolFault> {
        let started = std::time::Instant::now();
        let opening = self.open_session(params)?;
        let lease = self.server.acquire_lease(&opening.session_id)?;
        let lifecycle = self.session_worktrees();
        if opening.persisted.is_some() {
            lifecycle
                .restore(Path::new(&opening.working_directory))
                .map_err(|error| ProtocolFault::invalid_params(error.to_string()))?;
        }
        if resolution.cwd.is_none() {
            resolution.pending_hold =
                lifecycle.hold_for_attachment(Path::new(&opening.working_directory));
        }
        let held_directory = PathBuf::from(&opening.working_directory);
        let mcp_configs = self.server.workspace.mcp_servers_for_session(
            Path::new(&opening.working_directory),
            opening.intent.trusted,
            &params.mcp_servers,
        )?;
        let SessionOpening {
            session_id,
            working_directory,
            created_at,
            updated_at,
            aliases,
            snapshot,
            mut persisted,
            agent_profile,
            should_persist_agent,
            intent,
        } = opening;
        let permission_store = PermissionStore::default()
            .with_tool_config(self.server.workspace.tool_config())
            .with_allowlist_persistence(self.server.workspace.allowlist_persistence());
        let tools = ToolRegistry::default();
        permission_store
            .try_replace_rules_with_rationale_prefix(
                "agent-profile:",
                intent.agent_permission_rules.clone(),
            )
            .map_err(|error| ProtocolFault::internal(error.to_string()))?;
        if intent.trusted && Workspace::open(&working_directory).is_ok() {
            permission_store
                .try_set_trust(
                    &working_directory,
                    TrustDecision::SessionTrusted,
                    TrustRootKind::Workspace,
                )
                .map_err(|error| ProtocolFault::invalid_params(error.to_string()))?;
        }
        self.server.open_session_plugins(
            &session_id,
            Path::new(&working_directory),
            intent.trusted,
            &intent.add_directories,
            &mcp_configs,
        );
        let scratchpad = self.server.open_scratchpad(&session_id);
        let review = self.server.register_workspace_tools(
            &session_id,
            &working_directory,
            &permission_store,
            &tools,
            &intent,
            scratchpad.as_deref(),
            None,
        )?;
        self.server
            .session_tool_factory
            .register(&session_id, &tools)
            .map_err(ProtocolFault::internal)?;
        self.record_tool_surface_diagnostics(&intent, &tools);
        self.record_skill_diagnostics();
        if persisted.is_none()
            && self.server.workspace.persists_runtime_sessions()
            && !self.server.harness_selection().use_unified
        {
            persisted = Some(self.server.workspace.create_runtime_session(
                &session_id,
                &working_directory,
                created_at,
            )?);
        }
        if should_persist_agent
            && !self.server.harness_selection().use_unified
            && let Some(hydrated) = self
                .server
                .workspace
                .update_runtime_agent(&session_id, &agent_profile)?
        {
            persisted = Some(hydrated);
        }
        let mut sessions = self.server.lock_sessions();
        if sessions.contains(&session_id) {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Session already exists",
            ));
        }
        let project_trusted = intent.trusted;
        let mut session = SessionRuntime::new(
            session_id.clone(),
            working_directory.clone(),
            intent,
            permission_store.clone(),
            tools.clone(),
            review,
            created_at,
        );
        session.scratchpad = scratchpad;
        session.updated_at = updated_at;
        session.snapshot = snapshot;
        session.aliases = aliases;
        if let Some(hydrated) = &persisted {
            session.stats = crate::server::runtime::SessionStats::restored(hydrated);
            session.bumped_at = hydrated
                .metadata
                .bumped_at
                .as_deref()
                .and_then(vibe_core::time::parse_iso_millis);
            session.pinned_model = hydrated
                .metadata
                .config
                .get("active_model")
                .and_then(Value::as_str)
                .filter(|alias| !alias.is_empty())
                .map(ToOwned::to_owned);
        }
        session.persisted = persisted;
        session.agent_summary = Some(crate::workspace::agent_summary(&agent_profile));
        session.context_window = self.server.workspace.context_window();
        session.pricing = self.server.workspace.active_model_pricing();
        session.active_model_alias = self.server.workspace.active_model_alias();
        session.displayed_workdir = self.server.workspace.displayed_workdir();
        session.compaction = self.server.workspace.compaction_settings();
        session.hooks = self.server.workspace.session_hooks(
            Path::new(&session.working_directory),
            session.intent.trusted,
            &session.intent.add_directories,
        );
        session.created_worktree = resolution.created().cloned();
        session.auto_title = matches!(
            self.entrypoint,
            ClientEntrypoint::Cli | ClientEntrypoint::Desktop
        ) && self.server.workspace.session_logging().generate_titles;
        sessions.insert(session);
        lease.keep();
        self.server.open_session_resources(
            &mut sessions,
            ResourceSession {
                session_id: session_id.clone(),
                generation: 1,
                working_directory,
                project_trusted,
                policy: permission_store,
                tools,
            },
        )?;
        self.attached_sessions.insert(session_id.clone());
        self.server.bind_plugin_mcp(&session_id);
        let state = sessions
            .get(&session_id)
            .map(public_session_state)
            .unwrap_or(Value::Null);
        drop(sessions);
        self.server.start_registry_sync(&session_id);
        let elapsed = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        lock(&self.server.resources).record_init_duration(&session_id, elapsed);
        let pending_hold = resolution.pending_hold.take();
        if let Err(error) = lifecycle.hold(&held_directory, &session_id, pending_hold.as_ref()) {
            observability::log(
                LogLevel::Warning,
                &format!("Failed to hold the worktree of session {session_id}: {error}"),
            );
        }
        if self.root.is_none() {
            self.root = Some(session_id.clone());
        }
        Ok((session_id, state, mcp_configs))
    }

    fn open_session(&self, params: &SessionStartParams) -> Result<SessionOpening, ProtocolFault> {
        if !(1..=500).contains(&params.history_limit) {
            return Err(ProtocolFault::invalid_params(
                "historyLimit must be between 1 and 500",
            ));
        }
        let max_price_micros = match params.max_price {
            Some(price) => price_dollars_to_micros(price)
                .map(|value| params.max_price_micros.or(Some(value)))
                .ok_or_else(|| {
                    ProtocolFault::invalid_params("maxPrice must be a finite non-negative number")
                })?,
            None => params.max_price_micros,
        };
        if self.server.harness_selection().use_unified
            && params.max_turns.is_some_and(|turns| turns < 0)
        {
            return Err(ProtocolFault::from(ParamsRejection::with_issues(vec![
                InvalidParamsIssue {
                    path: vec![PathSegment::Field("max_iterations".to_owned())],
                    message: "Input should be greater than 0".to_owned(),
                },
            ])));
        }
        let requested_working_directory = params
            .working_directory
            .clone()
            .unwrap_or_else(|| ".".to_owned());
        let attachment = self.attach_saved_session(params, &requested_working_directory)?;
        let session_id = attachment
            .as_ref()
            .map(|attachment| attachment.id.clone())
            .or_else(|| params.session_id.clone())
            .unwrap_or_else(vibe_core::session_id::uuid_v4);
        let working_directory = attachment
            .as_ref()
            .map(|attachment| attachment.working_directory.clone())
            .unwrap_or(requested_working_directory);
        let created_at = attachment
            .as_ref()
            .map(|attachment| attachment.hydrated.metadata.created_at_ms)
            .filter(|timestamp| *timestamp != 0)
            .unwrap_or_else(now_millis);
        let aliases = [params.session_id.as_deref(), params.resume.as_deref()]
            .into_iter()
            .flatten()
            .filter(|alias| *alias != session_id)
            .map(ToOwned::to_owned)
            .collect();
        let attachment_agent = attachment
            .as_ref()
            .and_then(|attachment| attachment.agent.clone());
        let selected_agent = match params.agent.clone().or(attachment_agent) {
            Some(agent) => agent,
            None => self.server.workspace.default_agent_name()?,
        };
        let saved_profile = params
            .agent
            .is_none()
            .then(|| {
                attachment
                    .as_ref()
                    .and_then(|attachment| attachment.agent_profile.clone())
            })
            .flatten();
        let (trusted, project_file_trust) = self
            .server
            .session_trust(Path::new(&working_directory), params.trusted);
        let mut forced_agents = Vec::new();
        let agent_profile = match saved_profile {
            Some(profile) => profile,
            None => {
                let (profile, forced) = self
                    .server
                    .workspace
                    .scoped_to_agents(
                        PathBuf::from(&working_directory),
                        trusted,
                        &params.add_directories,
                        project_file_trust,
                        &[],
                    )
                    .initial_agent(&selected_agent)?;
                if forced {
                    forced_agents.push(profile.name.clone());
                }
                profile
            }
        };
        let (config_enabled_tools, config_disabled_tools) = self
            .server
            .workspace
            .tool_filters_for_session(Path::new(&working_directory), trusted)?;
        let mut disabled_tools = config_disabled_tools;
        disabled_tools.extend(params.disabled_tools.clone());
        disabled_tools.sort();
        disabled_tools.dedup();
        let mut intent = SessionIntent {
            add_directories: params.add_directories.clone(),
            trusted,
            agent: Some(selected_agent),
            tool_filters: params.tool_filters.clone(),
            enabled_tools: params.enabled_tools.clone().unwrap_or(config_enabled_tools),
            disabled_tools,
            requested_enabled_tools: Vec::new(),
            requested_disabled_tools: Vec::new(),
            client_enabled_tools: params.enabled_tools.clone(),
            client_disabled_tools: params.disabled_tools.clone(),
            agent_permission_rules: Vec::new(),
            mcp_servers: params.mcp_servers.clone(),
            model: params.model.clone(),
            max_turns: params.max_turns,
            max_tokens: params.max_tokens,
            max_price_micros,
            mode: params.mode.clone(),
            thinking: params.thinking,
            reasoning_effort: params.reasoning_effort.clone(),
            auto_approve: params.auto_approve,
            headless: params.headless,
            requested_auto_approve: params.auto_approve,
            approval: AgentApproval::Prompt,
            system_prompt_id: None,
            project_file_trust,
            resume: attachment
                .as_ref()
                .map(|attachment| attachment.id.clone())
                .or_else(|| params.resume.clone()),
            continue_session: params.continue_session && attachment.is_none(),
            forced_agents,
        };
        intent
            .requested_enabled_tools
            .clone_from(&intent.enabled_tools);
        intent
            .requested_disabled_tools
            .clone_from(&intent.disabled_tools);
        apply_agent_profile_settings(&mut intent, &agent_profile);
        Ok(SessionOpening {
            should_persist_agent: attachment.is_none() || params.agent.is_some(),
            updated_at: attachment
                .as_ref()
                .map(|attachment| attachment.hydrated.metadata.updated_at_ms)
                .filter(|timestamp| *timestamp != 0)
                .unwrap_or(created_at),
            snapshot: attachment.as_ref().map(|attachment| {
                let mut snapshot = persisted_projection(
                    &attachment.hydrated,
                    params.history_limit,
                    &working_directory,
                );
                let mut checkpoint = resume_checkpoint(&snapshot.session_id);
                if let Some(last) = snapshot
                    .history
                    .last()
                    .map(|entry| entry.metadata().created_at)
                {
                    let metadata = checkpoint.metadata_mut();
                    metadata.created_at = metadata.created_at.max(last.saturating_add(1));
                    metadata.updated_at = metadata.created_at;
                }
                snapshot.history.push(checkpoint);
                let excess = snapshot
                    .history
                    .len()
                    .saturating_sub(usize::from(params.history_limit));
                snapshot.history.drain(..excess);
                snapshot
            }),
            persisted: attachment.map(|attachment| attachment.hydrated),
            session_id,
            working_directory,
            created_at,
            aliases,
            agent_profile,
            intent,
        })
    }

    fn attach_saved_session(
        &self,
        params: &SessionStartParams,
        requested_working_directory: &str,
    ) -> Result<Option<RuntimeAttachment>, ProtocolFault> {
        let (method, selector) = if let Some(selector) = params.resume.as_deref() {
            ("session/resume", ("sessionId", json!(selector)))
        } else if params.continue_session {
            (
                "session/continue",
                ("cwd", json!(requested_working_directory)),
            )
        } else {
            return Ok(None);
        };
        Ok(self
            .server
            .workspace
            .dispatch(
                method,
                &result_map([selector, ("systemPrompt", json!("")), ("config", json!({}))]),
            )?
            .attachment)
    }

    pub(super) fn session_close(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.close_session(request))
    }

    pub(super) fn release_retired(&self, retired: Retired) {
        let Retired {
            session_id,
            working_directory,
            unstarted_worktree,
            scratchpad,
        } = retired;
        self.server.release_lease(&session_id);
        drop(scratchpad);
        let lifecycle = self.session_worktrees();
        if !unstarted_worktree {
            lifecycle.release(&working_directory, &session_id);
            return;
        }
        let Some(held) = ManagedWorktree::at(lifecycle.managed(), &working_directory) else {
            return;
        };
        if let Err(error) = held.release(Some(&session_id)) {
            observability::log(
                LogLevel::Warning,
                &format!("Failed to roll back the worktree of an unstarted session: {error}"),
            );
        }
    }

    fn close_session(&mut self, request: ServerRequest) -> Result<DispatchBatch, ProtocolFault> {
        let params = from_params::<SessionParams>(&request.params)?;
        if let Some(batch) = self.attachment_error(request.id.clone(), &params.session_id) {
            return Ok(batch);
        }
        let mut sessions = self.server.lock_sessions();
        let key = sessions
            .key(&params.session_id)
            .map(ToOwned::to_owned)
            .ok_or_else(|| session_missing("Session not found"))?;
        let session = sessions
            .get_mut(&key)
            .ok_or_else(|| session_missing("Session not found"))?;
        if session.compaction_pending {
            return Err(ProtocolFault::new(
                ProtocolErrorCode::Conflict,
                "Cannot close while compaction is active",
            ));
        }
        let canonical_session_id = session.id.clone();
        self.server
            .workspace
            .close_saved_session(&canonical_session_id, now_millis())?;
        self.server.spawn_vibe_code_reset(&canonical_session_id);
        let active_turn = session.active_turn.clone();
        session.status = SessionStatus::Closed;
        session.updated_at = now_millis();
        cancel_pending_callback(session, "Session was closed");
        let closed_status = session_updated_frame(session);
        if self.attached_sessions.remove(&key) {
            session.attachments = session.attachments.saturating_sub(1);
        }
        let session_id = canonical_session_id;
        self.server.forget_session_plugins(session);
        let resource_generation = session.resource_generation;
        let retired = Retired::of(session);
        drop(sessions);
        if self.root.as_deref() == Some(key.as_str()) {
            self.root = None;
        }
        self.release_retired(retired);
        lock(&self.server.resources).close_session(&session_id);
        self.state = ConnectionState::Closed;
        let mut deferred = active_turn
            .map(|turn_id| DeferredWork::InterruptTurn {
                session_id: session_id.clone(),
                turn_id,
            })
            .into_iter()
            .collect::<Vec<_>>();
        if self.server.resource_backend.is_some() {
            deferred.push(DeferredWork::CloseResources {
                session_id: session_id.clone(),
                generation: resource_generation,
            });
        }
        Ok(DispatchBatch {
            outbound: vec![success_bytes(request.id, BTreeMap::new()), closed_status],
            deferred,
            close_after_flush: true,
        })
    }

    pub(super) fn session_settings_update(&mut self, request: ServerRequest) -> DispatchBatch {
        let params = match from_params::<SessionSettingsUpdateParams>(&request.params) {
            Ok(params) => params,
            Err(rejection) => {
                return invalid_params_batch(request.id, rejection);
            }
        };
        self.write_session_settings(request.id, params.into())
    }

    pub(super) fn session_overrides_write(&mut self, request: ServerRequest) -> DispatchBatch {
        let params = match from_params::<SessionOverridesWriteParams>(&request.params) {
            Ok(params) => params,
            Err(rejection) => {
                return invalid_params_batch(request.id, rejection);
            }
        };
        self.write_session_settings(request.id, params.into())
    }

    pub(super) fn write_session_settings(
        &mut self,
        request_id: RequestId,
        params: SessionSettings,
    ) -> DispatchBatch {
        let id = request_id.clone();
        answered(id, self.apply_session_settings(request_id, params))
    }

    fn apply_session_settings(
        &mut self,
        request_id: RequestId,
        params: SessionSettings,
    ) -> Result<DispatchBatch, ProtocolFault> {
        params.validate()?;
        if let Some(batch) = self.attachment_error(request_id.clone(), &params.session_id) {
            return Ok(batch);
        }
        let canonical_session_id = {
            let sessions = self.server.lock_sessions();
            let session = sessions
                .get(&params.session_id)
                .ok_or_else(|| session_missing("Session was not found"))?;
            if params.auto_approve.is_some() && session.active_turn.is_some() {
                return Err(ProtocolFault::new(
                    ProtocolErrorCode::Conflict,
                    "autoApprove can only change while the session is idle",
                ));
            }
            session.id.clone()
        };
        let approval_changed = params.auto_approve.is_some();
        let persisted = if self.server.unified_session(&canonical_session_id).is_some() {
            None
        } else {
            self.server
                .workspace
                .update_runtime_settings(&canonical_session_id, &params.entries())?
        };
        let mut sessions = self.server.lock_sessions();
        let session = sessions
            .get_mut(&params.session_id)
            .ok_or_else(|| session_missing("Session was not found"))?;
        params.apply(&mut session.intent);
        if let Some(persisted) = persisted {
            session.persisted = Some(persisted);
        }
        session.updated_at = now_millis();
        drop(sessions);
        if approval_changed {
            self.server
                .refresh_session_workspace_tools(&canonical_session_id)?;
        }
        Ok(success_batch(request_id, BTreeMap::new()))
    }

    pub(super) fn session_compact_start(&mut self, request: ServerRequest) -> DispatchBatch {
        let id = request.id.clone();
        answered(id, self.start_session_compaction(request))
    }

    fn start_session_compaction(
        &mut self,
        request: ServerRequest,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let params = from_params::<SessionCompactParams>(&request.params)?;
        if let Some(batch) = self.attachment_error(request.id.clone(), &params.session_id) {
            return Ok(batch);
        }
        let canonical_session_id = {
            let mut sessions = self.server.lock_sessions();
            let session = sessions
                .get_mut(&params.session_id)
                .ok_or_else(|| session_missing("Session was not found"))?;
            if session.active_turn.is_some()
                || session.compaction_pending
                || session.teleport_operation.is_some()
            {
                return Err(ProtocolFault::new(
                    ProtocolErrorCode::Conflict,
                    "Cannot compact while the session has active work",
                ));
            }
            if session.status == SessionStatus::Closed {
                return Err(ProtocolFault::new(
                    ProtocolErrorCode::Conflict,
                    "Cannot compact a closed session",
                ));
            }
            session.compaction_pending = true;
            session.updated_at = now_millis();
            (session.id.clone(), session.working_directory.clone())
        };
        let (canonical_session_id, working_directory) = canonical_session_id;
        Ok(DispatchBatch {
            outbound: Vec::new(),
            deferred: vec![DeferredWork::CompactSession {
                request_id: request.id,
                session_id: canonical_session_id,
                working_directory,
                extra_instructions: params.extra_instructions,
            }],
            close_after_flush: false,
        })
    }
}

fn resume_checkpoint(session_id: &str) -> vibe_core::events::PublicHistoryEntry {
    checkpoint_entry(
        session_id,
        "resume",
        "Picked up where the session left off",
        Value::Null,
    )
}
