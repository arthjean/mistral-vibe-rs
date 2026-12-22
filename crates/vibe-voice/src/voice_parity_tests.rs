use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use serde::Deserialize;
use serde_json::Value;
use toml::Table;

use vibe_core::config::registry::default_document;
use vibe_core::config::{ConfigPaths, ConfigSnapshot, LayeredConfig};
use vibe_core::parity::debt::{Debt, Note, assert_notes};
use vibe_core::parity::is_pin_commit;
use vibe_core::parity::replay::pinned_reference;

use super::manager::TRANSCRIPTION_DRAIN_TIMEOUT;
use super::playback::{PLAYBACK_BUFFER_MS, PLAYBACK_SAMPLE_WIDTH};
use super::settings::{
    CredentialLookup, SpeechSettings, TranscriptionSettings, credential_missing,
};
use super::speech::SpeechRequest;
use super::transcribe::{RealtimeEndpoint, session_update};

mod behavior;

const CORPUS_RELATIVE: &str = "crates/vibe-voice/tests/voice/corpus.json";
const HEADING: &str = "voice parity:";
const CAPTURE_SCRIPT: &str = "scripts/parity/voice.py";
const CORPUS_SCHEMA_VERSION: u32 = 4;
const MINIMUM_SCENARIOS: usize = 200;
const CONFIG_FILE: &str = "config.toml";

const FAMILIES: [&str; 12] = [
    "constants",
    "transcriptionResolution",
    "speechResolution",
    "wireFrames",
    "captureSignal",
    "audioDevices",
    "decodeWav",
    "transcribeStream",
    "voiceManager",
    "narrator",
    "narrationService",
    "acpBridge",
];

const METADATA: [&str; 4] = ["schemaVersion", "reference", "note", "documents"];

const DIVERGENCES: &[(&str, &str)] = &[
    (
        "constants/providerApiKeyEnvVarDefault/*",
        "ACCEPTED: the reference defaults a provider entry's `api_key_env_var` to the empty string \
         and fills it per shipped provider, so the field default and the shipped value differ; \
         this port materializes whole provider entries in its default document, and the defaults \
         view it answers with here is the shipped variable rather than the field default",
    ),
    (
        "constants/recordingModes/*",
        "ACCEPTED: the reference selects between a buffered and a streaming recorder, and this \
         port streams unconditionally, so it names no recording mode; \
         docs/parity.md records the streaming-only surface",
    ),
    (
        "transcriptionResolution/cause/*",
        "ACCEPTED: the reference raises on a document whose active alias or provider resolves to \
         nothing and loses its whole configuration with it, while this port's view falls back to \
         the first declared entry and keeps serving the document; the fallback is the published \
         behavior `crates/vibe-core/src/config/view.rs` documents, and US-208 makes a session \
         address whatever it resolves to",
    ),
    (
        "transcriptionResolution/configView/*",
        "ACCEPTED: the same divergence read at the projection; a resolution failure takes the \
         reference's whole `ConfigView` down and this port publishes a view for every document it \
         loads",
    ),
    (
        "speechResolution/cause/*",
        "ACCEPTED: as above, on the read-aloud surface",
    ),
    (
        "speechResolution/configView/*",
        "ACCEPTED: as above, on the read-aloud surface",
    ),
    (
        "voiceManager/listener/no-audio",
        "ACCEPTED: the reference's no-audio error (`_no_audio_detected_message`, \
         `vibe/cli/voice_manager/voice_manager.py`) is authored prose NOTICE keeps out, so \
         `crate::manager::no_audio_detected_message` names the same cause and next step in this \
         port's own words, which the prose digest reports",
    ),
    (
        "voiceManager/telemetry/no-audio",
        "ACCEPTED: the same message, carried as the error event's `error_message`",
    ),
];

const DEBT_NOTES: &[Note] = &[
    Note {
        scenarios: &["transcribe-provider-without-credential"],
        pointers: &["/wireFrames/transcription.refused"],
        reason: "from the v3 pin the reference resolves the realtime credential before it opens \
                 a stream and ends the stream on an error event when a provider names no \
                 variable (`resolve_snapshot`, `vibe/cli/transcribe/mistral_transcribe_client.py`); \
                 this port's voice manager refuses only a named variable that resolves to \
                 nothing (`credential_missing` in `crates/vibe-voice/src/settings.rs`) and opens \
                 the stream with an empty key",
    },
    Note {
        scenarios: &["speech-provider-without-credential"],
        pointers: &["/wireFrames/speech.refused"],
        reason: "from the v3 pin the reference resolves the speech credential before it builds a \
                 request and raises when a provider names no variable (`resolve_snapshot`, \
                 `vibe/cli/tts/mistral_tts_client.py`); this port's speech manager posts with \
                 whatever the variable resolves to, an empty key included (`resolve_credential` \
                 in `crate::speech`)",
    },
];

fn gap_address(key: &str) -> Option<(&str, String)> {
    let mut parts = key.splitn(3, '/');
    let (Some(family), Some(field), Some(case)) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    Some((case, format!("/{family}/{field}")))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Corpus {
    schema_version: u32,
    reference: Reference,
    #[expect(dead_code, reason = "the note documents the file for its readers")]
    note: String,
    documents: Vec<Document>,
    constants: Constants,
    transcription_resolution: Vec<TranscriptionCase>,
    speech_resolution: Vec<SpeechCase>,
    wire_frames: Vec<FrameCase>,
    capture_signal: Vec<behavior::SignalCase>,
    audio_devices: Vec<behavior::DeviceCase>,
    decode_wav: Vec<behavior::WavCase>,
    transcribe_stream: Vec<behavior::StreamCase>,
    voice_manager: Vec<behavior::VoiceCase>,
    narrator: Vec<behavior::NarratorCase>,
    narration_service: Vec<behavior::NarrationCase>,
    #[expect(
        dead_code,
        reason = "replayed by the editor adapter that owns the bridge, in \
                  crates/vibe-acp/src/agent/voice/voice_parity_tests.rs"
    )]
    acp_bridge: Vec<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Reference {
    commit: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Document {
    id: String,
    toml: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Constants {
    transcribe: SurfaceConstants,
    speech: SurfaceConstants,
    vocabularies: Vocabularies,
    transcription_drain_timeout_seconds: f64,
    playback: Playback,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SurfaceConstants {
    active_alias: String,
    model_name: String,
    provider_name: String,
    api_base: String,
    api_key_env_var: String,
    model_field_defaults: Table,
    provider_field_defaults: Table,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Vocabularies {
    audio_client: Vec<String>,
    transcription_encoding: Vec<String>,
    speech_output_format: Vec<String>,
    recording_mode: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Playback {
    buffer_ms: u32,
    sample_width: u32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TranscriptionCase {
    case: String,
    outcome: String,
    #[serde(default)]
    error: Option<Failure>,
    #[serde(default)]
    model: Option<TranscribeModel>,
    #[serde(default)]
    provider: Option<AudioProvider>,
    validation_warnings: usize,
    config_view: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpeechCase {
    case: String,
    outcome: String,
    #[serde(default)]
    error: Option<Failure>,
    #[serde(default)]
    model: Option<SpeechModel>,
    #[serde(default)]
    provider: Option<AudioProvider>,
    validation_warnings: usize,
    config_view: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Failure {
    stage: String,
    r#type: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TranscribeModel {
    name: String,
    sample_rate: i64,
    encoding: String,
    language: String,
    target_streaming_delay_ms: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpeechModel {
    name: String,
    voice: String,
    response_format: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AudioProvider {
    api_base: String,
    api_key_env_var: String,
    client: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FrameCase {
    case: String,
    #[serde(default)]
    transcription: Option<TranscriptionFrame>,
    #[serde(default)]
    speech: Option<SpeechFrame>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TranscriptionFrame {
    #[serde(default)]
    endpoint_url: Option<String>,
    #[serde(default)]
    header_names: Option<Vec<String>>,
    #[serde(default)]
    refusal: Option<Refusal>,
    server_url: String,
    model: String,
    audio_format: AudioFormat,
    target_streaming_delay_ms: i64,
    credential: Credential,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AudioFormat {
    encoding: String,
    sample_rate: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SpeechFrame {
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    endpoint_url: Option<String>,
    #[serde(default)]
    body: Option<Table>,
    #[serde(default)]
    refusal: Option<Refusal>,
    server_url: String,
    model: String,
    voice: String,
    response_format: String,
    credential: Credential,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Credential {
    env_var: String,
    #[expect(
        dead_code,
        reason = "the origin documents that the corpus holds no secret; the variable is what \
                  this port is compared on"
    )]
    source: String,
    #[serde(default)]
    #[expect(
        dead_code,
        reason = "the reason documents the refusal; whether a frame was refused is what this \
                  port is compared on"
    )]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Refusal {
    #[expect(
        dead_code,
        reason = "the class names the reference's refusal; that one happened is what this port \
                  is compared on"
    )]
    r#type: String,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the crate sits two levels below the repository root")
        .to_path_buf()
}

fn corpus() -> Corpus {
    let path = repo_root().join(CORPUS_RELATIVE);
    let raw = fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{} is readable: {error}", path.display()));
    let corpus: Corpus = serde_json::from_str(&raw).expect("the voice corpus parses");
    assert_eq!(
        corpus.schema_version, CORPUS_SCHEMA_VERSION,
        "the corpus layout moved; regenerate it with {CAPTURE_SCRIPT}"
    );
    assert!(
        is_pin_commit(&corpus.reference.commit),
        "the corpus was captured from an unpinned reference"
    );
    corpus
}

fn covers(entry: &str, key: &str) -> bool {
    entry
        .strip_suffix('*')
        .map_or(entry == key, |prefix| key.starts_with(prefix))
}

#[derive(Default)]
struct Report {
    conformant: usize,
    total: usize,
    divergences: Vec<String>,
    observed: Vec<String>,
}

impl Report {
    fn check<T: PartialEq + std::fmt::Debug>(
        &mut self,
        family: &str,
        field: &str,
        case: &str,
        expected: &T,
        actual: &T,
    ) {
        self.total = self.total.saturating_add(1);
        if expected == actual {
            self.conformant = self.conformant.saturating_add(1);
            return;
        }
        self.observed.push(format!("{family}/{field}/{case}"));
        self.divergences.push(format!(
            "{family}/{field}/{case}: reference {expected:?}, port {actual:?}"
        ));
    }
}

fn audit(
    report: &Report,
    family: &str,
    ledger: &[(&str, &str)],
    debt: &mut Debt,
) -> (Vec<String>, Vec<String>) {
    let mut unrecorded = Vec::new();
    for line in &report.divergences {
        let key = line.split(':').next().unwrap_or_default();
        if ledger.iter().any(|(entry, _)| covers(entry, key)) {
            continue;
        }
        let absorbed = gap_address(key).is_some_and(|(case, pointer)| debt.absorb(case, &pointer));
        if !absorbed {
            unrecorded.push(line.clone());
        }
    }
    let family_prefix = format!("{family}/");
    let stale = ledger
        .iter()
        .map(|(entry, _)| (*entry).to_owned())
        .filter(|entry| entry.starts_with(&family_prefix))
        .filter(|entry| !report.observed.iter().any(|key| covers(entry, key)))
        .collect::<Vec<_>>();
    (unrecorded, stale)
}

fn settle(debt: &mut Debt, report: &Report, family: &str) -> usize {
    let (unrecorded, stale) = audit(report, family, DIVERGENCES, debt);
    assert!(
        unrecorded.is_empty(),
        "{family} diverges from the reference and is unrecorded:\n{}",
        unrecorded.join("\n")
    );
    assert!(
        stale.is_empty(),
        "these {family} entries conform now and their ledger entry is stale: {stale:?}"
    );
    let ledgered = report.total.saturating_sub(report.conformant);
    println!(
        "voice: {family} {}/{} conform ({ledgered} ledgered)",
        report.conformant, report.total
    );
    report.total
}

struct Loaded {
    _enclosure: tempfile::TempDir,
    snapshot: Option<ConfigSnapshot>,
}

impl Loaded {
    fn from_document(document: &str) -> Self {
        let enclosure = tempfile::tempdir().expect("temporary configuration root");
        let home = enclosure.path().join("home/.vibe");
        fs::create_dir_all(&home).expect("configuration home");
        if !document.trim().is_empty() {
            fs::write(home.join(CONFIG_FILE), document).expect("user document");
        }
        let snapshot = LayeredConfig::new(
            ConfigPaths {
                vibe_home: home,
                working_directory: enclosure.path().join("home/project"),
            },
            default_document(),
        )
        .load()
        .ok();
        Self {
            _enclosure: enclosure,
            snapshot,
        }
    }

    fn view(&self) -> Option<Value> {
        self.snapshot.as_ref().map(ConfigSnapshot::config_view)
    }
}

fn cause(failure: Option<&Failure>) -> &'static str {
    match failure.map(|failure| failure.stage.as_str()) {
        None => "resolved",
        Some("build") => "documentRejected",
        Some("model") => "activeAliasUnresolved",
        Some("provider") => "providerUnresolved",
        Some(_) => "unknownStage",
    }
}

fn port_cause(loaded: &Loaded) -> &'static str {
    if loaded.snapshot.is_none() {
        "documentRejected"
    } else {
        "resolved"
    }
}

fn published_speech_output_formats() -> Option<Vec<String>> {
    let schema = vibe_core::config::registry::FIELDS
        .iter()
        .find(|field| field.name == "tts_models")?
        .schema_extra;
    serde_json::from_str::<Value>(schema)
        .ok()?
        .pointer("/items/properties/response_format/enum")?
        .as_array()?
        .iter()
        .map(|value| value.as_str().map(ToOwned::to_owned))
        .collect()
}

fn string_at(view: &Value, pointer: &str) -> String {
    view.pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn integer_at(view: &Value, pointer: &str) -> i64 {
    view.pointer(pointer).and_then(Value::as_i64).unwrap_or(0)
}

struct PortTranscriptionFrame {
    endpoint: String,
    server_url: String,
    model: String,
    encoding: String,
    sample_rate: i64,
    target_streaming_delay_ms: i64,
    credential_env_var: String,
    refused: bool,
}

fn capture_credentials() -> CredentialLookup {
    Arc::new(|_: &str| Some("parity-sentinel-credential".to_owned()))
}

fn port_transcription_frame(view: &Value) -> Option<PortTranscriptionFrame> {
    let settings = TranscriptionSettings::from_config_view(view).ok()?;
    let config = RealtimeEndpoint::resolve(&settings).ok()?;
    let model = config
        .url
        .query_pairs()
        .find(|(key, _)| key == "model")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default();
    let frame: Value = serde_json::from_str(&session_update(
        &config.encoding,
        config.sample_rate,
        config.target_streaming_delay_ms,
    ))
    .expect("the session frame is JSON");
    Some(PortTranscriptionFrame {
        endpoint: config.url.to_string(),
        server_url: settings.api_base.clone(),
        model,
        encoding: string_at(&frame, "/session/audio_format/encoding"),
        sample_rate: integer_at(&frame, "/session/audio_format/sample_rate"),
        target_streaming_delay_ms: integer_at(&frame, "/session/target_streaming_delay_ms"),
        refused: credential_missing(&settings.api_key_env_var, &capture_credentials()),
        credential_env_var: settings.api_key_env_var.clone(),
    })
}

struct PortSpeechFrame {
    method: &'static str,
    endpoint: String,
    server_url: String,
    model: String,
    voice: String,
    response_format: String,
    credential_env_var: String,
    refused: bool,
    body: Value,
}

fn port_speech_frame(view: &Value, input: &str) -> Option<PortSpeechFrame> {
    let settings = SpeechSettings::from_config_view(view).ok()?;
    let request = SpeechRequest::resolve(&settings, input, &Vec::new()).ok()?;
    Some(PortSpeechFrame {
        method: "POST",
        endpoint: request.endpoint.to_string(),
        server_url: settings.api_base.clone(),
        model: settings.model.clone(),
        voice: settings.voice.clone(),
        response_format: settings.response_format.clone(),
        credential_env_var: settings.api_key_env_var.clone(),
        refused: false,
        body: request.body,
    })
}

fn body_scalar(value: Option<&toml::Value>) -> String {
    match value {
        Some(toml::Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn port_body_scalar(body: &Value, key: &str) -> String {
    match body.get(key) {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    }
}

fn defaults_view() -> Value {
    Loaded::from_document("")
        .view()
        .expect("the shipped defaults load")
}

fn run_constants(constants: &Constants, report: &mut Report) {
    let view = defaults_view();
    let aliases = |key: &str| {
        view[key]
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    let surfaces = [
        (
            "transcribe",
            &constants.transcribe,
            "transcribeModels",
            "transcription",
        ),
        ("speech", &constants.speech, "ttsModels", "speech"),
    ];
    for (surface, declared, alias_key, view_key) in surfaces {
        report.check(
            "constants",
            "activeAlias",
            surface,
            &vec![declared.active_alias.clone()],
            &aliases(alias_key),
        );
        report.check(
            "constants",
            "modelName",
            surface,
            &declared.model_name,
            &string_at(&view, &format!("/{view_key}/model/name")),
        );
        report.check(
            "constants",
            "apiBase",
            surface,
            &declared.api_base,
            &string_at(&view, &format!("/{view_key}/provider/apiBase")),
        );
        report.check(
            "constants",
            "apiKeyEnvVar",
            surface,
            &declared.api_key_env_var,
            &string_at(&view, &format!("/{view_key}/provider/apiKeyEnvVar")),
        );
        report.check(
            "constants",
            "providerClient",
            surface,
            &declared
                .provider_field_defaults
                .get("client")
                .and_then(toml::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            &string_at(&view, &format!("/{view_key}/provider/client")),
        );
        report.check(
            "constants",
            "providerApiBaseDefault",
            surface,
            &declared
                .provider_field_defaults
                .get("api_base")
                .and_then(toml::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            &string_at(&view, &format!("/{view_key}/provider/apiBase")),
        );
        report.check(
            "constants",
            "providerApiKeyEnvVarDefault",
            surface,
            &declared
                .provider_field_defaults
                .get("api_key_env_var")
                .and_then(toml::Value::as_str)
                .map(ToOwned::to_owned),
            &None,
        );
        assert!(
            !declared.provider_name.is_empty(),
            "the corpus names the shipped {surface} provider"
        );
    }

    let transcribe_defaults = &constants.transcribe.model_field_defaults;
    let integer_default = |key: &str| {
        transcribe_defaults
            .get(key)
            .and_then(toml::Value::as_integer)
            .unwrap_or_default()
    };
    let string_default = |table: &Table, key: &str| {
        table
            .get(key)
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    report.check(
        "constants",
        "modelSampleRateDefault",
        "transcribe",
        &integer_default("sample_rate"),
        &integer_at(&view, "/transcription/model/sampleRate"),
    );
    report.check(
        "constants",
        "modelEncodingDefault",
        "transcribe",
        &string_default(transcribe_defaults, "encoding"),
        &string_at(&view, "/transcription/model/encoding"),
    );
    report.check(
        "constants",
        "modelLanguageDefault",
        "transcribe",
        &string_default(transcribe_defaults, "language"),
        &string_at(&view, "/transcription/model/language"),
    );
    report.check(
        "constants",
        "modelStreamingDelayDefault",
        "transcribe",
        &integer_default("target_streaming_delay_ms"),
        &integer_at(&view, "/transcription/model/targetStreamingDelayMs"),
    );
    let speech_defaults = &constants.speech.model_field_defaults;
    report.check(
        "constants",
        "modelVoiceDefault",
        "speech",
        &string_default(speech_defaults, "voice"),
        &string_at(&view, "/speech/model/voice"),
    );
    report.check(
        "constants",
        "modelResponseFormatDefault",
        "speech",
        &string_default(speech_defaults, "response_format"),
        &string_at(&view, "/speech/model/responseFormat"),
    );

    report.check(
        "constants",
        "audioClient",
        "vocabulary",
        &constants.vocabularies.audio_client,
        &vec![string_at(&view, "/transcription/provider/client")],
    );
    let port_frame =
        port_transcription_frame(&view).expect("the shipped defaults resolve a voice session");
    report.check(
        "constants",
        "transcriptionEncodings",
        "vocabulary",
        &constants.vocabularies.transcription_encoding,
        &vec![port_frame.encoding.clone()],
    );
    report.check(
        "constants",
        "speechOutputFormats",
        "vocabulary",
        &Some(constants.vocabularies.speech_output_format.clone()),
        &published_speech_output_formats(),
    );
    report.check(
        "constants",
        "recordingModes",
        "vocabulary",
        &Some(constants.vocabularies.recording_mode.clone()),
        &None,
    );
    report.check(
        "constants",
        "drainTimeoutSeconds",
        "voice",
        &constants.transcription_drain_timeout_seconds,
        &TRANSCRIPTION_DRAIN_TIMEOUT.as_secs_f64(),
    );
    report.check(
        "constants",
        "defaultModel",
        "voice",
        &constants.transcribe.model_name,
        &port_frame.model,
    );
    report.check(
        "constants",
        "defaultSampleRate",
        "voice",
        &integer_default("sample_rate"),
        &port_frame.sample_rate,
    );
    report.check(
        "constants",
        "defaultStreamingDelay",
        "voice",
        &integer_default("target_streaming_delay_ms"),
        &port_frame.target_streaming_delay_ms,
    );
    report.check(
        "constants",
        "playback",
        "bufferMs",
        &i64::from(constants.playback.buffer_ms),
        &i64::from(PLAYBACK_BUFFER_MS),
    );
    report.check(
        "constants",
        "playback",
        "sampleWidth",
        &i64::from(constants.playback.sample_width),
        &i64::from(PLAYBACK_SAMPLE_WIDTH),
    );
}

fn documents(corpus: &Corpus) -> Vec<(&str, &str)> {
    corpus
        .documents
        .iter()
        .map(|document| (document.id.as_str(), document.toml.as_str()))
        .collect()
}

fn document<'a>(index: &[(&'a str, &'a str)], id: &str) -> &'a str {
    index
        .iter()
        .find(|(case, _)| *case == id)
        .map(|(_, toml)| *toml)
        .unwrap_or_else(|| panic!("the corpus declares the document `{id}`"))
}

fn run_transcription_resolution(corpus: &Corpus, report: &mut Report) {
    let index = documents(corpus);
    for case in &corpus.transcription_resolution {
        let loaded = Loaded::from_document(document(&index, &case.case));
        report.check(
            "transcriptionResolution",
            "cause",
            &case.case,
            &cause(case.error.as_ref()).to_owned(),
            &port_cause(&loaded).to_owned(),
        );
        let Some(view) = loaded.view() else {
            continue;
        };
        report.check(
            "transcriptionResolution",
            "configView",
            &case.case,
            &case.config_view,
            &"resolved".to_owned(),
        );
        report.check(
            "transcriptionResolution",
            "validationWarnings",
            &case.case,
            &case.validation_warnings,
            &view["validationWarnings"]
                .as_array()
                .map(Vec::len)
                .unwrap_or_default(),
        );
        let Some(model) = case.model.as_ref() else {
            continue;
        };
        report.check(
            "transcriptionResolution",
            "model.name",
            &case.case,
            &model.name,
            &string_at(&view, "/transcription/model/name"),
        );
        report.check(
            "transcriptionResolution",
            "model.sampleRate",
            &case.case,
            &model.sample_rate,
            &integer_at(&view, "/transcription/model/sampleRate"),
        );
        report.check(
            "transcriptionResolution",
            "model.encoding",
            &case.case,
            &model.encoding,
            &string_at(&view, "/transcription/model/encoding"),
        );
        report.check(
            "transcriptionResolution",
            "model.language",
            &case.case,
            &model.language,
            &string_at(&view, "/transcription/model/language"),
        );
        report.check(
            "transcriptionResolution",
            "model.targetStreamingDelayMs",
            &case.case,
            &model.target_streaming_delay_ms,
            &integer_at(&view, "/transcription/model/targetStreamingDelayMs"),
        );
        let Some(provider) = case.provider.as_ref() else {
            continue;
        };
        report.check(
            "transcriptionResolution",
            "provider.apiBase",
            &case.case,
            &provider.api_base,
            &string_at(&view, "/transcription/provider/apiBase"),
        );
        report.check(
            "transcriptionResolution",
            "provider.apiKeyEnvVar",
            &case.case,
            &provider.api_key_env_var,
            &string_at(&view, "/transcription/provider/apiKeyEnvVar"),
        );
        report.check(
            "transcriptionResolution",
            "provider.client",
            &case.case,
            &provider.client,
            &string_at(&view, "/transcription/provider/client"),
        );
    }
}

fn run_speech_resolution(corpus: &Corpus, report: &mut Report) {
    let index = documents(corpus);
    for case in &corpus.speech_resolution {
        let loaded = Loaded::from_document(document(&index, &case.case));
        report.check(
            "speechResolution",
            "cause",
            &case.case,
            &cause(case.error.as_ref()).to_owned(),
            &port_cause(&loaded).to_owned(),
        );
        let Some(view) = loaded.view() else {
            continue;
        };
        report.check(
            "speechResolution",
            "configView",
            &case.case,
            &case.config_view,
            &"resolved".to_owned(),
        );
        report.check(
            "speechResolution",
            "validationWarnings",
            &case.case,
            &case.validation_warnings,
            &view["validationWarnings"]
                .as_array()
                .map(Vec::len)
                .unwrap_or_default(),
        );
        let Some(model) = case.model.as_ref() else {
            continue;
        };
        report.check(
            "speechResolution",
            "model.name",
            &case.case,
            &model.name,
            &string_at(&view, "/speech/model/name"),
        );
        report.check(
            "speechResolution",
            "model.voice",
            &case.case,
            &model.voice,
            &string_at(&view, "/speech/model/voice"),
        );
        report.check(
            "speechResolution",
            "model.responseFormat",
            &case.case,
            &model.response_format,
            &string_at(&view, "/speech/model/responseFormat"),
        );
        let Some(provider) = case.provider.as_ref() else {
            continue;
        };
        report.check(
            "speechResolution",
            "provider.apiBase",
            &case.case,
            &provider.api_base,
            &string_at(&view, "/speech/provider/apiBase"),
        );
        report.check(
            "speechResolution",
            "provider.apiKeyEnvVar",
            &case.case,
            &provider.api_key_env_var,
            &string_at(&view, "/speech/provider/apiKeyEnvVar"),
        );
        report.check(
            "speechResolution",
            "provider.client",
            &case.case,
            &provider.client,
            &string_at(&view, "/speech/provider/client"),
        );
    }
}

fn run_wire_frames(corpus: &Corpus, report: &mut Report) {
    let index = documents(corpus);
    for case in &corpus.wire_frames {
        let Some(view) = Loaded::from_document(document(&index, &case.case)).view() else {
            continue;
        };
        let port = port_transcription_frame(&view)
            .unwrap_or_else(|| panic!("`{}` resolves a voice session", case.case));
        if let Some(frame) = case.transcription.as_ref() {
            report.check(
                "wireFrames",
                "transcription.refused",
                &case.case,
                &frame.refusal.is_some(),
                &port.refused,
            );
            if let Some(endpoint_url) = frame.endpoint_url.as_ref() {
                report.check(
                    "wireFrames",
                    "transcription.endpointUrl",
                    &case.case,
                    endpoint_url,
                    &port.endpoint,
                );
            }
            report.check(
                "wireFrames",
                "transcription.model",
                &case.case,
                &frame.model,
                &port.model,
            );
            report.check(
                "wireFrames",
                "transcription.encoding",
                &case.case,
                &frame.audio_format.encoding,
                &port.encoding,
            );
            report.check(
                "wireFrames",
                "transcription.sampleRate",
                &case.case,
                &frame.audio_format.sample_rate,
                &port.sample_rate,
            );
            report.check(
                "wireFrames",
                "transcription.targetStreamingDelayMs",
                &case.case,
                &frame.target_streaming_delay_ms,
                &port.target_streaming_delay_ms,
            );
            report.check(
                "wireFrames",
                "transcription.credentialEnvVar",
                &case.case,
                &frame.credential.env_var,
                &port.credential_env_var,
            );
            report.check(
                "wireFrames",
                "transcription.serverUrl",
                &case.case,
                &frame.server_url,
                &port.server_url,
            );
            if let Some(header_names) = frame.header_names.as_ref() {
                assert!(
                    header_names
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case("authorization")),
                    "the reference authorizes its realtime request: {header_names:?}"
                );
            }
            assert_eq!(
                frame.refusal.is_some(),
                frame.endpoint_url.is_none() && frame.header_names.is_none(),
                "`{}` records an endpoint exactly when the stream opened",
                case.case
            );
        }
        let Some(frame) = case.speech.as_ref() else {
            continue;
        };
        let input = body_scalar(frame.body.as_ref().and_then(|body| body.get("input")));
        let port = port_speech_frame(&view, &input)
            .unwrap_or_else(|| panic!("`{}` resolves a speech request", case.case));
        assert_eq!(
            frame.refusal.is_some(),
            frame.method.is_none() && frame.endpoint_url.is_none() && frame.body.is_none(),
            "`{}` records a request exactly when the call reached its sender",
            case.case
        );
        report.check(
            "wireFrames",
            "speech.refused",
            &case.case,
            &frame.refusal.is_some(),
            &port.refused,
        );
        if let Some(method) = frame.method.as_ref() {
            report.check(
                "wireFrames",
                "speech.method",
                &case.case,
                method,
                &port.method.to_owned(),
            );
        }
        if let Some(endpoint_url) = frame.endpoint_url.as_ref() {
            report.check(
                "wireFrames",
                "speech.endpointUrl",
                &case.case,
                endpoint_url,
                &port.endpoint,
            );
        }
        report.check(
            "wireFrames",
            "speech.serverUrl",
            &case.case,
            &frame.server_url,
            &port.server_url,
        );
        report.check(
            "wireFrames",
            "speech.model",
            &case.case,
            &frame.model,
            &port.model,
        );
        report.check(
            "wireFrames",
            "speech.voice",
            &case.case,
            &frame.voice,
            &port.voice,
        );
        report.check(
            "wireFrames",
            "speech.responseFormat",
            &case.case,
            &frame.response_format,
            &port.response_format,
        );
        report.check(
            "wireFrames",
            "speech.credentialEnvVar",
            &case.case,
            &frame.credential.env_var,
            &port.credential_env_var,
        );
        let Some(body) = frame.body.as_ref() else {
            continue;
        };
        for key in ["model", "input", "voice_id", "response_format", "stream"] {
            report.check(
                "wireFrames",
                &format!("speech.body.{key}"),
                &case.case,
                &body_scalar(body.get(key)),
                &port_body_scalar(&port.body, key),
            );
        }
        report.check(
            "wireFrames",
            "speech.body.metadata",
            &case.case,
            &body.contains_key("metadata"),
            &port.body.get("metadata").is_some(),
        );
    }
}

#[test]
fn every_declared_family_has_a_reader() {
    let path = repo_root().join(CORPUS_RELATIVE);
    let raw = fs::read_to_string(&path).expect("the corpus is readable");
    let document: Value = serde_json::from_str(&raw).expect("the corpus parses");
    let object = document.as_object().expect("the corpus is an object");
    let mut declared = object
        .keys()
        .map(String::as_str)
        .filter(|key| !METADATA.contains(key))
        .collect::<Vec<_>>();
    declared.sort_unstable();
    let mut known = FAMILIES.to_vec();
    known.sort_unstable();
    assert_eq!(
        declared, known,
        "the corpus and this replay disagree on the families; regenerate with {CAPTURE_SCRIPT} \
         or give the new family a reader"
    );
}

#[test]
fn every_scenario_names_a_declared_document() {
    let corpus = corpus();
    let index = documents(&corpus);
    let declared = index.iter().map(|(id, _)| *id).collect::<Vec<_>>();
    assert!(
        declared.len() >= 20,
        "the corpus carries {} documents, below the 20 the story requires",
        declared.len()
    );
    for case in &corpus.transcription_resolution {
        assert!(declared.contains(&case.case.as_str()), "{}", case.case);
    }
    for case in &corpus.speech_resolution {
        assert!(declared.contains(&case.case.as_str()), "{}", case.case);
    }
    for case in &corpus.wire_frames {
        assert!(declared.contains(&case.case.as_str()), "{}", case.case);
    }
}

#[test]
fn every_recorded_failure_maps_to_a_known_cause() {
    let corpus = corpus();
    for (case, outcome, failed, resolved) in corpus
        .transcription_resolution
        .iter()
        .map(|case| {
            (
                &case.case,
                &case.outcome,
                case.error.is_some(),
                case.model.is_some(),
            )
        })
        .chain(corpus.speech_resolution.iter().map(|case| {
            (
                &case.case,
                &case.outcome,
                case.error.is_some(),
                case.model.is_some(),
            )
        }))
    {
        assert_eq!(
            outcome == "error",
            failed,
            "`{case}` records an outcome its failure does not match"
        );
        assert_eq!(
            outcome == "resolved",
            resolved,
            "`{case}` records an outcome its resolution does not match"
        );
    }
    let mut seen = Vec::new();
    for failure in corpus
        .transcription_resolution
        .iter()
        .filter_map(|case| case.error.as_ref())
        .chain(
            corpus
                .speech_resolution
                .iter()
                .filter_map(|case| case.error.as_ref()),
        )
    {
        let mapped = cause(Some(failure));
        assert_ne!(
            mapped, "unknownStage",
            "the corpus records the stage `{}`, which this replay cannot map",
            failure.stage
        );
        assert!(
            !failure.r#type.is_empty(),
            "a recorded failure names the class the reference raised"
        );
        if !seen.contains(&mapped) {
            seen.push(mapped);
        }
    }
    seen.sort_unstable();
    assert_eq!(
        seen,
        [
            "activeAliasUnresolved",
            "documentRejected",
            "providerUnresolved"
        ],
        "the corpus exercises every failure the reference's resolution can reach"
    );
}

#[test]
fn the_ledger_fails_an_unrecorded_divergence_and_a_stale_entry() {
    let ledger: &[(&str, &str)] = &[
        ("wireFrames/speech.model/defaults", "recorded"),
        ("wireFrames/speech.voice/*", "recorded"),
    ];

    let mut report = Report::default();
    report.check("wireFrames", "speech.model", "defaults", &1, &2);
    report.check("wireFrames", "speech.voice", "defaults", &1, &2);
    let (unrecorded, stale) = audit(&report, "wireFrames", ledger, &mut no_debt());
    assert!(unrecorded.is_empty(), "recorded divergences pass");
    assert!(stale.is_empty(), "entries that reproduced are not stale");

    let mut report = Report::default();
    report.check("wireFrames", "speech.method", "defaults", &1, &2);
    report.check("wireFrames", "speech.voice", "defaults", &1, &2);
    let (unrecorded, stale) = audit(&report, "wireFrames", ledger, &mut no_debt());
    assert_eq!(unrecorded.len(), 1, "the unnamed divergence is reported");
    assert!(
        unrecorded[0].starts_with("wireFrames/speech.method/defaults: reference"),
        "the failure names the family, the field, the case and both values: {unrecorded:?}"
    );
    assert_eq!(
        stale,
        vec!["wireFrames/speech.model/defaults".to_owned()],
        "the entry whose divergence stopped reproducing is stale"
    );
}

#[test]
fn the_committed_corpus_replays_against_this_port() {
    vibe_core::parity::manifest::assert_corpus("crates/vibe-voice/tests/voice/corpus.json");
    let corpus = corpus();
    println!("voice: divergence ledger ({} entries)", DIVERGENCES.len());
    for (case, reason) in DIVERGENCES {
        println!("  {case}: {reason}");
    }
    let mut scenarios = 0;
    let mut conformant = 0;
    let mut debt = Debt::load(CORPUS_RELATIVE, HEADING);
    let mut report = Report::default();
    run_constants(&corpus.constants, &mut report);
    scenarios += settle(&mut debt, &report, "constants");
    conformant += report.conformant;
    let mut report = Report::default();
    run_transcription_resolution(&corpus, &mut report);
    scenarios += settle(&mut debt, &report, "transcriptionResolution");
    conformant += report.conformant;
    let mut report = Report::default();
    run_speech_resolution(&corpus, &mut report);
    scenarios += settle(&mut debt, &report, "speechResolution");
    conformant += report.conformant;
    let mut report = Report::default();
    run_wire_frames(&corpus, &mut report);
    scenarios += settle(&mut debt, &report, "wireFrames");
    conformant += report.conformant;
    let mut report = Report::default();
    behavior::run_capture_signal(&corpus.capture_signal, &mut report);
    scenarios += settle(&mut debt, &report, "captureSignal");
    conformant += report.conformant;
    let mut report = Report::default();
    behavior::run_audio_devices(&corpus.audio_devices, &mut report);
    scenarios += settle(&mut debt, &report, "audioDevices");
    conformant += report.conformant;
    let mut report = Report::default();
    behavior::run_decode_wav(&corpus.decode_wav, &mut report);
    scenarios += settle(&mut debt, &report, "decodeWav");
    conformant += report.conformant;
    let mut report = Report::default();
    behavior::run_transcribe_stream(&corpus.transcribe_stream, &mut report);
    scenarios += settle(&mut debt, &report, "transcribeStream");
    conformant += report.conformant;
    let mut report = Report::default();
    behavior::run_voice_manager(&corpus.voice_manager, &mut report);
    scenarios += settle(&mut debt, &report, "voiceManager");
    conformant += report.conformant;
    let mut report = Report::default();
    behavior::run_narrator(&corpus.narrator, &mut report);
    scenarios += settle(&mut debt, &report, "narrator");
    conformant += report.conformant;
    let mut report = Report::default();
    behavior::run_narration_service(&corpus.narration_service, &mut report);
    scenarios += settle(&mut debt, &report, "narrationService");
    conformant += report.conformant;
    println!(
        "voice: {scenarios} comparisons across {} families replayed at {}",
        FAMILIES.len(),
        &corpus.reference.commit[..12],
    );
    assert!(
        scenarios >= MINIMUM_SCENARIOS,
        "the corpus replays {scenarios} comparisons, below the {MINIMUM_SCENARIOS} floor; \
         regenerate it with {CAPTURE_SCRIPT}"
    );
    debt.assert_settled();
    let gap_differences = debt.covered();
    let accepted = scenarios - conformant - gap_differences;
    vibe_core::parity::figures::assert_figures(
        HEADING,
        "crates/vibe-voice/tests/voice/corpus.json",
        vibe_core::parity::figures::Figures {
            conformant,
            accepted,
            total: scenarios,
            accepted_differences: accepted,
            gap_differences,
            prose_differences: 0,
        },
        serde_json::json!({ "entries": DIVERGENCES.len(), "gaps": debt.groups() }),
    );
}

#[test]
fn the_committed_corpus_still_matches_the_pinned_reference() {
    let Some(root) = pinned_reference("voice") else {
        return;
    };
    let run = vibe_core::parity::replay::RunDirectory::new("voice");
    let repository = repo_root();
    let script = repository.join(CAPTURE_SCRIPT);
    let recaptured = run.join("voice-corpus.json");
    let output = Command::new("python3")
        .arg(&script)
        .args(["--reference".as_ref(), root.as_os_str()])
        .arg("--output")
        .arg(run.join("voice-full.json"))
        .arg("--corpus")
        .arg(&recaptured)
        .current_dir(&repository)
        .output()
        .expect("the voice capture script runs");
    assert!(
        output.status.success(),
        "the voice capture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let fresh = fs::read_to_string(&recaptured).expect("the recaptured corpus is readable");
    let committed =
        fs::read_to_string(repository.join(CORPUS_RELATIVE)).expect("the corpus is readable");
    let fresh: Value = serde_json::from_str(&fresh).expect("the recaptured corpus parses");
    let committed: Value = serde_json::from_str(&committed).expect("the corpus parses");
    assert_eq!(
        fresh, committed,
        "the pinned reference no longer answers what the committed corpus records; regenerate it \
         with `{CAPTURE_SCRIPT}`"
    );
}

fn no_debt() -> Debt {
    Debt::of(CORPUS_RELATIVE, HEADING, BTreeMap::new())
}

#[test]
fn every_debt_note_explains_a_measured_difference() {
    assert_notes(CORPUS_RELATIVE, DEBT_NOTES);
}
