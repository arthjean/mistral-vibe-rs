use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use vibe_core::sync::lock;
use vibe_core::telemetry::TelemetryRecord;
use vibe_voice::capture::{AudioRecorder, CpalRecorder};
use vibe_voice::identity::{MetadataGetter, audio_request_metadata};
use vibe_voice::settings::CredentialLookup;
use vibe_voice::transcribe::{TranscribeClient, client_from_view};
use vibe_voice::{StartRequest, TranscribeState, VoiceEvent};

use super::chat_input::{InputEffect, InputEvent};
use super::setup::persisted_credential;

mod state;

pub use state::VoicePhase;
pub(crate) use state::{VoiceCommand, VoiceState, VoiceUpdate, VoiceUpdateOutcome};
pub(crate) use vibe_voice::{SpeechEvent, SpeechManager};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

const PEAK_LEVELS: f32 = 8.0;

pub(super) type ClientFactory =
    Arc<dyn Fn(&Value) -> Option<Arc<dyn TranscribeClient>> + Send + Sync>;

pub(super) fn audio_credentials(vibe_home: &Path) -> CredentialLookup {
    let vibe_home = vibe_home.to_path_buf();
    Arc::new(move |name: &str| persisted_credential(&vibe_home, name))
}

pub(super) fn audio_metadata(session_id: &Arc<std::sync::Mutex<String>>) -> MetadataGetter {
    let session_id = Arc::clone(session_id);
    Arc::new(move || {
        let session_id = lock(&session_id).clone();
        audio_request_metadata(&session_id, None)
    })
}

pub(super) struct VoiceManager {
    enabled: bool,
    view: Value,
    recorder: Arc<dyn AudioRecorder>,
    client_factory: ClientFactory,
    credentials: CredentialLookup,
    manager: Option<vibe_voice::VoiceManager>,
    events_tx: mpsc::UnboundedSender<VoiceEvent>,
    events_rx: mpsc::UnboundedReceiver<VoiceEvent>,
    replies_tx: mpsc::UnboundedSender<InputEvent>,
    replies_rx: mpsc::UnboundedReceiver<InputEvent>,
    pending: VecDeque<InputEvent>,
    starting: Option<JoinHandle<()>>,
    stopping: Vec<JoinHandle<()>>,
    telemetry: Vec<TelemetryRecord>,
}

impl VoiceManager {
    pub(super) fn production(
        config_view: &Value,
        credentials: CredentialLookup,
        metadata: MetadataGetter,
        enabled: bool,
    ) -> Self {
        Self::new(
            config_view,
            Arc::new(CpalRecorder::new()),
            {
                let credentials = Arc::clone(&credentials);
                Arc::new(move |view: &Value| {
                    client_from_view(view, &credentials, Arc::clone(&metadata))
                })
            },
            credentials,
            enabled,
        )
    }

    pub(super) fn new(
        config_view: &Value,
        recorder: Arc<dyn AudioRecorder>,
        client_factory: ClientFactory,
        credentials: CredentialLookup,
        enabled: bool,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let (replies_tx, replies_rx) = mpsc::unbounded_channel();
        let mut manager = Self {
            enabled,
            view: config_view.clone(),
            recorder,
            client_factory,
            credentials,
            manager: None,
            events_tx,
            events_rx,
            replies_tx,
            replies_rx,
            pending: VecDeque::new(),
            starting: None,
            stopping: Vec::new(),
            telemetry: Vec::new(),
        };
        if enabled {
            manager.materialize();
        }
        manager
    }

    fn materialize(&mut self) -> vibe_voice::VoiceManager {
        if let Some(manager) = &self.manager {
            return manager.clone();
        }
        let manager = vibe_voice::VoiceManager::new(
            Arc::clone(&self.recorder),
            (self.client_factory)(&self.view),
            Arc::clone(&self.credentials),
            self.events_tx.clone(),
        );
        self.manager = Some(manager.clone());
        manager
    }

    pub(super) fn resync(&mut self, config_view: &Value) {
        self.view = config_view.clone();
    }

    pub(super) const fn enabled(&self) -> bool {
        self.enabled
    }

    pub(super) fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if self.manager.is_none() && !enabled {
            return;
        }
        let manager = self.materialize();
        if !enabled {
            manager.cancel_recording();
        }
    }

    pub(super) fn apply_effects(&mut self, effects: &[InputEffect], generation: u64) {
        for effect in effects {
            match effect {
                InputEffect::RecordingStartRequested => self.start(generation),
                InputEffect::RecordingStopRequested => self.stop(),
                InputEffect::RecordingCancelRequested => {
                    if let Some(manager) = &self.manager {
                        manager.cancel_recording();
                    }
                }
                _ => {}
            }
        }
    }

    fn start(&mut self, generation: u64) {
        if !self.enabled {
            let _ = self.replies_tx.send(InputEvent::VoiceStartResolved {
                generation,
                error: Some("Voice mode is disabled".to_owned()),
            });
            return;
        }
        let manager = self.materialize();
        let request = StartRequest {
            tag: generation,
            sample_rate: self
                .view
                .pointer("/transcription/model/sampleRate")
                .and_then(Value::as_u64)
                .and_then(|rate| u32::try_from(rate).ok())
                .unwrap_or(16_000),
            api_key_env_var: self
                .view
                .pointer("/transcription/provider/apiKeyEnvVar")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        };
        let previous = self.starting.take();
        let replies = self.replies_tx.clone();
        self.starting = Some(tokio::spawn(async move {
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            if let Err(error) = manager.start_recording(request).await {
                let _ = replies.send(InputEvent::VoiceStartResolved {
                    generation,
                    error: Some(error.0),
                });
            }
        }));
    }

    fn stop(&mut self) {
        let Some(manager) = self.manager.clone() else {
            return;
        };
        self.stopping.retain(|task| !task.is_finished());
        self.stopping.push(tokio::spawn(async move {
            manager.stop_recording().await;
        }));
    }

    pub(super) fn peak_level(&self) -> u8 {
        let peak = self
            .manager
            .as_ref()
            .map_or(0.0, vibe_voice::VoiceManager::peak);
        (peak * PEAK_LEVELS).clamp(0.0, PEAK_LEVELS - 1.0) as u8
    }

    pub(super) fn try_next_event(&mut self) -> Option<InputEvent> {
        if let Some(event) = self.pending.pop_front() {
            return Some(event);
        }
        while let Ok(event) = self.events_rx.try_recv() {
            if let Some(event) = self.translate(event) {
                return Some(event);
            }
        }
        self.replies_rx.try_recv().ok()
    }

    fn translate(&mut self, event: VoiceEvent) -> Option<InputEvent> {
        Some(match event {
            VoiceEvent::Telemetry(record) => {
                self.telemetry.push(record);
                return None;
            }
            VoiceEvent::State { tag, state } => match state {
                TranscribeState::Recording => InputEvent::VoiceStartResolved {
                    generation: tag,
                    error: None,
                },
                TranscribeState::Flushing => InputEvent::VoiceStopResolved {
                    generation: tag,
                    error: None,
                },
                TranscribeState::Idle => InputEvent::VoiceDone { generation: tag },
            },
            VoiceEvent::Text { tag, text } => InputEvent::VoiceTranscriptDelta {
                text,
                generation: tag,
            },
            VoiceEvent::Error { tag, message } => InputEvent::VoiceError {
                generation: tag,
                message,
            },
            VoiceEvent::Notice { tag, message } => InputEvent::VoiceNotice {
                generation: tag,
                message,
            },
        })
    }

    pub(crate) fn take_telemetry(&mut self) -> Vec<TelemetryRecord> {
        while let Ok(event) = self.events_rx.try_recv() {
            if let Some(event) = self.translate(event) {
                self.pending.push_back(event);
            }
        }
        std::mem::take(&mut self.telemetry)
    }

    pub(super) async fn shutdown(&mut self) {
        if let Some(task) = self.starting.take() {
            task.abort();
        }
        for task in self.stopping.drain(..) {
            task.abort();
        }
        if let Some(manager) = &self.manager {
            let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, manager.close()).await;
        }
    }
}

impl Drop for VoiceManager {
    fn drop(&mut self) {
        if let Some(task) = self.starting.take() {
            task.abort();
        }
        for task in self.stopping.drain(..) {
            task.abort();
        }
        if let Some(manager) = &self.manager {
            manager.cancel_recording();
        }
    }
}

#[cfg(test)]
#[path = "voice/tests.rs"]
mod tests;
