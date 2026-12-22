use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;
use tokio::sync::{mpsc, oneshot};

use vibe_core::process::{
    ClientToolCapability, ClientToolIo, ClientToolPort, ClientToolRequest, ToolIoError,
    ToolIoFuture,
};
use vibe_protocol::{Envelope, JsonRpcVersion, RequestId, ServerRequest, encode_frame};

use vibe_core::sync::lock;

#[derive(Default)]
struct BridgeState {
    capabilities: BTreeSet<ClientToolCapability>,
    outbound: Option<mpsc::UnboundedSender<Vec<u8>>>,
    pending: HashMap<RequestId, oneshot::Sender<Result<Value, String>>>,
    sessions: HashMap<String, ClientToolIo>,
}

#[derive(Default)]
pub struct ClientToolBridge {
    state: Mutex<BridgeState>,
    next_request: AtomicU64,
}

impl ClientToolBridge {
    pub fn declare(&self, capabilities: &[ClientToolCapability]) {
        lock(&self.state).capabilities = capabilities.iter().copied().collect();
    }

    pub fn attach(&self, outbound: mpsc::UnboundedSender<Vec<u8>>) {
        lock(&self.state).outbound = Some(outbound);
    }

    pub fn detach(&self) {
        let mut state = lock(&self.state);
        state.outbound = None;
        state.capabilities.clear();
        state.sessions.clear();
        for (id, waiting) in std::mem::take(&mut state.pending) {
            let _ = waiting.send(Err(format!(
                "the client disconnected before answering request {id:?}"
            )));
        }
    }

    pub fn resolve(&self, id: &RequestId, result: Result<Value, String>) -> bool {
        let Some(waiting) = lock(&self.state).pending.remove(id) else {
            return false;
        };
        let _ = waiting.send(result);
        true
    }

    pub fn expect(&self, id: RequestId) {
        let (sender, _receiver) = oneshot::channel();
        lock(&self.state).pending.insert(id, sender);
    }

    #[must_use]
    pub fn session_io(self: &std::sync::Arc<Self>, session_id: &str) -> Option<ClientToolIo> {
        let mut state = lock(&self.state);
        if state.capabilities.is_empty() || state.outbound.is_none() {
            return None;
        }
        Some(
            state
                .sessions
                .entry(session_id.to_owned())
                .or_insert_with(|| ClientToolIo::new(session_id, self.clone()))
                .clone(),
        )
    }

    pub async fn close_session(&self, session_id: &str) -> Result<(), ToolIoError> {
        let Some(session) = lock(&self.state).sessions.remove(session_id) else {
            return Ok(());
        };
        session.cleanup_all().await
    }

    fn dispatch(
        &self,
        request: &ClientToolRequest,
    ) -> Result<oneshot::Receiver<Result<Value, String>>, ToolIoError> {
        let params = match serde_json::to_value(request) {
            Ok(Value::Object(envelope)) => envelope
                .get("params")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
            _ => {
                return Err(ToolIoError::Request(
                    "request is not serializable".to_owned(),
                ));
            }
        };
        let sequence = self.next_request.fetch_add(1, Ordering::Relaxed);
        let id = RequestId::String(format!("clientTool-{sequence}"));
        let frame = encode_frame(&Envelope::Request(ServerRequest {
            jsonrpc: JsonRpcVersion::V2,
            id: id.clone(),
            method: request.method().to_owned(),
            params: params.into_iter().collect(),
        }));
        let (sender, receiver) = oneshot::channel();
        let mut state = lock(&self.state);
        let Some(outbound) = state.outbound.clone() else {
            return Err(ToolIoError::Request(
                "no client is connected to delegate to".to_owned(),
            ));
        };
        state.pending.insert(id.clone(), sender);
        drop(state);
        if outbound.send(frame).is_err() {
            lock(&self.state).pending.remove(&id);
            return Err(ToolIoError::Request(
                "the client transport is closed".to_owned(),
            ));
        }
        Ok(receiver)
    }
}

impl ClientToolPort for ClientToolBridge {
    fn request<'a>(&'a self, request: ClientToolRequest) -> ToolIoFuture<'a> {
        Box::pin(async move {
            let receiver = self.dispatch(&request)?;
            match receiver.await {
                Ok(Ok(result)) => Ok(result),
                Ok(Err(message)) => Err(ToolIoError::Request(message)),
                Err(_) => Err(ToolIoError::Request(
                    "the delegation was dropped before the client answered".to_owned(),
                )),
            }
        })
    }

    fn supports(&self, capability: ClientToolCapability) -> bool {
        lock(&self.state).capabilities.contains(&capability)
    }
}

#[cfg(test)]
mod tests;
