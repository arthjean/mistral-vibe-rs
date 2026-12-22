use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;

use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::state::{HarnessState, SessionStatus, ToolAction};

pub type GateFuture<'a> = Pin<Box<dyn Future<Output = GateVerdict> + Send + 'a>>;
pub type AskFuture<'a> = Pin<Box<dyn Future<Output = CallbackAnswer> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq)]
pub enum CallbackAnswer {
    Output(Value),
    Closed(String),
}

pub trait Approver: Send + Sync {
    fn ask(&self, required_permissions: Vec<Value>, reason: Option<String>) -> AskFuture<'_>;
}

#[derive(Debug, Clone, PartialEq)]
pub enum GateVerdict {
    Run { approval: Value },
    Refuse { approval: Value, message: String },
    CancelTurn,
    FailTurn { message: String },
}

pub trait ToolGate: Send + Sync {
    fn check<'a>(&'a self, action: &'a ToolAction, approver: &'a dyn Approver) -> GateFuture<'a>;
}

#[must_use]
pub fn approval_record(decision: &str, approval_type: &str, source: &str) -> Value {
    json!({"decision": decision, "approvalType": approval_type, "approvalSource": source})
}

#[derive(Debug, Clone)]
pub struct OpenGate {
    pub source: &'static str,
}

impl ToolGate for OpenGate {
    fn check<'a>(&'a self, _action: &'a ToolAction, _approver: &'a dyn Approver) -> GateFuture<'a> {
        let approval = approval_record("execute", "always", self.source);
        Box::pin(async move { GateVerdict::Run { approval } })
    }
}

#[derive(Debug, Default)]
pub struct CallbackBook {
    pub open: Vec<Value>,
    waiters: BTreeMap<String, oneshot::Sender<CallbackAnswer>>,
    pub answered: BTreeMap<String, Value>,
    pub closed: Vec<String>,
    released: BTreeMap<String, (oneshot::Sender<CallbackAnswer>, CallbackAnswer)>,
}

impl CallbackBook {
    pub fn open(&mut self, entry: Value) -> oneshot::Receiver<CallbackAnswer> {
        let (sender, receiver) = oneshot::channel();
        let id = entry["callbackId"].as_str().unwrap_or_default().to_owned();
        self.waiters.insert(id, sender);
        self.open.push(entry);
        receiver
    }

    #[must_use]
    pub fn is_open(&self, callback_id: &str) -> bool {
        self.open
            .iter()
            .any(|entry| entry["callbackId"] == callback_id)
    }

    #[must_use]
    pub fn fresh_id(&self, base: &str) -> String {
        if self.waiters.contains_key(base) {
            format!("{base}-{}", vibe_core::session_id::random_hex::<4>())
        } else {
            base.to_owned()
        }
    }

    fn take(&mut self, callback_id: &str, state: Value, updated_at: u64) -> Option<Value> {
        let index = self
            .open
            .iter()
            .position(|entry| entry["callbackId"] == callback_id)?;
        let mut entry = self.open.remove(index);
        entry["updatedAt"] = json!(updated_at);
        entry["generationStatus"] = json!("completed");
        entry["state"] = state;
        Some(entry)
    }

    pub fn settle(
        &mut self,
        callback_id: &str,
        answer: CallbackAnswer,
        updated_at: u64,
    ) -> Option<Value> {
        let state = match &answer {
            CallbackAnswer::Output(output) => json!({"status": "answered", "output": output}),
            CallbackAnswer::Closed(reason) => json!({"status": "cancelled", "reason": reason}),
        };
        let entry = self.take(callback_id, state, updated_at)?;
        if let Some(waiter) = self.waiters.remove(callback_id) {
            self.released
                .insert(callback_id.to_owned(), (waiter, answer));
        }
        Some(entry)
    }

    pub fn release(&mut self, callback_id: &str) {
        if let Some((waiter, answer)) = self.released.remove(callback_id) {
            let _ = waiter.send(answer);
        }
    }

    pub fn close_all(&mut self, reason: &str, updated_at: u64) -> Vec<Value> {
        let ids: Vec<String> = self
            .open
            .iter()
            .filter_map(|entry| entry["callbackId"].as_str().map(ToOwned::to_owned))
            .collect();
        let mut settled = Vec::new();
        for id in ids {
            if let Some(entry) = self.take(
                &id,
                json!({"status": "cancelled", "reason": reason}),
                updated_at,
            ) {
                if let Some(waiter) = self.waiters.remove(&id) {
                    let _ = waiter.send(CallbackAnswer::Closed(reason.to_owned()));
                }
                self.closed.push(id);
                settled.push(entry);
            }
        }
        settled
    }

    #[must_use]
    pub fn overlay(open: &[Value], state: &HarnessState) -> HarnessState {
        let mut state = state.clone();
        state.active_callbacks = open.to_vec();
        let Some(callback) = open.last() else {
            return state;
        };
        let active_turn_id = callback["turnId"]
            .as_str()
            .map(ToOwned::to_owned)
            .or_else(|| state.session.status.active_turn_id().map(ToOwned::to_owned));
        if let Some(active_turn_id) = active_turn_id {
            state.session.status = SessionStatus::Blocked {
                active_turn_id,
                callback_id: callback["callbackId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                callback_kind: callback["detail"]["kind"]
                    .as_str()
                    .unwrap_or("approval")
                    .to_owned(),
            };
        }
        state
    }
}

#[must_use]
pub fn approval_callback(
    session_id: &str,
    callback_id: &str,
    action: &ToolAction,
    created_at: u64,
    input_entry_id: Option<&str>,
    reason: Option<&str>,
    required_permissions: Vec<Value>,
) -> Value {
    let tool_name = action.tool_name.as_str();
    let related_entry_id = format!("effect-{}", action.action_id);
    let (message, status_text) = if tool_name == "process.start" {
        (
            "Launch an interactive process that Vibe can keep feeding input until it \
             exits or is stopped."
                .to_owned(),
            "Approval pending before an interactive process starts".to_owned(),
        )
    } else {
        (
            tool_name.to_owned(),
            format!("Waiting for approval to run {tool_name}"),
        )
    };
    json!({
        "type": "callback",
        "id": callback_id,
        "sessionId": session_id,
        "turnId": action.turn_id,
        "createdAt": created_at,
        "updatedAt": created_at,
        "generationStatus": "in_progress",
        "relatedEntryId": related_entry_id,
        "inputEntryId": input_entry_id,
        "callbackId": callback_id,
        "title": format!("Approve {tool_name}"),
        "detail": {
            "kind": "approval",
            "effect": {
                "kind": "tool",
                "toolName": tool_name,
                "input": action.arguments,
                "display": {
                    "summary": tool_name,
                    "content": null,
                    "suffix": "",
                    "verb": "Run",
                    "message": message,
                    "settledVerb": "Ran",
                    "settledMessage": tool_name,
                    "statusText": status_text,
                },
            },
            "requiredPermissions": required_permissions,
            "choices": ["approve", "approve_for_session", "approve_permanently", "deny", "cancel_turn"],
            "relatedEntryId": related_entry_id,
            "reason": reason,
        },
        "state": {"status": "open"},
    })
}

#[must_use]
pub fn user_input_callback(
    session_id: &str,
    callback_id: &str,
    action: &ToolAction,
    call_id: &str,
    created_at: u64,
    input_entry_id: Option<&str>,
) -> Value {
    json!({
        "type": "callback",
        "id": callback_id,
        "sessionId": session_id,
        "turnId": action.turn_id,
        "createdAt": created_at,
        "updatedAt": created_at,
        "generationStatus": "in_progress",
        "relatedEntryId": call_id,
        "inputEntryId": input_entry_id,
        "callbackId": callback_id,
        "title": "User input required",
        "detail": {
            "kind": "user_input",
            "request": action.arguments,
            "relatedEntryId": call_id,
        },
        "state": {"status": "open"},
    })
}

#[cfg(test)]
mod gate_tests;
