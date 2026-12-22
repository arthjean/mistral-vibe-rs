use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinHandle};
use vibe_core::sync::lock;
use vibe_core::telemetry::TelemetryRecord;

use crate::capture::{AudioRecorder, AudioStream, RecorderError};
use crate::settings::{CredentialLookup, credential_missing};
use crate::tracking::TranscriptionTracking;
use crate::transcribe::{TranscribeClient, TranscribeEvent};

pub const TRANSCRIPTION_DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

pub const NO_SPEECH_NOTICE: &str = "No speech detected";
pub const TIMED_OUT_ERROR: &str = "Transcription timed out";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TranscribeState {
    #[default]
    Idle,
    Recording,
    Flushing,
}

impl TranscribeState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Recording => "recording",
            Self::Flushing => "flushing",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum VoiceEvent {
    State { tag: u64, state: TranscribeState },
    Text { tag: u64, text: String },
    Error { tag: u64, message: String },
    Notice { tag: u64, message: String },
    Telemetry(TelemetryRecord),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartRequest {
    pub tag: u64,
    pub sample_rate: u32,
    pub api_key_env_var: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingStartError(pub String);

impl std::fmt::Display for RecordingStartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Stop,
    Cancel,
}

#[derive(Default)]
struct Inner {
    state: TranscribeState,
    tag: u64,
    run: u64,
    starting: bool,
    pending: Option<Pending>,
    task: Option<JoinHandle<()>>,
    abort: Option<AbortHandle>,
    tracking: TranscriptionTracking,
}

struct Shared {
    recorder: Arc<dyn AudioRecorder>,
    client: Option<Arc<dyn TranscribeClient>>,
    credentials: CredentialLookup,
    events: mpsc::UnboundedSender<VoiceEvent>,
    drain_timeout: Duration,
    inner: Mutex<Inner>,
}

impl Shared {
    fn emit(&self, event: VoiceEvent) {
        let _ = self.events.send(event);
    }

    fn set_state(&self, inner: &mut Inner, state: TranscribeState) {
        if inner.state == state {
            return;
        }
        inner.state = state;
        self.emit(VoiceEvent::State {
            tag: inner.tag,
            state,
        });
    }

    fn finish(&self, run: u64) {
        let mut inner = lock(&self.inner);
        if inner.run != run {
            return;
        }
        let tag = inner.tag;
        self.set_state(&mut inner, TranscribeState::Idle);
        if inner.tracking.transcript_length() == 0
            && !self.recorder.has_signal()
            && inner.tracking.recorded_long_enough_for_signal()
        {
            let message = no_audio_detected_message();
            self.emit(VoiceEvent::Telemetry(inner.tracking.error_event(&message)));
            self.emit(VoiceEvent::Error { tag, message });
            return;
        }
        if inner.tracking.transcript_length() == 0 {
            self.emit(VoiceEvent::Notice {
                tag,
                message: NO_SPEECH_NOTICE.to_owned(),
            });
        }
        self.emit(VoiceEvent::Telemetry(inner.tracking.done_event()));
    }

    fn fail(&self, run: u64, message: String) {
        let mut inner = lock(&self.inner);
        if inner.run != run {
            return;
        }
        let tag = inner.tag;
        self.recorder.cancel();
        self.set_state(&mut inner, TranscribeState::Idle);
        self.emit(VoiceEvent::Telemetry(inner.tracking.error_event(&message)));
        self.emit(VoiceEvent::Error { tag, message });
    }
}

#[derive(Clone)]
pub struct VoiceManager {
    shared: Arc<Shared>,
}

impl VoiceManager {
    #[must_use]
    pub fn new(
        recorder: Arc<dyn AudioRecorder>,
        client: Option<Arc<dyn TranscribeClient>>,
        credentials: CredentialLookup,
        events: mpsc::UnboundedSender<VoiceEvent>,
    ) -> Self {
        Self::with_drain_timeout(
            recorder,
            client,
            credentials,
            events,
            TRANSCRIPTION_DRAIN_TIMEOUT,
        )
    }

    #[must_use]
    pub(crate) fn with_drain_timeout(
        recorder: Arc<dyn AudioRecorder>,
        client: Option<Arc<dyn TranscribeClient>>,
        credentials: CredentialLookup,
        events: mpsc::UnboundedSender<VoiceEvent>,
        drain_timeout: Duration,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                recorder,
                client,
                credentials,
                events,
                drain_timeout,
                inner: Mutex::new(Inner::default()),
            }),
        }
    }

    #[must_use]
    pub fn state(&self) -> TranscribeState {
        lock(&self.shared.inner).state
    }

    #[must_use]
    pub fn is_starting(&self) -> bool {
        lock(&self.shared.inner).starting
    }

    #[must_use]
    pub fn peak(&self) -> f32 {
        self.shared.recorder.peak()
    }

    pub async fn start_recording(&self, request: StartRequest) -> Result<(), RecordingStartError> {
        let client = {
            let mut inner = lock(&self.shared.inner);
            if inner.state != TranscribeState::Idle || inner.starting {
                return Ok(());
            }
            let Some(client) = self.shared.client.clone() else {
                return Err(RecordingStartError(
                    "Transcribe client is not available".to_owned(),
                ));
            };
            if credential_missing(&request.api_key_env_var, &self.shared.credentials) {
                return Err(RecordingStartError(format!(
                    "Voice transcription needs an API key: set {}",
                    request.api_key_env_var
                )));
            }
            inner.starting = true;
            inner.pending = None;
            client
        };
        let recorder = Arc::clone(&self.shared.recorder);
        let sample_rate = request.sample_rate;
        let opened = tokio::task::spawn_blocking(move || recorder.start(sample_rate)).await;
        let pending = {
            let mut inner = lock(&self.shared.inner);
            inner.starting = false;
            let audio = match opened {
                Ok(Ok(audio)) => audio,
                Ok(Err(error)) => return Err(start_error(error)),
                Err(error) => {
                    return Err(RecordingStartError(format!(
                        "Audio backend is unavailable: {error}"
                    )));
                }
            };
            if inner.pending == Some(Pending::Cancel) {
                inner.pending = None;
                drop(inner);
                self.shared.recorder.cancel();
                return Ok(());
            }
            inner.tracking.reset();
            inner.tag = request.tag;
            inner.run = inner.run.wrapping_add(1);
            self.shared
                .set_state(&mut inner, TranscribeState::Recording);
            let task = tokio::spawn(run_transcription(
                Arc::clone(&self.shared),
                inner.run,
                request.tag,
                client,
                audio,
            ));
            inner.abort = Some(task.abort_handle());
            inner.task = Some(task);
            inner.pending.take()
        };
        if pending == Some(Pending::Stop) {
            self.stop_recording().await;
        }
        Ok(())
    }

    pub async fn stop_recording(&self) {
        let (run, task) = {
            let mut inner = lock(&self.shared.inner);
            if inner.starting {
                inner.pending = Some(Pending::Stop);
                return;
            }
            if inner.state != TranscribeState::Recording {
                return;
            }
            self.shared.set_state(&mut inner, TranscribeState::Flushing);
            (inner.run, inner.task.take())
        };
        let shared = Arc::clone(&self.shared);
        let stopped = tokio::task::spawn_blocking(move || {
            let mut inner = lock(&shared.inner);
            if inner.run != run {
                return false;
            }
            let duration = shared.recorder.stop();
            inner.tracking.set_recording_duration(duration);
            true
        })
        .await
        .unwrap_or(false);
        if !stopped {
            return;
        }
        if let Some(task) = task {
            let abort = task.abort_handle();
            if tokio::time::timeout(self.shared.drain_timeout, task)
                .await
                .is_err()
            {
                abort.abort();
                let inner = lock(&self.shared.inner);
                if inner.run != run {
                    return;
                }
                self.shared.emit(VoiceEvent::Telemetry(
                    inner.tracking.error_event(TIMED_OUT_ERROR),
                ));
                self.shared.emit(VoiceEvent::Error {
                    tag: inner.tag,
                    message: TIMED_OUT_ERROR.to_owned(),
                });
            }
        }
        let mut inner = lock(&self.shared.inner);
        if inner.run != run {
            return;
        }
        inner.abort = None;
        self.shared.set_state(&mut inner, TranscribeState::Idle);
    }

    pub fn cancel_recording(&self) {
        let mut inner = lock(&self.shared.inner);
        if inner.starting {
            inner.pending = Some(Pending::Cancel);
            return;
        }
        if inner.state == TranscribeState::Idle {
            return;
        }
        self.shared.recorder.cancel();
        if let Some(abort) = inner.abort.take() {
            abort.abort();
        }
        inner.task = None;
        self.shared.set_state(&mut inner, TranscribeState::Idle);
        let event = inner.tracking.cancel_event();
        self.shared.emit(VoiceEvent::Telemetry(event));
    }

    pub async fn close(&self) {
        let task = lock(&self.shared.inner).task.take();
        self.cancel_recording();
        if let Some(task) = task {
            let _ = task.await;
        }
    }
}

async fn run_transcription(
    shared: Arc<Shared>,
    run_id: u64,
    tag: u64,
    client: Arc<dyn TranscribeClient>,
    audio: AudioStream,
) {
    let (sender, mut events) = mpsc::unbounded_channel();
    let mut run = client.transcribe(audio, sender);
    let mut finished = false;
    let failure = loop {
        tokio::select! {
            event = events.recv() => match event {
                None => break None,
                Some(TranscribeEvent::TextDelta(text)) => {
                    lock(&shared.inner).tracking.record_text(&text);
                    shared.emit(VoiceEvent::Text { tag, text });
                }
                Some(TranscribeEvent::Error(message)) => break Some(message),
                Some(TranscribeEvent::SessionCreated { request_id }) => {
                    let mut inner = lock(&shared.inner);
                    inner.tracking.set_recording_id(request_id);
                    let event = inner.tracking.start_event();
                    drop(inner);
                    shared.emit(VoiceEvent::Telemetry(event));
                }
                Some(TranscribeEvent::Done) => {}
            },
            () = &mut run, if !finished => finished = true,
        }
    };
    drop(run);
    match failure {
        Some(message) => shared.fail(run_id, message),
        None => shared.finish(run_id),
    }
}

fn start_error(error: RecorderError) -> RecordingStartError {
    RecordingStartError(match error {
        RecorderError::AlreadyRecording => "Recording is already in progress".to_owned(),
        RecorderError::BackendUnavailable(detail) => {
            format!("Audio backend is unavailable: {detail}")
        }
        RecorderError::NoInputDevice => {
            format!("No audio input device found.{}", mic_access_hint())
        }
    })
}

#[must_use]
pub fn mic_access_hint() -> &'static str {
    mic_access_hint_for(&vibe_core::telemetry::platform_id())
}

#[must_use]
pub fn mic_access_hint_for(platform: &str) -> &'static str {
    match platform {
        "darwin" => " Allow it under System Settings → Privacy & Security → Microphone.",
        "windows" => " Allow it under Settings → Privacy & security → Microphone.",
        _ => "",
    }
}

#[must_use]
pub fn no_audio_detected_message() -> String {
    format!(
        "The microphone picked up no audio; make sure your terminal may use it.{}",
        mic_access_hint()
    )
}

#[cfg(test)]
#[path = "manager_tests.rs"]
mod manager_tests;
