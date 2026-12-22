use std::collections::BTreeSet;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::client::interactive::queue::{CallbackAnswer, CallbackQueue};
use crate::client::interactive::{
    CallbackChannel, InteractiveApprovalFactory, InteractiveCallbackRequest,
    InteractiveSessionToolFactory, TurnRoutes,
};
use crate::client::{
    DriverError, TurnDriver, TurnReservation, public_driver_error, public_turn_error,
    schedule_title,
};
use crate::live_projection::{
    AppServerUpdate, app_server_notification, app_server_update_channel_for_turn,
};
use crate::server::{
    AppServer, DeferredWork, Execution, FrameSink, ServerConnection, ServerError,
    server_error_frame,
};
use vibe_core::sync::lock;

pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const TASK_CLEANUP_GRACE: Duration = Duration::from_secs(5);

pub struct StdioTransport<R, W> {
    reader: R,
    writer: W,
}

impl<R, W> StdioTransport<R, W>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
{
    #[must_use]
    pub fn new(reader: R, writer: W) -> Self {
        Self { reader, writer }
    }

    pub async fn receive(&mut self) -> Result<Option<Vec<u8>>, TransportError> {
        read_bounded_frame(&mut self.reader).await
    }

    pub async fn send(&mut self, bytes: &[u8]) -> Result<(), TransportError> {
        self.writer
            .write_all(bytes)
            .await
            .map_err(TransportError::Io)?;
        self.writer
            .write_all(b"\n")
            .await
            .map_err(TransportError::Io)?;
        self.writer.flush().await.map_err(TransportError::Io)
    }

    pub async fn close(&mut self) -> Result<(), TransportError> {
        self.writer.shutdown().await.map_err(TransportError::Io)
    }

    async fn send_all(
        &mut self,
        frames: impl IntoIterator<Item = Vec<u8>>,
    ) -> Result<(), TransportError> {
        for frame in frames {
            self.send(&frame).await?;
        }
        Ok(())
    }
}

pub async fn read_bounded_frame<R>(reader: &mut R) -> Result<Option<Vec<u8>>, TransportError>
where
    R: AsyncBufRead + Unpin,
{
    let mut frame = Vec::new();
    loop {
        let (consumed, found_newline, reached_eof) = {
            let available = reader.fill_buf().await.map_err(TransportError::Io)?;
            if available.is_empty() {
                (0, false, true)
            } else {
                let newline = available.iter().position(|byte| *byte == b'\n');
                let consumed = newline.map_or(available.len(), |index| index.saturating_add(1));
                if frame.len().saturating_add(consumed) > MAX_FRAME_BYTES {
                    return Err(TransportError::FrameTooLarge {
                        limit: MAX_FRAME_BYTES,
                    });
                }
                frame.extend_from_slice(&available[..consumed]);
                (consumed, newline.is_some(), false)
            }
        };
        if reached_eof {
            if frame.is_empty() {
                return Ok(None);
            }
            break;
        }
        reader.consume(consumed);
        if found_newline {
            break;
        }
    }
    while matches!(frame.last(), Some(b'\n' | b'\r')) {
        frame.pop();
    }
    if frame.is_empty() {
        return Err(TransportError::EmptyFrame);
    }
    Ok(Some(frame))
}

pub async fn serve_stdio<R, W, D>(
    server: AppServer,
    mut transport: StdioTransport<R, W>,
    driver: Arc<D>,
) -> Result<(), TransportError>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    D: TurnDriver + 'static,
{
    let routes = TurnRoutes::default();
    let channel = CallbackChannel::Routed(Arc::clone(&routes));
    let server = server
        .using_approval_factory(Arc::new(InteractiveApprovalFactory {
            channel: channel.clone(),
        }))
        .using_session_tool_factory(Arc::new(InteractiveSessionToolFactory {
            sender: channel,
            plan_directory: driver.plan_directory(),
        }));
    let (events, mut incoming_events) = mpsc::unbounded_channel::<ServeEvent>();
    let mut serve = Serve {
        connection: server.connect(vibe_protocol::TransportKind::Stdio),
        server,
        driver,
        callbacks: CallbackQueue::default(),
        events,
        routes,
        tasks: JoinSet::new(),
        active: BTreeSet::new(),
    };
    let (client_tool_frames, mut client_tool_requests) = mpsc::unbounded_channel::<Vec<u8>>();
    serve
        .connection
        .client_tools()
        .attach(client_tool_frames.clone());
    let _client_tool_sender = client_tool_frames;
    let mut failure = loop {
        let open = tokio::select! {
            event = incoming_events.recv() => match event {
                Some(event) => serve.on_event(&mut transport, event).await.map(|()| true),
                None => Ok(false),
            },
            delegated = client_tool_requests.recv() => match delegated {
                Some(frame) => transport.send(&frame).await.map(|()| true),
                None => Ok(true),
            },
            incoming = transport.receive() => match incoming {
                Ok(Some(bytes)) => serve.on_request(&mut transport, &bytes).await,
                Ok(None) => Ok(false),
                Err(error) => Err(error),
            },
        };
        match open {
            Ok(true) => {}
            Ok(false) => break None,
            Err(error) => break Some(error),
        }
    };
    if let Some(error) = failure
        .as_ref()
        .filter(|error| !matches!(error, TransportError::EmptyFrame))
    {
        let _ = transport
            .send(&server_error_frame(&error.to_string()))
            .await;
    }
    let Serve {
        server,
        driver,
        mut connection,
        mut callbacks,
        mut tasks,
        active,
        ..
    } = serve;
    let detached_sessions = connection.attached_session_ids();
    callbacks.fail(None, None, "the client disconnected", []);
    connection.close();
    for (session_id, turn_id) in active {
        let _ = driver.interrupt(&session_id, &turn_id);
    }
    let drained = tokio::time::timeout(TASK_CLEANUP_GRACE, async {
        while tasks.join_next().await.is_some() {}
    })
    .await
    .is_ok();
    if !drained {
        tasks.shutdown().await;
    }
    for session_id in detached_sessions {
        let orphaned_generation = server
            .orphaned_resource_generation(&session_id)
            .unwrap_or(None);
        if let Some(generation) = orphaned_generation
            && let Err(error) = server.close_resource_session(&session_id, generation).await
            && failure.is_none()
        {
            failure = Some(TransportError::Server(error));
        }
    }
    let close_result = transport.close().await;
    match failure {
        Some(error) => Err(error),
        None => close_result,
    }
}

struct Serve<D> {
    server: AppServer,
    driver: Arc<D>,
    connection: ServerConnection,
    callbacks: CallbackQueue,
    events: mpsc::UnboundedSender<ServeEvent>,
    routes: TurnRoutes,
    tasks: JoinSet<()>,
    active: BTreeSet<(String, String)>,
}

impl<D> Serve<D>
where
    D: TurnDriver + 'static,
{
    async fn on_event<R, W>(
        &mut self,
        transport: &mut StdioTransport<R, W>,
        event: ServeEvent,
    ) -> Result<(), TransportError>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        match event {
            ServeEvent::Frame(bytes) => self.deliver(transport, vec![bytes]).await?,
            ServeEvent::TurnSettled {
                session_id,
                turn_id,
                notification,
            } => {
                self.active.remove(&(session_id.clone(), turn_id));
                let frames = notification.map_err(TransportError::Server)?;
                self.deliver(transport, frames).await?;
                let batch = self.connection.after_turn_settled(&session_id);
                let mut frames = batch.outbound;
                for work in batch.deferred {
                    frames.extend(self.run_deferred(work).await?);
                }
                self.deliver(transport, frames).await?;
            }
            ServeEvent::Callback(request) => self.raise(transport, Some(request)).await?,
            ServeEvent::Failed(error) => return Err(error),
        }
        while self.tasks.try_join_next().is_some() {}
        Ok(())
    }

    async fn on_request<R, W>(
        &mut self,
        transport: &mut StdioTransport<R, W>,
        bytes: &[u8],
    ) -> Result<bool, TransportError>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let attached = self.connection.attached_session_ids();
        let forks = requests_fork(bytes);
        let mut batch = self.connection.dispatch(bytes);
        for session_id in self.connection.attached_session_ids() {
            if attached.contains(&session_id) {
                continue;
            }
            if let Ok(Some(frame)) = self.server.open_session_connectors(&session_id).await {
                batch.outbound.push(frame);
            }
            if !forks
                && self.server.unified_session(&session_id).is_none()
                && self.server.session_titles_itself(&session_id)
            {
                let driver = Arc::clone(&self.driver);
                let _ = tokio::task::spawn_blocking(move || {
                    driver.probe_utility_models();
                })
                .await;
            }
        }
        if let Err(error) = transport
            .send_all(std::mem::take(&mut batch.outbound))
            .await
        {
            fail_deferred(
                &self.server,
                &batch.deferred,
                "transport response write failed",
            )
            .await;
            return Err(error);
        }
        let settled = batch.deferred.len();
        let deferred = batch
            .deferred
            .into_iter()
            .filter_map(|work| self.settle_callback(work))
            .collect::<Vec<_>>();
        if deferred.len() != settled {
            self.raise(transport, None).await?;
        }
        for work in deferred {
            let frames = self.run_deferred(work).await?;
            self.deliver(transport, frames).await?;
        }
        Ok(!batch.close_after_flush)
    }

    async fn deliver<R, W>(
        &mut self,
        transport: &mut StdioTransport<R, W>,
        frames: Vec<Vec<u8>>,
    ) -> Result<(), TransportError>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let delivered = frames
            .into_iter()
            .filter(|bytes| self.connection.delivers(bytes))
            .collect::<Vec<_>>();
        transport.send_all(delivered).await
    }

    async fn raise<R, W>(
        &mut self,
        transport: &mut StdioTransport<R, W>,
        request: Option<InteractiveCallbackRequest>,
    ) -> Result<(), TransportError>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let connection = &mut self.connection;
        let frames = self.callbacks.raise(
            &self.server,
            self.driver.as_ref(),
            request,
            |session_id, turn_id, kind, title, detail| {
                connection
                    .request_callback_with_detail(session_id, turn_id, kind, title, detail)
                    .map_err(|error| error.to_string())
            },
        );
        transport.send_all(frames.into_iter().flatten()).await
    }

    fn settle_callback(&mut self, work: DeferredWork) -> Option<DeferredWork> {
        match work {
            DeferredWork::ResolveCallback {
                callback_id,
                accepted,
                value,
                ..
            } if self.callbacks.holds(&callback_id) => {
                let _ = self.callbacks.answer(
                    &callback_id,
                    CallbackAnswer::resolved(accepted, value.as_deref()),
                );
                None
            }
            work => Some(work),
        }
    }

    async fn run_deferred(&mut self, work: DeferredWork) -> Result<Vec<Vec<u8>>, TransportError> {
        let live = self.events.clone();
        let sink: FrameSink = Arc::new(move |frame| {
            let _ = live.send(ServeEvent::Frame(frame));
        });
        let work = match self.server.execute_deferred(work, sink) {
            Execution::Done => return Ok(Vec::new()),
            Execution::Pending(pending) => {
                let driver = Arc::clone(&self.driver);
                spawn_frames(&mut self.tasks, self.events.clone(), async move {
                    let completed = pending.await;
                    for work in completed.deferred {
                        if let DeferredWork::InjectContext {
                            session_id,
                            content,
                            as_message,
                            inject_invoked_skill,
                        } = work
                        {
                            driver
                                .inject_context(
                                    &session_id,
                                    &content,
                                    as_message,
                                    inject_invoked_skill,
                                )
                                .map_err(TransportError::Driver)?;
                        }
                    }
                    Ok(completed.outbound)
                });
                return Ok(Vec::new());
            }
            Execution::Host(work) => *work,
        };
        let (server, driver, events) = (&self.server, &self.driver, &self.events);
        match work {
            work @ DeferredWork::RunTurn { .. } => {
                let reservation = server.reserve_turn(work).map_err(TransportError::Server)?;
                self.active
                    .insert((reservation.session_id.clone(), reservation.turn_id.clone()));
                let server = server.clone();
                let driver = Arc::clone(driver);
                let events = events.clone();
                let routes = Arc::clone(&self.routes);
                self.tasks.spawn(async move {
                    run_turn(server, driver, reservation, events, routes).await
                });
                Ok(Vec::new())
            }
            DeferredWork::InterruptTurn {
                session_id,
                turn_id,
            } => match driver.interrupt(&session_id, &turn_id) {
                Ok(()) => Ok(Vec::new()),
                Err(error) => server
                    .fail_turn_with(&session_id, &turn_id, public_driver_error(&error))
                    .map_err(TransportError::Server),
            },
            DeferredWork::SteerTurn {
                session_id,
                turn_id,
                content,
                inject_invoked_skill,
            } => driver
                .steer(&session_id, &turn_id, &content, inject_invoked_skill)
                .map(|()| Vec::new())
                .map_err(TransportError::Driver),
            DeferredWork::InjectContext {
                session_id,
                content,
                as_message,
                inject_invoked_skill,
            } => driver
                .inject_context(&session_id, &content, as_message, inject_invoked_skill)
                .map(|()| Vec::new())
                .map_err(TransportError::Driver),
            DeferredWork::ResolveCallback {
                session_id,
                turn_id,
                callback_id,
                accepted,
                value,
            } => driver
                .resolve_callback(
                    &session_id,
                    &turn_id,
                    &callback_id,
                    accepted,
                    value.as_deref(),
                )
                .map(|()| Vec::new())
                .map_err(TransportError::Driver),
            DeferredWork::CompactSession {
                request_id,
                session_id,
                working_directory,
                extra_instructions,
            } => {
                let server = server.clone();
                let driver = Arc::clone(driver);
                spawn_frames(&mut self.tasks, events.clone(), async move {
                    let batch = match driver
                        .compact(&session_id, &working_directory, &extra_instructions)
                        .await
                    {
                        Ok(compaction) => server.complete_manual_compaction(
                            request_id,
                            &session_id,
                            &compaction.summary,
                            compaction.hydrated,
                        ),
                        Err(error) => server.fail_manual_compaction(
                            request_id,
                            &session_id,
                            &error.to_string(),
                        ),
                    };
                    Ok(batch.outbound)
                });
                Ok(Vec::new())
            }
            DeferredWork::CloseResources {
                session_id,
                generation,
            } => server
                .close_resource_session(&session_id, generation)
                .await
                .map(|()| Vec::new())
                .map_err(TransportError::Server),
            _ => Ok(Vec::new()),
        }
    }
}

fn spawn_frames<F>(tasks: &mut JoinSet<()>, events: mpsc::UnboundedSender<ServeEvent>, work: F)
where
    F: Future<Output = Result<Vec<Vec<u8>>, TransportError>> + Send + 'static,
{
    tasks.spawn(async move {
        match work.await {
            Ok(frames) => {
                for frame in frames {
                    if events.send(ServeEvent::Frame(frame)).is_err() {
                        return;
                    }
                }
            }
            Err(error) => {
                let _ = events.send(ServeEvent::Failed(error));
            }
        }
    });
}

async fn run_turn<D>(
    server: AppServer,
    driver: Arc<D>,
    reservation: TurnReservation,
    events: mpsc::UnboundedSender<ServeEvent>,
    routes: TurnRoutes,
) where
    D: TurnDriver + 'static,
{
    let settle = |notification| ServeEvent::TurnSettled {
        session_id: reservation.session_id.clone(),
        turn_id: reservation.turn_id.clone(),
        notification,
    };
    match server.turn_started(&reservation.session_id, &reservation.turn_id) {
        Ok(frames) => {
            for frame in frames {
                let _ = events.send(ServeEvent::Frame(frame));
            }
        }
        Err(error) => {
            let _ = events.send(settle(Err(error)));
            return;
        }
    }
    let (observer, mut updates) = app_server_update_channel_for_turn(
        reservation.session_id.clone(),
        reservation.turn_id.clone(),
    );
    let (questions, mut asked) = mpsc::unbounded_channel();
    lock(&routes).insert(reservation.session_id.clone(), questions);
    let publish = |update: AppServerUpdate| -> Result<(), ServerError> {
        if let AppServerUpdate::StepCompleted {
            session_id,
            turn_completing,
        } = &update
        {
            let events = events.clone();
            schedule_title(
                &server,
                driver.as_ref(),
                session_id,
                *turn_completing,
                move |frame| {
                    let _ = events.send(ServeEvent::Frame(frame));
                },
            );
        }
        if let Some(bytes) = app_server_notification(&server, update)? {
            let _ = events.send(ServeEvent::Frame(bytes));
        }
        Ok(())
    };
    let drain = |updates: &mut mpsc::UnboundedReceiver<AppServerUpdate>| {
        while let Ok(update) = updates.try_recv() {
            publish(update)?;
        }
        Ok(())
    };
    let mut turn = Box::pin(driver.run_observed(&reservation, observer));
    let outcome = loop {
        let published = tokio::select! {
            outcome = &mut turn => break outcome,
            question = asked.recv() => match question {
                Some(question) => drain(&mut updates).map(|()| {
                    let _ = events.send(ServeEvent::Callback(question));
                }),
                None => Ok(()),
            },
            update = updates.recv() => update.map_or(Ok(()), publish),
        };
        if let Err(error) = published {
            let _ = events.send(settle(Err(error)));
            return;
        }
    };
    if let Err(error) = drain(&mut updates) {
        let _ = events.send(settle(Err(error)));
        return;
    }
    lock(&routes).remove(&reservation.session_id);
    let notification = match outcome {
        Ok(outcome) => {
            let stop_reason = outcome
                .stop_reason
                .is_limit()
                .then_some(vibe_core::events::PublicTurnStopReason::Limit);
            let error = public_turn_error(&outcome.stop_reason);
            server.complete_turn_with_details(
                &reservation.session_id,
                &reservation.turn_id,
                outcome.snapshot,
                stop_reason,
                error,
            )
        }
        Err(error) => server.fail_turn_with(
            &reservation.session_id,
            &reservation.turn_id,
            public_driver_error(&error),
        ),
    };
    let _ = events.send(settle(notification));
}

enum ServeEvent {
    Frame(Vec<u8>),
    Callback(InteractiveCallbackRequest),
    TurnSettled {
        session_id: String,
        turn_id: String,
        notification: Result<Vec<Vec<u8>>, ServerError>,
    },
    Failed(TransportError),
}

fn requests_fork(bytes: &[u8]) -> bool {
    let is_fork = |request: &serde_json::Value| {
        request
            .get("method")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|method| matches!(method, "session/fork" | "internal/session/fork"))
    };
    match serde_json::from_slice::<serde_json::Value>(bytes) {
        Ok(serde_json::Value::Array(batch)) => batch.iter().any(is_fork),
        Ok(request) => is_fork(&request),
        Err(_) => false,
    }
}

async fn fail_deferred(server: &AppServer, deferred: &[DeferredWork], message: &str) {
    for work in deferred {
        match work {
            DeferredWork::RunTurn {
                session_id,
                turn_id,
                ..
            } => {
                let _ = server.fail_turn(
                    session_id,
                    turn_id,
                    message,
                    vibe_core::events::TurnErrorCode::InternalError,
                );
            }
            DeferredWork::CloseResources {
                session_id,
                generation,
            } => {
                let _ = server.close_resource_session(session_id, *generation).await;
            }
            DeferredWork::RunUnifiedTurn(_)
            | DeferredWork::AttachUnified { .. }
            | DeferredWork::ReleaseUnifiedCallback { .. }
            | DeferredWork::InterruptTurn { .. }
            | DeferredWork::SteerTurn { .. }
            | DeferredWork::InjectContext { .. }
            | DeferredWork::ResolveCallback { .. }
            | DeferredWork::McpCatalog { .. }
            | DeferredWork::VibeCode { .. }
            | DeferredWork::CloudRequest { .. }
            | DeferredWork::ConfigureMcp { .. }
            | DeferredWork::ShellInterrupt { .. } => {}
            DeferredWork::ShellCommand {
                session_id,
                operation_id,
                ..
            } => server.release_shell_operation(session_id, operation_id),
            DeferredWork::CompactSession {
                request_id,
                session_id,
                ..
            } => {
                let _ = server.fail_manual_compaction(request_id.clone(), session_id, message);
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("transport I/O failed: {0}")]
    Io(io::Error),
    #[error("empty transport frame")]
    EmptyFrame,
    #[error("transport frame exceeded the {limit}-byte limit")]
    FrameTooLarge { limit: usize },
    #[error("app-server lifecycle failed: {0}")]
    Server(ServerError),
    #[error("turn driver failed: {0}")]
    Driver(DriverError),
}

#[cfg(test)]
mod transport_tests;
