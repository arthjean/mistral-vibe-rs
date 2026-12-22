use super::middleware::runs_plan_agent;
use super::*;

pub(super) struct TurnTranscript {
    pub(super) store: SessionStore,
    pub(super) metadata: vibe_core::storage::SessionMetadata,
    pub(super) session_id: String,
    pub(super) messages: Vec<ModelMessage>,
}

impl LiveTurnDriver {
    pub(super) async fn system_preamble(
        &self,
        reservation: &TurnReservation,
    ) -> Result<Vec<ModelMessage>, DriverError> {
        let content = match &reservation.system_prompt {
            Some(prompt) => prompt.text.clone(),
            None if reservation.intent.headless => format!(
                "{}\n\n{}",
                self.system_prompt.trim_end(),
                vibe_core::system_prompt::HEADLESS_SECTION
            ),
            None => self.system_prompt.clone(),
        };
        let messages = vec![ModelMessage::System { content }];
        if runs_plan_agent(reservation) {
            let plan_path = self
                .plan_directory()
                .map(|directory| plan_file_path(&directory, &reservation.session_id))
                .ok_or_else(|| DriverError::Tool("plan file root is unavailable".to_owned()))?;
            if let Some(parent) = plan_path.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|error| DriverError::Tool(error.to_string()))?;
            }
            tokio::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&plan_path)
                .await
                .map_err(|error| DriverError::Tool(error.to_string()))?;
        }
        Ok(messages)
    }

    pub(super) fn open_transcript(
        &self,
        root: &Path,
        reservation: &TurnReservation,
    ) -> Result<TurnTranscript, DriverError> {
        let store = SessionStore::new(root);
        let hydrated = if let Some(selector) = &reservation.intent.resume {
            Some(
                store
                    .resume(selector, &self.system_prompt, BTreeMap::new())
                    .map_err(DriverError::Storage)?,
            )
        } else if reservation.intent.continue_session {
            Some(
                store
                    .continue_session(
                        &reservation.working_directory,
                        &self.system_prompt,
                        BTreeMap::new(),
                    )
                    .map_err(DriverError::Storage)?,
            )
        } else {
            match store.open(&reservation.session_id) {
                Ok(hydrated) => Some(hydrated),
                Err(vibe_core::storage::StorageError::SessionNotFound(_)) => None,
                Err(error) => return Err(DriverError::Storage(error)),
            }
        };
        match hydrated {
            Some(hydrated) => Ok(TurnTranscript {
                store,
                session_id: hydrated.metadata.id.clone(),
                metadata: hydrated.metadata,
                messages: hydrated.messages,
            }),
            None => {
                let metadata = store
                    .create(
                        &reservation.session_id,
                        &reservation.working_directory,
                        None,
                        crate::host::now_millis(),
                    )
                    .map_err(DriverError::Storage)?;
                Ok(TurnTranscript {
                    store,
                    metadata,
                    session_id: reservation.session_id.clone(),
                    messages: Vec::new(),
                })
            }
        }
    }
}
