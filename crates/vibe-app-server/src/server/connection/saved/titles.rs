use super::*;

impl ServerConnection {
    pub(super) fn rename_session(
        &self,
        request: &ServerRequest,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let RenameParams { session_id, title } =
            wire_validation::validate_params(&request.method, &request.params).map_err(rejected)?;
        let store = self.store();
        let live = self.root_id().as_deref() == Some(session_id.as_str());
        let metadata = if live {
            rename_live(&store, &session_id, &title)
        } else {
            store.update_title(&session_id, &title)
        }
        .map_err(|error| match error {
            StorageError::InvalidTitle => {
                ProtocolFault::plain(ProtocolErrorCode::InvalidParams, error.to_string())
            }
            StorageError::SessionNotFound(_) | StorageError::InvalidSessionId(_) => {
                not_found(&session_id)
            }
            error => storage_fault(error),
        })?;
        if live && let Some(session) = self.server.lock_sessions().get_mut(&session_id) {
            if let Some(snapshot) = session.snapshot.as_mut() {
                snapshot.title.clone_from(&metadata.title);
            }
            if let Some(persisted) = session.persisted.as_mut() {
                persisted.metadata.title.clone_from(&metadata.title);
                persisted
                    .metadata
                    .title_source
                    .clone_from(&metadata.title_source);
            }
        }
        let updated_at = metadata
            .is_persisted(&store)
            .then(|| metadata.end_time.clone())
            .flatten();
        Ok(success_batch(
            request.id.clone(),
            result_map([
                ("title", json!(metadata.title)),
                ("updatedAt", json!(updated_at)),
                ("lastEventId", Value::Null),
            ]),
        ))
    }

    pub(super) fn read_session_log(
        &self,
        request: &ServerRequest,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let params =
            wire_validation::validate_params::<SessionParams>(&request.method, &request.params);
        if self.root_key().is_none() {
            return Err(ProtocolFault::plain(ProtocolErrorCode::Conflict, NO_ROOT));
        }
        let session_id = self.require_root(&params.map_err(rejected)?.session_id)?;
        Ok(success_batch(
            request.id.clone(),
            result_map([("log", self.server.session_log_summary(&session_id))]),
        ))
    }
}

fn rename_live(
    store: &SessionStore,
    session_id: &str,
    title: &str,
) -> Result<vibe_core::storage::SessionMetadata, StorageError> {
    let title = title.trim();
    if title.is_empty() {
        return Err(StorageError::InvalidTitle);
    }
    let mut metadata = store.open(session_id)?.metadata;
    metadata.title = Some(title.to_owned());
    "manual".clone_into(&mut metadata.title_source);
    store.update_metadata(&metadata)?;
    Ok(metadata)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameParams {
    session_id: String,
    title: String,
}
