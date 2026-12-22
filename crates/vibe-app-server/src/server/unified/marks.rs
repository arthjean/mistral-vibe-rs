use super::params::{MarkParams, RenameParams};
use super::*;

type MarkFields = Vec<(&'static str, Value)>;

#[derive(Clone, Copy)]
enum Mark {
    Pin(bool),
    Archive(bool),
    Seen,
}

impl Mark {
    fn of(method: &str, params: &MarkParams) -> Self {
        match method {
            "session/pin" => Self::Pin(params.pinned),
            "session/archive" => Self::Archive(params.archived),
            _ => Self::Seen,
        }
    }

    fn apply(
        self,
        meta: &mut Map<String, Value>,
        marks: &mut SessionMarks,
    ) -> (MarkFields, MarkFields) {
        let now = now_millis();
        match self {
            Self::Pin(pinned) => {
                marks.pinned_at = pinned.then_some(now);
                meta.insert("pinned_at".to_owned(), mark_time(marks.pinned_at));
                (
                    vec![("pinnedAt", json!(marks.pinned_at))],
                    vec![("/pinnedAt", json!(marks.pinned_at))],
                )
            }
            Self::Archive(archived) => {
                marks.archived_at = archived.then_some(now);
                meta.insert("archived_at".to_owned(), mark_time(marks.archived_at));
                if archived {
                    marks.pinned_at = None;
                    meta.insert("pinned_at".to_owned(), Value::Null);
                }
                (
                    vec![("archivedAt", json!(marks.archived_at))],
                    vec![
                        ("/archivedAt", json!(marks.archived_at)),
                        ("/pinnedAt", json!(marks.pinned_at)),
                    ],
                )
            }
            Self::Seen => {
                marks.is_unseen = false;
                meta.insert("seen_at".to_owned(), mark_time(Some(now)));
                (Vec::new(), vec![("/isUnseen", json!(false))])
            }
        }
    }
}

pub(super) fn marks_of(meta: &Map<String, Value>) -> SessionMarks {
    let millis = |key: &str| {
        meta.get(key)
            .and_then(Value::as_str)
            .and_then(parse_iso_millis)
    };
    let unseen = millis("unseen_at");
    let seen = millis("seen_at");
    SessionMarks {
        bumped_at: millis("bumped_at"),
        pinned_at: millis("pinned_at"),
        archived_at: millis("archived_at"),
        is_unseen: match (unseen, seen) {
            (Some(unseen), Some(seen)) => unseen > seen,
            (Some(_), None) => true,
            _ => false,
        },
    }
}

fn mark_time(at: Option<u64>) -> Value {
    at.map_or(Value::Null, |millis| json!(format_iso_millis(millis)))
}

impl UnifiedSession {
    fn remark(&self, mark: Mark) -> Result<(MarkFields, Option<Vec<u8>>), ProtocolFault> {
        let title = self.title_meta();
        let mut host = self.host();
        let host = &mut *host;
        let mut meta = host.meta.clone();
        meta.extend(title);
        let mut marks = host.marks;
        let (fields, patch) = mark.apply(&mut meta, &mut marks);
        if let Some(store) = &host.store {
            store.write_meta(&meta).map_err(meta_fault)?;
        }
        host.meta = meta;
        host.marks = marks;
        let frame = host.translator.publish_session_patch(&patch).map(encode);
        Ok((fields, frame))
    }
}

impl ServerConnection {
    pub(in crate::server) fn unified_mark(
        &mut self,
        request: &ServerRequest,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let params = from_params::<MarkParams>(&request.params)?;
        let mark = Mark::of(&request.method, &params);
        if let Some(live) = self.server.unified_session(&params.session_id) {
            let (fields, frame) = live.remark(mark)?;
            let mut batch = success_batch(request.id.clone(), fields_map(fields));
            batch.outbound.splice(0..0, frame);
            return Ok(batch);
        }
        let stored = self.require_stored(&params.session_id)?;
        let mut meta = stored.read_meta().unwrap_or_default();
        let mut marks = marks_of(&meta);
        let (fields, _) = mark.apply(&mut meta, &mut marks);
        stored.write_meta(&meta).map_err(meta_fault)?;
        Ok(success_batch(request.id.clone(), fields_map(fields)))
    }

    pub(in crate::server) fn unified_rename(
        &mut self,
        request: &ServerRequest,
    ) -> Result<DispatchBatch, ProtocolFault> {
        let params = from_params::<RenameParams>(&request.params)?;
        let session_id = params.session_id.as_str();
        let title = params.title.trim();
        if title.is_empty() {
            return Err(ProtocolFault::plain(
                ProtocolErrorCode::InvalidParams,
                "Session title cannot be empty.",
            ));
        }
        let respond = |watermark: u64| {
            result_map([
                ("title", json!(title)),
                ("updatedAt", Value::Null),
                ("lastEventId", json!(watermark)),
            ])
        };
        if let Some(live) = self.server.unified_session(session_id) {
            let (publication, watermark) = {
                let mut core = live.core();
                let advance = core.projector.rename(title, "manual", now_millis());
                (core.publication(advance, None), core.projector.watermark)
            };
            let frames = live.publish(&publication);
            {
                let mut host = live.host();
                host.meta.insert("title".to_owned(), json!(title));
                host.meta.insert("title_source".to_owned(), json!("manual"));
                if let Some(store) = &host.store {
                    let _ = store.write_meta(&host.meta);
                }
            }
            let mut batch = success_batch(request.id.clone(), respond(watermark));
            batch.outbound.splice(0..0, frames);
            return Ok(batch);
        }
        let mut stored = self.require_stored(session_id)?;
        let mut core = stored
            .load(PathBuf::new())
            .ok_or_else(|| ProtocolFault::internal("the session store cannot be read"))?;
        let _ = core.projector.rename(title, "manual", now_millis());
        stored
            .commit(&core, false)
            .map_err(|error| ProtocolFault::internal(error.to_string()))?;
        let mut meta = stored.read_meta().unwrap_or_default();
        meta.insert("title".to_owned(), json!(title));
        meta.insert("title_source".to_owned(), json!("manual"));
        let _ = stored.write_meta(&meta);
        Ok(success_batch(request.id.clone(), respond(0)))
    }
}

fn meta_fault(error: std::io::Error) -> ProtocolFault {
    ProtocolFault::internal(error.to_string())
}

fn fields_map(fields: MarkFields) -> BTreeMap<String, Value> {
    fields
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}
