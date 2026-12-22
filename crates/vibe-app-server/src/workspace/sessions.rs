use super::config::config_map;
use super::*;

impl WorkspaceService {
    pub(crate) fn session_path(&self, directory: &str) -> PathBuf {
        self.paths.session_root.join(directory)
    }

    pub(crate) fn load_session(
        &self,
        session_id: &str,
    ) -> Result<HydratedSession, WorkspaceServiceError> {
        if let Some(draft) = lock(&self.drafts).get(session_id) {
            return Ok(draft.clone());
        }
        self.store.open(session_id).map_err(|error| match error {
            StorageError::SessionNotFound(_) => {
                WorkspaceServiceError::NotFound(format!("Session not found: {session_id}"))
            }
            error => storage_error(error),
        })
    }

    #[must_use]
    pub(crate) fn is_draft(&self, session_id: &str) -> bool {
        lock(&self.drafts).contains_key(session_id)
    }

    pub(crate) fn fork_draft(
        &self,
        source: &HydratedSession,
        keep_messages: usize,
    ) -> Result<HydratedSession, WorkspaceServiceError> {
        let new_id = vibe_core::session_id::rotate_session_id(&source.metadata.id);
        let draft = self.store.draft_handoff(
            source,
            &new_id,
            keep_messages,
            source.metadata.statistics.clone(),
            now_millis(),
        );
        self.continuity
            .refresh(draft.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        lock(&self.drafts).insert(new_id, draft.clone());
        Ok(draft)
    }

    pub(crate) fn publish_draft(
        &self,
        session_id: &str,
    ) -> Result<Option<HydratedSession>, WorkspaceServiceError> {
        let mut drafts = lock(&self.drafts);
        let Some(draft) = drafts.get(session_id) else {
            return Ok(None);
        };
        let published = self
            .store
            .publish_draft(draft, now_millis())
            .map_err(storage_error)?;
        drafts.remove(session_id);
        drop(drafts);
        self.continuity
            .refresh(published.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(Some(published))
    }

    pub(crate) fn truncate_session(
        &self,
        session_id: &str,
        keep_messages: usize,
    ) -> Result<HydratedSession, WorkspaceServiceError> {
        let draft = lock(&self.drafts).get(session_id).cloned();
        let hydrated = match draft {
            Some(mut draft) => {
                draft.messages.truncate(keep_messages);
                lock(&self.drafts).insert(session_id.to_owned(), draft);
                self.publish_draft(session_id)?.ok_or_else(|| {
                    WorkspaceServiceError::Storage(format!(
                        "the rewound draft `{session_id}` disappeared before it was saved"
                    ))
                })?
            }
            None => {
                let statistics = self
                    .store
                    .load(session_id)
                    .map_err(storage_error)?
                    .metadata
                    .statistics;
                self.store
                    .rewind(session_id, keep_messages, statistics, now_millis())
                    .map_err(storage_error)?
            }
        };
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(hydrated)
    }

    pub(crate) fn discard_draft(&self, session_id: &str) {
        if lock(&self.drafts).remove(session_id).is_some() {
            self.continuity.remove(session_id);
        }
    }

    pub fn update_runtime_settings(
        &self,
        session_id: &str,
        settings: &BTreeMap<String, Value>,
    ) -> Result<Option<HydratedSession>, WorkspaceServiceError> {
        if !self.persists_runtime_sessions() {
            return Ok(None);
        }
        let mut hydrated = self.store.open(session_id).map_err(storage_error)?;
        hydrated.metadata.config.extend(settings.clone());
        hydrated.metadata.updated_at_ms = now_millis();
        self.store
            .update_metadata(&hydrated.metadata)
            .map_err(storage_error)?;
        hydrated.current_config = hydrated.metadata.config.clone();
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(Some(hydrated))
    }

    pub fn create_runtime_session(
        &self,
        session_id: &str,
        working_directory: &str,
        now_ms: u64,
    ) -> Result<HydratedSession, WorkspaceServiceError> {
        match self.store.open(session_id) {
            Ok(_) => {
                return Err(WorkspaceServiceError::Storage(format!(
                    "session `{session_id}` already exists"
                )));
            }
            Err(StorageError::SessionNotFound(_)) => {}
            Err(error) => return Err(storage_error(error)),
        }
        let metadata = self
            .store
            .create(session_id, working_directory, None, now_ms)
            .map_err(storage_error)?;
        let hydrated = HydratedSession {
            metadata,
            messages: Vec::new(),
            current_config: BTreeMap::new(),
        };
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(hydrated)
    }

    pub fn update_runtime_agent(
        &self,
        session_id: &str,
        profile: &AgentProfile,
    ) -> Result<Option<HydratedSession>, WorkspaceServiceError> {
        if !self.persists_runtime_sessions() {
            return Ok(None);
        }
        self.write_session_agent(session_id, profile).map(Some)
    }

    pub fn close_saved_session(
        &self,
        session_id: &str,
        now_ms: u64,
    ) -> Result<(), WorkspaceServiceError> {
        self.discard_draft(session_id);
        match self.store.close(session_id, now_ms) {
            Ok(()) | Err(StorageError::SessionNotFound(_)) => {}
            Err(error) => return Err(storage_error(error)),
        }
        if self.session_logging.enabled
            && self
                .store
                .open(session_id)
                .is_ok_and(|hydrated| hydrated.metadata.is_persisted(&self.store))
        {
            self.store
                .record_pointer(session_id)
                .map_err(storage_error)?;
        }
        Ok(())
    }

    fn refuse_worktree_request(
        params: &BTreeMap<String, Value>,
    ) -> Result<(), WorkspaceServiceError> {
        match params.get("worktree") {
            None | Some(Value::Null) => Ok(()),
            Some(_) => Err(WorkspaceServiceError::InvalidParams(
                crate::worktrees::REOPEN_REFUSAL.to_owned(),
            )),
        }
    }

    pub(super) fn resume(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        Self::refuse_worktree_request(params)?;
        let hydrated = self
            .store
            .resume(
                required_string(params, "sessionId")?,
                optional_string(params, "systemPrompt")?.unwrap_or_default(),
                config_map(params.get("config"))?,
            )
            .map_err(|error| match error {
                StorageError::SessionNotFound(selector) => {
                    WorkspaceServiceError::NotFound(format!("Session not found: {selector}"))
                }
                other => storage_error(other),
            })?;
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(hydrated_result(
            &hydrated,
            Some(runtime_attachment(&hydrated)),
        ))
    }

    pub(super) fn continue_session(
        &self,
        params: &BTreeMap<String, Value>,
    ) -> Result<WorkspaceDispatch, WorkspaceServiceError> {
        Self::refuse_worktree_request(params)?;
        let cwd = match optional_string(params, "cwd")? {
            Some(cwd) => cwd.to_owned(),
            None => self.paths.working_directory.to_string_lossy().into_owned(),
        };
        let hydrated = self
            .store
            .continue_session(
                &cwd,
                optional_string(params, "systemPrompt")?.unwrap_or_default(),
                config_map(params.get("config"))?,
            )
            .map_err(|error| self.continuation_error(&cwd, error))?;
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(hydrated_result(
            &hydrated,
            Some(runtime_attachment(&hydrated)),
        ))
    }

    fn continuation_error(&self, cwd: &str, error: StorageError) -> WorkspaceServiceError {
        let mapped = match error {
            StorageError::NoSessions => WorkspaceServiceError::NotFound(format!(
                "No previous sessions found in {} for cwd={cwd}",
                self.paths.session_root.display()
            )),
            other => storage_error(other),
        };
        let WorkspaceServiceError::NotFound(message) = &mapped else {
            return mapped;
        };
        let managed_root = vibe_core::worktree::managed_worktrees_root(&self.paths.vibe_home);
        let standing =
            vibe_core::platform::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
        if !standing.starts_with(&managed_root) {
            return mapped;
        }
        WorkspaceServiceError::NotFound(format!(
            "{message}. This worktree has no session of its own yet: start one here, or name an \
             existing session with --resume <ID>"
        ))
    }

    pub(crate) fn fork_saved_session(
        &self,
        source: &str,
        new_id: &str,
        keep: Option<usize>,
    ) -> Result<HydratedSession, WorkspaceServiceError> {
        let stored = self.store.load(source).map_err(|error| match error {
            StorageError::SessionNotFound(_) => {
                WorkspaceServiceError::NotFound(format!("Session not found: {source}"))
            }
            error => storage_error(error),
        })?;
        let keep = keep.unwrap_or(stored.messages.len());
        let hydrated = self
            .store
            .fork_rewound(source, new_id, keep, BTreeMap::new(), now_millis())
            .map_err(storage_error)?;
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(hydrated)
    }

    pub(crate) fn clear_session(
        &self,
        source: &HydratedSession,
    ) -> Result<HydratedSession, WorkspaceServiceError> {
        let new_id = vibe_core::session_id::rotate_session_id(&source.metadata.id);
        let mut metadata = self
            .store
            .create(
                &new_id,
                &source.metadata.working_directory,
                None,
                now_millis(),
            )
            .map_err(storage_error)?;
        metadata
            .agent_profile
            .clone_from(&source.metadata.agent_profile);
        metadata.config.clone_from(&source.metadata.config);
        metadata
            .tools_available
            .clone_from(&source.metadata.tools_available);
        metadata
            .system_prompt
            .clone_from(&source.metadata.system_prompt);
        self.store
            .update_metadata(&metadata)
            .map_err(storage_error)?;
        let hydrated = HydratedSession {
            metadata,
            messages: Vec::new(),
            current_config: source.current_config.clone(),
        };
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(hydrated)
    }

    pub(super) fn set_session_agent(
        &self,
        session_id: &str,
        name: &str,
    ) -> Result<(AgentProfile, HydratedSession), WorkspaceServiceError> {
        let profile = self.agent_profile(name)?;
        let hydrated = self.write_session_agent(session_id, &profile)?;
        Ok((profile, hydrated))
    }

    fn write_session_agent(
        &self,
        session_id: &str,
        profile: &AgentProfile,
    ) -> Result<HydratedSession, WorkspaceServiceError> {
        let mut metadata = self.store.open(session_id).map_err(storage_error)?.metadata;
        metadata.agent_profile = Some(serde_json::to_value(profile)?);
        self.store
            .update_metadata(&metadata)
            .map_err(storage_error)?;
        let hydrated = self.store.open(session_id).map_err(storage_error)?;
        self.continuity
            .refresh(hydrated.clone())
            .map_err(|error| WorkspaceServiceError::Storage(error.to_string()))?;
        Ok(hydrated)
    }
}

pub(crate) fn history_entry_id(index: usize, role: &str) -> String {
    format!("history:{index}:{role}")
}

pub(crate) fn reference_message_index(messages: &[ModelMessage], index: usize) -> usize {
    if matches!(messages.first(), Some(ModelMessage::System { .. })) {
        index
    } else {
        index.saturating_add(1)
    }
}

pub(crate) fn rewind_entry_index(messages: &[ModelMessage], entry_id: &str) -> Option<usize> {
    messages
        .iter()
        .enumerate()
        .find(|(index, message)| match message {
            ModelMessage::User {
                message_id,
                injected: false,
                ..
            } => {
                message_id.clone().unwrap_or_else(|| {
                    history_entry_id(reference_message_index(messages, *index), "user")
                }) == entry_id
            }
            _ => false,
        })
        .map(|(index, _message)| index)
}

pub(super) fn hydrated_result(
    hydrated: &HydratedSession,
    attachment: Option<RuntimeAttachment>,
) -> WorkspaceDispatch {
    WorkspaceDispatch {
        result: [
            ("metadata".to_owned(), json!(hydrated.metadata)),
            ("messages".to_owned(), json!(hydrated.messages)),
            ("currentConfig".to_owned(), json!(hydrated.current_config)),
        ]
        .into_iter()
        .collect(),
        attachment,
    }
}

pub(crate) fn runtime_attachment(hydrated: &HydratedSession) -> RuntimeAttachment {
    let agent_profile: Option<AgentProfile> = hydrated
        .metadata
        .agent_profile
        .as_ref()
        .and_then(|profile| serde_json::from_value(profile.clone()).ok());
    RuntimeAttachment {
        id: hydrated.metadata.id.clone(),
        working_directory: hydrated.metadata.working_directory.clone(),
        parent_session_id: hydrated.metadata.parent_session_id.clone(),
        agent: agent_profile
            .as_ref()
            .map(|profile| profile.name.clone())
            .or_else(|| {
                hydrated
                    .metadata
                    .agent_profile
                    .as_ref()
                    .and_then(|profile| profile.get("name"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            }),
        agent_profile,
        hydrated: hydrated.clone(),
    }
}
