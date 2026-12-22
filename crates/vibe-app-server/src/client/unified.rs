use std::sync::atomic::AtomicI64;

use tokio::sync::{Notify, mpsc, oneshot};

use super::*;

pub(super) type Opened = (String, BTreeMap<String, Value>, Vec<DeferredWork>);

mod mirror;

use mirror::{Mirror, Published};

#[derive(Default)]
struct Hub {
    sessions: BTreeMap<String, Mirror>,
    listeners: BTreeMap<String, tokio::sync::mpsc::Sender<ProgrammaticUpdate>>,
    parked: BTreeMap<String, tokio::sync::mpsc::Receiver<ProgrammaticUpdate>>,
    settled: BTreeMap<String, Value>,
    answers: BTreeMap<String, oneshot::Sender<Vec<u8>>>,
    orphans: BTreeMap<String, Vec<ProgrammaticUpdate>>,
    callbacks: VecDeque<Value>,
    callback_sessions: BTreeMap<String, String>,
    next_update: u64,
}

pub(super) struct Shared {
    hub: Mutex<Hub>,
    changed: Notify,
}

impl Shared {
    fn receive(&self, server: &AppServer, frame: Vec<u8>) {
        let Ok(envelope) = decode_frame(&frame) else {
            return;
        };
        let mut hub = lock(&self.hub);
        match envelope {
            Envelope::Notification(notification) => {
                hub.publish(&notification.method, &notification.params);
            }
            Envelope::Request(request) if request.method == "callback/call" => {
                let callback = request
                    .params
                    .get("callback")
                    .cloned()
                    .unwrap_or(Value::Null);
                server.client_tools.resolve(
                    &request.id,
                    Ok(json!({"callbackId": callback["callbackId"].as_str().unwrap_or_default()})),
                );
                hub.ask(callback);
            }
            Envelope::Success(SuccessResponse { ref id, .. })
            | Envelope::Error(ErrorResponse { ref id, .. }) => {
                if let Some(answer) = hub.answers.remove(&request_key(id)) {
                    let _ = answer.send(frame);
                }
            }
            Envelope::Request(_) => {}
        }
        drop(hub);
        self.changed.notify_waiters();
    }
}

impl Hub {
    fn publish(&mut self, method: &str, params: &BTreeMap<String, Value>) {
        let session_id = params
            .get("sessionId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let Some(mirror) = self.sessions.get_mut(&session_id) else {
            return;
        };
        let running = mirror.active_turn();
        let seen = mirror.last_event;
        let published = mirror.consume(method, params);
        let event_id = params.get("eventId").and_then(Value::as_u64);
        let reader = mirror.active_turn().or_else(|| running.clone());
        let renamed = (method == "session/updated"
            && params
                .get("patch")
                .and_then(Value::as_array)
                .is_some_and(|patch| {
                    patch
                        .iter()
                        .any(|op| matches!(op["path"].as_str(), Some("/title" | "/preview")))
                }))
        .then(|| mirror.renamed());
        let mut skipped = std::mem::take(&mut mirror.skipped);
        if let (Some(update), Some(turn_id)) = (renamed, &reader) {
            self.deliver(turn_id, update);
        }
        let delivered = self.route(published, event_id, running, &mut skipped);
        if let Some(event_id) = event_id.filter(|event_id| *event_id > seen && !delivered) {
            match reader.filter(|turn_id| self.follows(turn_id)) {
                Some(turn_id) => {
                    self.flush_skipped(&turn_id, &mut skipped);
                    self.deliver(
                        &turn_id,
                        ProgrammaticUpdate::Watermark {
                            event_id,
                            emitted_at: 0,
                        },
                    );
                }
                None => skipped.push(event_id),
            }
        }
        if let Some(mirror) = self.sessions.get_mut(&session_id) {
            let excess = skipped.len().saturating_sub(MAX_PROGRAMMATIC_UPDATES);
            skipped.drain(..excess);
            mirror.skipped = skipped;
        }
    }

    fn route(
        &mut self,
        published: Published,
        event_id: Option<u64>,
        running: Option<String>,
        skipped: &mut Vec<u64>,
    ) -> bool {
        match published {
            Published::Entry(entry) => {
                let Ok(parsed) = serde_json::from_value::<PublicHistoryEntry>(entry.clone()) else {
                    return false;
                };
                let turn_id = entry["turnId"].as_str().map(ToOwned::to_owned).or(running);
                let event_id = event_id.unwrap_or_else(|| {
                    self.next_update += 1;
                    self.next_update
                });
                let Some(turn_id) = turn_id.filter(|turn_id| self.follows(turn_id)) else {
                    return false;
                };
                self.flush_skipped(&turn_id, skipped);
                self.deliver(
                    &turn_id,
                    ProgrammaticUpdate::HistoryEntry {
                        event_id,
                        emitted_at: 0,
                        entry: Box::new(parsed),
                    },
                );
                return true;
            }
            Published::Stats {
                stats,
                context_window,
            } => {
                if let Some(turn_id) = running {
                    self.deliver(
                        &turn_id,
                        ProgrammaticUpdate::Stats {
                            context_tokens: stats.context_tokens,
                            input_tokens: stats.session_prompt_tokens,
                            output_tokens: stats.session_completion_tokens,
                        },
                    );
                    self.deliver(
                        &turn_id,
                        ProgrammaticUpdate::Accounting {
                            stats,
                            context_window,
                        },
                    );
                }
            }
            Published::TurnCompleted(turn) => {
                if let Some(turn_id) = turn["id"].as_str() {
                    self.listeners.remove(turn_id);
                    if let Some(orphans) = self.orphans.remove(turn_id) {
                        let (sender, receiver) =
                            tokio::sync::mpsc::channel(MAX_PROGRAMMATIC_UPDATES);
                        for update in orphans {
                            let _ = sender.try_send(update);
                        }
                        self.parked.insert(turn_id.to_owned(), receiver);
                    }
                    self.settled.insert(turn_id.to_owned(), turn);
                }
            }
            Published::Handoff { from, to } => {
                if let Some(mirror) = self.sessions.remove(&from) {
                    self.sessions.insert(to, mirror);
                }
            }
            Published::Nothing => {}
        }
        false
    }

    fn ask(&mut self, callback: Value) {
        let callback_id = callback["callbackId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let session_id = callback["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        self.callback_sessions.insert(callback_id, session_id);
        self.callbacks.push_back(callback);
    }

    fn follows(&self, turn_id: &str) -> bool {
        !self.settled.contains_key(turn_id)
    }

    fn flush_skipped(&mut self, turn_id: &str, skipped: &mut Vec<u64>) {
        for event_id in skipped.drain(..) {
            self.deliver(
                turn_id,
                ProgrammaticUpdate::Watermark {
                    event_id,
                    emitted_at: 0,
                },
            );
        }
    }

    fn deliver(&mut self, turn_id: &str, update: ProgrammaticUpdate) {
        match self.listeners.get(turn_id) {
            Some(sender) => {
                let _ = sender.try_send(update);
            }
            None if !self.settled.contains_key(turn_id) => {
                let orphans = self.orphans.entry(turn_id.to_owned()).or_default();
                if orphans.len() < MAX_PROGRAMMATIC_UPDATES {
                    orphans.push(update);
                }
            }
            None => {}
        }
    }
}

fn streams(work: &DeferredWork) -> bool {
    matches!(
        work,
        DeferredWork::AttachUnified { .. }
            | DeferredWork::RunUnifiedTurn(_)
            | DeferredWork::ReleaseUnifiedCallback { .. }
            | DeferredWork::ShellCommand { .. }
            | DeferredWork::ShellInterrupt { .. }
    )
}

fn request_key(id: &RequestId) -> String {
    serde_json::to_string(id).unwrap_or_default()
}

pub(super) struct UnifiedLink {
    client_info: ClientInfo,
    capabilities: ClientCapabilities,
    connections: BTreeMap<String, ServerConnection>,
    frames: mpsc::UnboundedSender<Vec<u8>>,
    receiver: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
    pub(super) shared: Arc<Shared>,
    next_request: AtomicI64,
}

impl UnifiedLink {
    pub(super) fn new(client_info: ClientInfo, capabilities: ClientCapabilities) -> Self {
        let (frames, receiver) = mpsc::unbounded_channel();
        Self {
            client_info,
            capabilities,
            connections: BTreeMap::new(),
            frames,
            receiver: Some(receiver),
            shared: Arc::new(Shared {
                hub: Mutex::new(Hub::default()),
                changed: Notify::new(),
            }),
            next_request: AtomicI64::new(1),
        }
    }

    pub(super) fn holds(&self, session_id: &str) -> bool {
        self.connections.contains_key(session_id)
            || self
                .connections
                .values()
                .any(|connection| connection.root_session_id().as_deref() == Some(session_id))
    }

    fn take_request_id(&self) -> RequestId {
        RequestId::Integer(self.next_request.fetch_add(1, Ordering::Relaxed))
    }

    fn ensure_pump(&mut self, server: &AppServer) {
        if self.receiver.is_none() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let Some(mut receiver) = self.receiver.take() else {
            return;
        };
        let shared = Arc::clone(&self.shared);
        let server = server.clone();
        handle.spawn(async move {
            while let Some(frame) = receiver.recv().await {
                shared.receive(&server, frame);
            }
        });
    }

    fn connect(&self, server: &AppServer) -> Result<ServerConnection, ClientError> {
        let mut connection = server.connect(TransportKind::InProcess);
        let request_id = self.take_request_id();
        let request = request_bytes(
            request_id.clone(),
            "initialize",
            json!({
                "clientInfo": self.client_info,
                "capabilities": self.capabilities,
            }),
        )?;
        let batch = connection.dispatch(&request);
        response_result(response_frame(batch.outbound)?, &request_id)?;
        let initialized = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }))
        .map_err(ClientError::Json)?;
        connection.dispatch(&initialized);
        Ok(connection)
    }

    pub(super) fn start(
        &mut self,
        server: &AppServer,
        options: &SessionOptions,
    ) -> Result<(String, Vec<McpServerConfig>), ClientError> {
        let params = serde_json::to_value(options).map_err(ClientError::Json)?;
        let (session_id, _, deferred) = self.open(server, "session/start", params)?;
        let mut mcp = Vec::new();
        for work in deferred {
            if let DeferredWork::ConfigureMcp { configs, .. } = work {
                mcp = configs;
            }
        }
        Ok((session_id, mcp))
    }

    pub(super) fn open(
        &mut self,
        server: &AppServer,
        method: &str,
        params: Value,
    ) -> Result<Opened, ClientError> {
        self.ensure_pump(server);
        let mut connection = self.connect(server)?;
        let request_id = self.take_request_id();
        let request = request_bytes(request_id.clone(), method, params)?;
        let batch = connection.dispatch(&request);
        let result = response_result(response_frame(batch.outbound)?, &request_id)?;
        let state = result.get("state").cloned().unwrap_or(Value::Null);
        let session_id = state["session"]["id"]
            .as_str()
            .map(ToOwned::to_owned)
            .ok_or_else(|| ClientError::InvalidResponse("missing sessionId".to_owned()))?;
        lock(&self.shared.hub)
            .sessions
            .insert(session_id.clone(), Mirror::new(state));
        let rest = self.settle(server, batch.deferred)?;
        self.connections.insert(session_id.clone(), connection);
        Ok((session_id, result, rest))
    }

    fn settle(
        &self,
        server: &AppServer,
        deferred: Vec<DeferredWork>,
    ) -> Result<Vec<DeferredWork>, ClientError> {
        let (streamed, rest): (Vec<_>, Vec<_>) = deferred.into_iter().partition(streams);
        if streamed.is_empty() {
            return Ok(rest);
        }
        let handle = tokio::runtime::Handle::try_current().map_err(|_| ClientError::NoRuntime)?;
        for work in streamed {
            let frames = self.frames.clone();
            let sink: FrameSink = Arc::new(move |frame| {
                let _ = frames.send(frame);
            });
            if let Execution::Pending(pending) = server.execute_deferred(work, sink) {
                let frames = self.frames.clone();
                handle.spawn(async move {
                    for frame in pending.await.outbound {
                        let _ = frames.send(frame);
                    }
                });
            }
        }
        Ok(rest)
    }

    fn connection(&mut self, session_id: &str) -> Option<&mut ServerConnection> {
        if !self.connections.contains_key(session_id) {
            let moved = self
                .connections
                .iter()
                .find(|(_, connection)| connection.root_session_id().as_deref() == Some(session_id))
                .map(|(key, _)| key.clone())?;
            let connection = self.connections.remove(&moved)?;
            self.connections.insert(session_id.to_owned(), connection);
        }
        self.connections.get_mut(session_id)
    }

    pub(super) fn dispatch(
        &mut self,
        server: &AppServer,
        session_id: &str,
        method: &str,
        params: Value,
    ) -> Result<Dispatched, ClientError> {
        self.ensure_pump(server);
        let request_id = self.take_request_id();
        let request = request_bytes(request_id.clone(), method, params)?;
        let connection = self.connection(session_id).ok_or_else(|| {
            ClientError::Server(ServerError::SessionNotFound(session_id.to_owned()))
        })?;
        let batch = connection.dispatch(&request);
        let moved = connection.root_session_id();
        for frame in &batch.outbound {
            if matches!(decode_frame(frame), Ok(Envelope::Notification(_))) {
                self.shared.receive(server, frame.clone());
            }
        }
        let response = batch.outbound.iter().find(|frame| {
            matches!(
                decode_frame(frame),
                Ok(Envelope::Success(_) | Envelope::Error(_))
            )
        });
        let answered_later = batch.deferred.iter().any(|work| {
            matches!(work, DeferredWork::RunUnifiedTurn(work) if work.compaction.is_some())
                || matches!(
                    work,
                    DeferredWork::ShellCommand { .. } | DeferredWork::ShellInterrupt { .. }
                )
        });
        let later = match response {
            Some(frame) => {
                if let Ok(Envelope::Success(SuccessResponse { result, .. })) = decode_frame(frame)
                    && let Some(state) = result.get("state")
                    && let Some(id) = state["session"]["id"].as_str()
                    && id != session_id
                {
                    lock(&self.shared.hub)
                        .sessions
                        .insert(id.to_owned(), Mirror::new(state.clone()));
                }
                None
            }
            None if answered_later => {
                let (sender, receiver) = oneshot::channel();
                lock(&self.shared.hub)
                    .answers
                    .insert(request_key(&request_id), sender);
                Some(receiver)
            }
            None => None,
        };
        let deferred = self.settle(server, batch.deferred)?;
        if let Some(moved) = moved.filter(|moved| moved != session_id)
            && let Some(connection) = self.connections.remove(session_id)
        {
            self.connections.insert(moved, connection);
        }
        Ok(Dispatched {
            request_id,
            outbound: batch.outbound,
            later,
            deferred,
        })
    }

    pub(super) fn forget(&mut self, session_id: &str) {
        self.connections.remove(session_id);
        lock(&self.shared.hub).sessions.remove(session_id);
    }

    pub(super) fn history(&self, session_id: &str) -> Result<Vec<PublicHistoryEntry>, ClientError> {
        let hub = lock(&self.shared.hub);
        let mirror = hub.sessions.get(session_id).ok_or_else(|| {
            ClientError::Server(ServerError::SessionNotFound(session_id.to_owned()))
        })?;
        Ok(mirror
            .history()
            .iter()
            .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
            .collect())
    }

    pub(super) fn accounting(&self, session_id: &str) -> Option<(AgentStatsSnapshot, u64)> {
        lock(&self.shared.hub)
            .sessions
            .get(session_id)
            .and_then(|mirror| mirror.accounting.clone())
    }

    pub(super) fn published(&self, session_id: &str, field: PublishedField) -> Option<Value> {
        lock(&self.shared.hub)
            .sessions
            .get(session_id)
            .and_then(|mirror| mirror.state.get(field.key()).cloned())
    }

    pub(super) fn listen(&self, turn_id: &str) {
        let (sender, receiver) = tokio::sync::mpsc::channel(MAX_PROGRAMMATIC_UPDATES);
        let mut hub = lock(&self.shared.hub);
        if hub.parked.contains_key(turn_id) {
            return;
        }
        for update in hub.orphans.remove(turn_id).unwrap_or_default() {
            let _ = sender.try_send(update);
        }
        if !hub.settled.contains_key(turn_id) {
            hub.listeners.insert(turn_id.to_owned(), sender);
        }
        hub.parked.insert(turn_id.to_owned(), receiver);
    }

    pub(super) fn updates(
        &self,
        turn_id: &str,
    ) -> Result<tokio::sync::mpsc::Receiver<ProgrammaticUpdate>, ClientError> {
        lock(&self.shared.hub)
            .parked
            .remove(turn_id)
            .ok_or_else(|| {
                ClientError::InvalidResponse(format!("turn {turn_id} is not listened to"))
            })
    }

    pub(super) fn drain_callbacks(&self) -> Vec<PublicHistoryEntry> {
        lock(&self.shared.hub)
            .callbacks
            .drain(..)
            .filter_map(|callback| serde_json::from_value(callback).ok())
            .collect()
    }

    pub(super) fn any_session(&self) -> Option<String> {
        self.connections.keys().next().cloned()
    }

    pub(super) async fn close(&mut self, server: &AppServer, session_id: &str) {
        if let Ok(dispatched) = self.dispatch(
            server,
            session_id,
            "session/close",
            json!({"sessionId": session_id}),
        ) {
            let _ = PendingPublicCall::unified(server, "session/close", dispatched)
                .complete()
                .await;
        }
        self.forget(session_id);
    }

    pub(super) fn callback_session(&self, callback_id: &str) -> Option<String> {
        lock(&self.shared.hub)
            .callback_sessions
            .get(callback_id)
            .cloned()
    }
}

pub(super) struct Dispatched {
    pub(super) request_id: RequestId,
    pub(super) outbound: Vec<Vec<u8>>,
    pub(super) later: Option<oneshot::Receiver<Vec<u8>>>,
    pub(super) deferred: Vec<DeferredWork>,
}

impl Dispatched {
    pub(super) async fn result(self) -> Result<BTreeMap<String, Value>, ClientError> {
        let frame = match self.later {
            Some(receiver) => receiver.await.map_err(|_| {
                ClientError::InvalidResponse("the session closed before it answered".to_owned())
            })?,
            None => response_frame(self.outbound)?,
        };
        response_result(frame, &self.request_id)
    }

    pub(super) fn now(self) -> Result<BTreeMap<String, Value>, ClientError> {
        if self.later.is_some() {
            return Err(ClientError::InvalidResponse(
                "the request is answered once its work ends".to_owned(),
            ));
        }
        response_result(response_frame(self.outbound)?, &self.request_id)
    }
}

pub(super) async fn settled_turn(
    shared: Arc<Shared>,
    session_id: String,
    turn_id: String,
) -> Result<TurnOutcome, DriverError> {
    let turn = loop {
        let notified = shared.changed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        {
            let mut hub = lock(&shared.hub);
            if let Some(turn) = hub.settled.remove(&turn_id) {
                hub.parked.remove(&turn_id);
                break turn;
            }
        }
        notified.await;
    };
    let hub = lock(&shared.hub);
    let mirror = hub.sessions.get(&session_id);
    let history: Vec<PublicHistoryEntry> = mirror
        .map(|mirror| {
            mirror
                .history()
                .iter()
                .filter_map(|entry| serde_json::from_value(entry.clone()).ok())
                .collect()
        })
        .unwrap_or_default();
    let session = mirror
        .map(|mirror| mirror.state["session"].clone())
        .unwrap_or(Value::Null);
    drop(hub);
    let status = turn["status"].as_str().unwrap_or_default();
    if status == "failed" {
        let error =
            serde_json::from_value::<PublicError>(turn["error"].clone()).unwrap_or(PublicError {
                message: "The turn failed".to_owned(),
                code: None,
                details: Value::Null,
            });
        return Err(DriverError::Published(error));
    }
    let stop_reason = match (status, turn["stopReason"].as_str()) {
        ("cancelled", _) => TurnStopReason::Cancelled,
        (_, Some("limit")) => TurnStopReason::MaxSteps,
        _ => TurnStopReason::Complete,
    };
    let usage = &session["tokenUsage"];
    let context = &session["contextUsage"];
    Ok(TurnOutcome {
        session_id: session_id.clone(),
        events: Vec::new(),
        snapshot: vibe_core::events::ProjectionSnapshot {
            session_id,
            turn_id: Some(turn_id),
            handoff_cause: None,
            watermark: 0,
            lifecycle: LifecycleState::Idle,
            title: session["title"].as_str().map(ToOwned::to_owned),
            history,
        },
        messages: Vec::new(),
        usage: Usage {
            input_tokens: usage["inputTokens"].as_u64().unwrap_or(0),
            output_tokens: usage["outputTokens"].as_u64().unwrap_or(0),
            cached_tokens: 0,
        },
        context_tokens: context["totalTokens"].as_u64().unwrap_or(0),
        price_micros: 0,
        steps: 0,
        checkpoints: 0,
        stop_reason,
    })
}
