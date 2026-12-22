use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::Engine as _;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use url::Url;

use crate::identity::{MetadataGetter, metadata_object, no_metadata, user_agent};
use crate::playback::{AudioOutput, CpalAudioOutput, PlaybackError, decode_wav};
use crate::settings::{CredentialLookup, SpeechSettings, resolve_credential};

const SPEECH_PATH: &str = "/v1/audio/speech";
const SPEECH_TIMEOUT: Duration = Duration::from_secs(60);
const EVENT_QUEUE_CAPACITY: usize = 16;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechFailure {
    pub message: String,
    pub class: String,
}

impl SpeechFailure {
    #[must_use]
    pub fn new(class: &str, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            class: class.to_owned(),
        }
    }
}

impl From<PlaybackError> for SpeechFailure {
    fn from(error: PlaybackError) -> Self {
        Self::new(error.class_name(), error.to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechEvent {
    PlaybackStarted {
        generation: u64,
    },
    Finished {
        generation: u64,
        error: Option<SpeechFailure>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechRequest {
    pub endpoint: Url,
    pub body: Value,
}

impl SpeechRequest {
    pub fn resolve(
        settings: &SpeechSettings,
        text: &str,
        metadata: &crate::identity::RequestMetadata,
    ) -> Result<Self, String> {
        let mut endpoint = Url::parse(&settings.api_base)
            .map_err(|error| format!("Speech API URL is invalid: {error}"))?;
        match endpoint.scheme() {
            "https" | "http" => {}
            scheme => return Err(format!("Speech API URL scheme `{scheme}` is unsupported")),
        }
        let prefix = endpoint.path().trim_end_matches('/').to_owned();
        endpoint.set_path(&format!("{prefix}{SPEECH_PATH}"));
        endpoint.set_query(None);
        Ok(Self {
            endpoint,
            body: json!({
                "model": settings.model,
                "input": text,
                "voice_id": settings.voice,
                "response_format": settings.response_format,
                "stream": false,
                "metadata": metadata_object(metadata),
            }),
        })
    }
}

pub type SpeechFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<u8>, SpeechFailure>> + Send + 'a>>;

pub trait SpeechClient: Send + Sync + 'static {
    fn speak<'a>(&'a self, text: &'a str) -> SpeechFuture<'a>;
}

pub struct HttpSpeechClient {
    client: reqwest::Client,
    settings: SpeechSettings,
    credential: SecretString,
    metadata: MetadataGetter,
}

impl HttpSpeechClient {
    pub fn new(
        settings: SpeechSettings,
        credential: String,
        metadata: MetadataGetter,
    ) -> Result<Self, String> {
        SpeechRequest::resolve(&settings, "", &Vec::new())?;
        let client = reqwest::Client::builder()
            .timeout(SPEECH_TIMEOUT)
            .build()
            .map_err(|error| format!("Speech transport could not start: {error}"))?;
        Ok(Self {
            client,
            settings,
            credential: SecretString::from(credential),
            metadata,
        })
    }
}

impl SpeechClient for HttpSpeechClient {
    fn speak<'a>(&'a self, text: &'a str) -> SpeechFuture<'a> {
        Box::pin(async move {
            let request = SpeechRequest::resolve(&self.settings, text, &(self.metadata)())
                .map_err(|error| SpeechFailure::new("SDKError", error))?;
            let response = self
                .client
                .post(request.endpoint.clone())
                .bearer_auth(self.credential.expose_secret())
                .header(reqwest::header::USER_AGENT, user_agent())
                .json(&request.body)
                .send()
                .await
                .map_err(|error| {
                    SpeechFailure::new(
                        transport_class(&error),
                        format!("Speech request failed: {}", transport_reason(&error)),
                    )
                })?;
            let status = response.status();
            if !status.is_success() {
                return Err(SpeechFailure::new(
                    "SDKError",
                    format!("Speech request was refused with status {status}"),
                ));
            }
            let payload: Value = response.json().await.map_err(|error| {
                SpeechFailure::new(
                    "ResponseValidationError",
                    format!("Speech response is invalid: {error}"),
                )
            })?;
            let encoded = payload
                .get("audio_data")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    SpeechFailure::new(
                        "ResponseValidationError",
                        "Speech response carries no audio",
                    )
                })?;
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .map_err(|error| {
                    SpeechFailure::new(
                        "Error",
                        format!("Spoken audio could not be decoded: {error}"),
                    )
                })
        })
    }
}

fn transport_class(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "ReadTimeout"
    } else if error.is_connect() {
        "ConnectError"
    } else {
        "TransportError"
    }
}

fn transport_reason(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        return "the request timed out".to_owned();
    }
    if error.is_connect() {
        return "the speech endpoint could not be reached".to_owned();
    }
    if error.is_decode() {
        return "the response could not be read".to_owned();
    }
    "the request did not complete".to_owned()
}

struct ActiveSpeech {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

pub struct SpeechManager {
    client: Result<Arc<dyn SpeechClient>, String>,
    output: Arc<dyn AudioOutput>,
    credentials: CredentialLookup,
    metadata: MetadataGetter,
    events_tx: mpsc::Sender<SpeechEvent>,
    events_rx: mpsc::Receiver<SpeechEvent>,
    running: Vec<ActiveSpeech>,
    playing: Arc<AtomicBool>,
}

impl SpeechManager {
    #[must_use]
    pub fn production(
        config_view: &Value,
        credentials: CredentialLookup,
        metadata: MetadataGetter,
    ) -> Self {
        Self::with_output(
            config_view,
            Arc::new(CpalAudioOutput),
            credentials,
            metadata,
        )
    }

    #[must_use]
    pub fn with_output(
        config_view: &Value,
        output: Arc<dyn AudioOutput>,
        credentials: CredentialLookup,
        metadata: MetadataGetter,
    ) -> Self {
        let mut manager = Self::empty(output, credentials, metadata);
        manager.resync(config_view);
        manager
    }

    #[must_use]
    pub fn scripted(client: Arc<dyn SpeechClient>, output: Arc<dyn AudioOutput>) -> Self {
        let mut manager = Self::empty(output, Arc::new(|_: &str| None), no_metadata());
        manager.client = Ok(client);
        manager
    }

    fn empty(
        output: Arc<dyn AudioOutput>,
        credentials: CredentialLookup,
        metadata: MetadataGetter,
    ) -> Self {
        let (events_tx, events_rx) = mpsc::channel(EVENT_QUEUE_CAPACITY);
        Self {
            client: Err("Narration is not configured".to_owned()),
            output,
            credentials,
            metadata,
            events_tx,
            events_rx,
            running: Vec::new(),
            playing: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn resync(&mut self, config_view: &Value) {
        self.client = SpeechSettings::from_config_view(config_view).and_then(|settings| {
            let credential = resolve_credential(&settings.api_key_env_var, &self.credentials);
            let client: Arc<dyn SpeechClient> = Arc::new(HttpSpeechClient::new(
                settings,
                credential,
                Arc::clone(&self.metadata),
            )?);
            Ok(client)
        });
    }

    #[must_use]
    pub fn available(&self) -> bool {
        self.client.is_ok()
    }

    pub fn speak(&mut self, generation: u64, text: String) {
        let client = match self.client.as_ref() {
            Ok(client) => Arc::clone(client),
            Err(reason) => {
                self.settle_now(generation, SpeechFailure::new("KeyError", reason.clone()));
                return;
            }
        };
        let (stop, stop_rx) = watch::channel(false);
        let speech = Speech {
            generation,
            client,
            output: Arc::clone(&self.output),
            events: self.events_tx.clone(),
            playing: Arc::clone(&self.playing),
        };
        let task = tokio::spawn(speech.run(text, stop_rx));
        self.reap_finished();
        self.running.push(ActiveSpeech { stop, task });
    }

    pub fn stop(&mut self) {
        for active in &self.running {
            let _ = active.stop.send(true);
        }
    }

    #[must_use]
    pub fn try_next_event(&mut self) -> Option<SpeechEvent> {
        let event = self.events_rx.try_recv().ok();
        self.reap_finished();
        event
    }

    pub async fn next_event(&mut self) -> Option<SpeechEvent> {
        let event = self.events_rx.recv().await;
        self.reap_finished();
        event
    }

    pub async fn shutdown(&mut self) {
        self.stop();
        for mut active in self.running.drain(..) {
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, &mut active.task)
                .await
                .is_err()
            {
                active.task.abort();
                let _ = active.task.await;
            }
        }
    }

    fn settle_now(&mut self, generation: u64, failure: SpeechFailure) {
        let _ = self.events_tx.try_send(SpeechEvent::Finished {
            generation,
            error: Some(failure),
        });
    }

    fn reap_finished(&mut self) {
        self.running.retain(|active| !active.task.is_finished());
    }
}

impl Drop for SpeechManager {
    fn drop(&mut self) {
        for active in self.running.drain(..) {
            let _ = active.stop.send(true);
            active.task.abort();
        }
    }
}

struct Speech {
    generation: u64,
    client: Arc<dyn SpeechClient>,
    output: Arc<dyn AudioOutput>,
    events: mpsc::Sender<SpeechEvent>,
    playing: Arc<AtomicBool>,
}

impl Speech {
    async fn settle(&self, error: Option<SpeechFailure>) {
        let _ = self
            .events
            .send(SpeechEvent::Finished {
                generation: self.generation,
                error,
            })
            .await;
    }

    async fn run(self, text: String, mut stop: watch::Receiver<bool>) {
        let spoken = tokio::select! {
            result = self.client.speak(&text) => result,
            _ = stop.changed() => return,
        };
        let payload = match spoken {
            Ok(payload) => payload,
            Err(error) => return self.settle(Some(error)).await,
        };
        let _ = self
            .events
            .send(SpeechEvent::PlaybackStarted {
                generation: self.generation,
            })
            .await;
        if self
            .playing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return self
                .settle(Some(PlaybackError::AlreadyPlaying.into()))
                .await;
        }
        let stopped = self.play(&payload, &mut stop).await;
        self.playing.store(false, Ordering::Release);
        match stopped {
            Ok(true) => {}
            Ok(false) => self.settle(None).await,
            Err(failure) => self.settle(Some(failure)).await,
        }
    }

    async fn play(
        &self,
        payload: &[u8],
        stop: &mut watch::Receiver<bool>,
    ) -> Result<bool, SpeechFailure> {
        let decoded = decode_wav(payload)
            .map_err(|error| SpeechFailure::new(error.class, error.to_string()))?;
        if *stop.borrow() {
            return Ok(true);
        }
        let output = Arc::clone(&self.output);
        let mut playback = match tokio::task::spawn_blocking(move || output.start(decoded)).await {
            Ok(Ok(playback)) => playback,
            Ok(Err(error)) => return Err(error.into()),
            Err(error) => {
                return Err(SpeechFailure::new(
                    "AudioBackendUnavailableError",
                    format!("Audio output worker failed: {error}"),
                ));
            }
        };
        let stopped = tokio::select! {
            () = playback.finished() => false,
            _ = stop.changed() => true,
        };
        let _ = tokio::task::spawn_blocking(move || drop(playback)).await;
        Ok(stopped)
    }
}

#[cfg(test)]
#[path = "speech_tests.rs"]
mod speech_tests;
