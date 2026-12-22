use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::HeadlessService;
use crate::client::{ClientError, TurnDriver};

#[derive(Debug, Clone, PartialEq)]
pub enum HistoryPage {
    Entries(BTreeMap<String, Value>),
    Stored(StoredPage),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredPage {
    pub offset: usize,
    pub page: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SavedSessions {
    Listed(BTreeMap<String, Value>),
    Stored(BTreeMap<String, Value>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum OpeningHistory {
    Published,
    Stored(Option<StoredHistory>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredHistory {
    pub context_tokens: u64,
    pub tail: Option<StoredPage>,
}

impl<D> HeadlessService<D>
where
    D: TurnDriver,
{
    pub fn fork_session(
        &mut self,
        session_id: &str,
        entry_id: Option<&str>,
    ) -> Result<Option<String>, ClientError> {
        if self.is_unified(session_id) {
            let result = self.public_call(
                "session/fork",
                json!({"sourceSessionId": session_id, "entryId": entry_id, "attach": false}),
            )?;
            return Ok(state_session_id(&result));
        }
        let mut params = json!({"sessionId": session_id});
        if let Some(entry_id) = entry_id {
            params["messageId"] = json!(entry_id);
        }
        let result = self.public_call("internal/session/fork", params)?;
        Ok(metadata_session_id(&result))
    }

    pub fn resume_session(
        &mut self,
        session_id: &str,
        target: &str,
    ) -> Result<Option<String>, ClientError> {
        let params = json!({"sessionId": target});
        if self.is_unified(session_id) {
            let result = self.public_call("session/resume", params)?;
            return Ok(state_session_id(&result));
        }
        let result = self.public_call("internal/session/resume", params)?;
        Ok(metadata_session_id(&result))
    }

    pub fn delete_session(&mut self, session_id: &str, target: &str) -> Result<(), ClientError> {
        let method = if self.is_unified(session_id) {
            "session/delete"
        } else {
            "internal/session/delete"
        };
        self.public_call(method, json!({"sessionId": target}))
            .map(drop)
    }

    pub fn list_sessions(
        &mut self,
        session_id: &str,
        cwd: &str,
        limit: u64,
    ) -> Result<SavedSessions, ClientError> {
        if self.is_unified(session_id) {
            return self
                .public_call("session/list", json!({"cwd": cwd, "limit": limit}))
                .map(SavedSessions::Listed);
        }
        self.public_call(
            "internal/session/list",
            json!({"cwd": cwd, "offset": 0, "limit": limit, "sessionId": session_id}),
        )
        .map(SavedSessions::Stored)
    }

    pub fn clear_history(&mut self, session_id: &str) -> Result<Option<String>, ClientError> {
        let params = json!({"sessionId": session_id});
        if self.is_unified(session_id) {
            let result = self.public_call("session/history/clear", params)?;
            return Ok(state_session_id(&result));
        }
        let result = self.public_call("internal/session/history/clear", params)?;
        Ok(metadata_session_id(&result))
    }

    pub fn rename_session(&mut self, session_id: &str, title: &str) -> Result<String, ClientError> {
        let params = json!({"title": title, "sessionId": session_id});
        if self.is_unified(session_id) {
            let result = self.public_call("session/rename", params)?;
            return Ok(result
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or(title)
                .to_owned());
        }
        self.public_call("internal/session/title/update", params)?;
        Ok(title.to_owned())
    }

    pub fn session_skills(&mut self, session_id: &str) -> Result<Vec<Value>, ClientError> {
        let params = json!({"sessionId": session_id});
        let skills = if self.is_unified(session_id) {
            self.public_call("runtime/read", params)?
                .remove("runtime")
                .and_then(|mut runtime| runtime.get_mut("skills").map(Value::take))
        } else {
            self.public_call("skills/list", params)?.remove("skills")
        };
        Ok(match skills {
            Some(Value::Array(skills)) => skills,
            _ => Vec::new(),
        })
    }

    #[must_use]
    pub fn history_cursor(&self, session_id: &str, state: &Value) -> Option<String> {
        if !self.is_unified(session_id) {
            return None;
        }
        state
            .get("historyBeforeCursor")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    }

    pub fn opening_history(
        &mut self,
        session_id: &str,
        tail: Option<usize>,
    ) -> Result<OpeningHistory, ClientError> {
        if self.is_unified(session_id) {
            return Ok(OpeningHistory::Published);
        }
        let Some(limit) = tail else {
            return Ok(OpeningHistory::Stored(None));
        };
        let Ok(record) = self.public_call(
            "internal/session/log/read",
            json!({"sessionId": session_id}),
        ) else {
            return Ok(OpeningHistory::Stored(None));
        };
        let context_tokens = record
            .get("metadata")
            .and_then(|metadata| metadata.get("statistics"))
            .and_then(|statistics| statistics.get("context_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or_default();
        let count = record
            .get("messages")
            .and_then(Value::as_array)
            .map(Vec::len);
        let tail = match count {
            Some(count) => {
                let offset = count.saturating_sub(limit);
                let page = self.stored_page(session_id, offset, limit)?;
                Some(StoredPage { offset, page })
            }
            None => None,
        };
        Ok(OpeningHistory::Stored(Some(StoredHistory {
            context_tokens,
            tail,
        })))
    }

    pub fn history_before(
        &mut self,
        session_id: &str,
        cursor: &str,
        limit: usize,
    ) -> Result<Option<HistoryPage>, ClientError> {
        if self.is_unified(session_id) {
            let page = self.entries_page(session_id, &json!(cursor), limit)?;
            return Ok(Some(HistoryPage::Entries(page)));
        }
        let Ok(before) = cursor.parse::<usize>() else {
            return Ok(None);
        };
        let limit = before.min(limit);
        let offset = before.saturating_sub(limit);
        let page = self.stored_page(session_id, offset, limit)?;
        Ok(Some(HistoryPage::Stored(StoredPage { offset, page })))
    }

    pub fn history_pages(
        &mut self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<HistoryPage>, ClientError> {
        let mut pages = Vec::new();
        if self.is_unified(session_id) {
            let mut cursor = Value::Null;
            loop {
                let page = self.entries_page(session_id, &cursor, limit)?;
                cursor = page.get("nextCursor").cloned().unwrap_or(Value::Null);
                pages.push(HistoryPage::Entries(page));
                if cursor.is_null() {
                    break;
                }
            }
            pages.reverse();
            return Ok(pages);
        }
        let mut offset = 0;
        loop {
            let page = self.stored_page(session_id, offset, limit)?;
            let read = page
                .get("history")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            pages.push(HistoryPage::Stored(StoredPage { offset, page }));
            if read < limit {
                break;
            }
            offset += read;
        }
        Ok(pages)
    }

    fn entries_page(
        &mut self,
        session_id: &str,
        cursor: &Value,
        limit: usize,
    ) -> Result<BTreeMap<String, Value>, ClientError> {
        self.public_call(
            "session/history/list",
            json!({"sessionId": session_id, "page": {"cursor": cursor, "limit": limit}}),
        )
    }

    fn stored_page(
        &mut self,
        session_id: &str,
        offset: usize,
        limit: usize,
    ) -> Result<BTreeMap<String, Value>, ClientError> {
        self.public_call(
            "internal/history/list",
            json!({"sessionId": session_id, "offset": offset, "limit": limit}),
        )
    }
}

fn state_session_id(result: &BTreeMap<String, Value>) -> Option<String> {
    result
        .get("state")
        .and_then(|state| state.pointer("/session/id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn metadata_session_id(result: &BTreeMap<String, Value>) -> Option<String> {
    result
        .get("metadata")
        .and_then(|metadata| metadata.get("session_id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}
