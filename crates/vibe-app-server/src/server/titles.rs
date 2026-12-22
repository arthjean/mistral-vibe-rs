use super::*;
use vibe_core::events::{NoticeDetail, PublicEntryMetadata, PublicHistoryEntry, PublicNoticeLevel};
use vibe_core::session_title::{DISABLE_ENVIRONMENT, TitleTicket};

pub(crate) struct TitleJob {
    pub(crate) session_id: String,
    pub(crate) messages: Vec<ModelMessage>,
    pub(crate) previous_title: Option<String>,
    ticket: TitleTicket,
}

impl AppServer {
    pub(crate) fn session_titles_itself(&self, session_id: &str) -> bool {
        if std::env::var(DISABLE_ENVIRONMENT).is_ok_and(|value| value == "1") {
            return false;
        }
        self.lock_sessions()
            .get(session_id)
            .is_some_and(|session| session.auto_title)
    }

    pub(crate) fn title_job(
        &self,
        session_id: &str,
        periodic: bool,
        turn_completing: bool,
    ) -> Option<(TitleJob, Vec<u8>)> {
        if std::env::var(DISABLE_ENVIRONMENT).is_ok_and(|value| value == "1")
            || !self.workspace.session_logging().enabled
        {
            return None;
        }
        let store = self.workspace.session_store();
        let mut sessions = self.lock_sessions();
        let session = sessions.get_mut(session_id)?;
        if !session.auto_title || session.title_in_flight {
            return None;
        }
        let hydrated = store.open(&session.id).ok()?;
        if hydrated.metadata.title_source == "manual" {
            return None;
        }
        let ticket = session
            .title_cadence
            .begin_if_due(periodic, turn_completing)?;
        session.title_in_flight = true;
        let started = background_snapshot(session);
        Some((
            TitleJob {
                session_id: session.id.clone(),
                messages: hydrated.messages,
                previous_title: hydrated.metadata.title,
                ticket,
            },
            started,
        ))
    }

    pub(crate) fn land_title(&self, job: TitleJob, title: Option<String>) -> Vec<Vec<u8>> {
        let mut sessions = self.lock_sessions();
        let Some(session) = sessions.get_mut(&job.session_id) else {
            return Vec::new();
        };
        if session.id != job.session_id || !session.title_in_flight {
            return Vec::new();
        }
        session.title_in_flight = false;
        let mut frames = self.title_frames(session, job, title);
        frames.push(background_snapshot(session));
        frames
    }

    fn title_frames(
        &self,
        session: &mut SessionRuntime,
        job: TitleJob,
        title: Option<String>,
    ) -> Vec<Vec<u8>> {
        let Some(title) = title else {
            session.title_cadence.restore(job.ticket);
            return Vec::new();
        };
        let store = self.workspace.session_store();
        let Ok(mut hydrated) = store.open(&job.session_id) else {
            return Vec::new();
        };
        if !matches!(
            store.refresh_auto_title(&mut hydrated.metadata, &title),
            Ok(true)
        ) {
            return Vec::new();
        }
        if let Some(snapshot) = session.snapshot.as_mut() {
            snapshot.title = Some(title.clone());
        }
        if let Some(persisted) = session.persisted.as_mut() {
            persisted.metadata.title = Some(title.clone());
            "auto".clone_into(&mut persisted.metadata.title_source);
        }
        let now = now_millis();
        let entry = PublicHistoryEntry::Notice {
            metadata: PublicEntryMetadata {
                input_entry_id: None,
                id: vibe_core::session_id::uuid_v4(),
                session_id: job.session_id.clone(),
                turn_id: None,
                created_at: now,
                updated_at: now,
                generation_status: vibe_core::events::PublicEntryGenerationStatus::Completed,
                related_entry_id: None,
            },
            level: PublicNoticeLevel::Info,
            message: "Session title updated".to_owned(),
            detail: NoticeDetail::SessionTitleUpdated {
                title: title.clone(),
            },
        };
        vec![
            encode_notification(
                "session/updated",
                result_map([
                    ("eventId", json!(0)),
                    ("sessionId", json!(job.session_id)),
                    (
                        "patch",
                        json!([{"op": "replace", "path": "/title", "value": title}]),
                    ),
                    ("emittedAt", json!(now)),
                ]),
            ),
            encode_notification(
                "history/entryAdded",
                result_map([
                    ("eventId", json!(0)),
                    ("sessionId", json!(job.session_id)),
                    ("turnId", Value::Null),
                    ("entry", json!(entry)),
                    ("emittedAt", json!(now)),
                ]),
            ),
        ]
    }
}

fn background_snapshot(session: &mut SessionRuntime) -> Vec<u8> {
    let event_id = next_event_id(session);
    let mut state = public_session_state(session);
    for key in ["history", "historyBeforeCursor", "turns"] {
        state[key] = Value::Null;
    }
    encode_notification(
        "session/snapshot",
        result_map([
            ("eventId", json!(event_id)),
            ("sessionId", json!(session.id)),
            ("state", state),
            ("emittedAt", json!(now_millis())),
        ]),
    )
}
