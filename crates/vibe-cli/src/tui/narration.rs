use serde_json::{Value, json};
use vibe_app_server::client::PublicDispatch;
use vibe_voice::narrator;

use super::runtime::{InteractiveRuntime, UiOperation, UiOperationCompletion};
use super::state::TuiState;
use super::voice::SpeechEvent;

pub(super) fn apply_narrator_effect(
    effect: narrator::NarratorEffect,
    runtime: &mut InteractiveRuntime,
) {
    match effect {
        narrator::NarratorEffect::Stop => {
            if let Some(summary) = runtime.narration_summary.take() {
                summary.abort();
            }
            runtime.speech.stop();
        }
        narrator::NarratorEffect::Summarize {
            generation,
            user_message,
            assistant_text,
            error,
            message_id,
        } => {
            if let Some(previous) = runtime.narration_summary.take() {
                previous.abort();
            }
            let pending = runtime.service.begin_public_call(
                "narration/summarize",
                json!({
                    "sessionId": runtime.session_id,
                    "userMessage": user_message,
                    "assistantText": assistant_text,
                    "error": error,
                    "messageId": message_id,
                }),
            );
            let sender = runtime.ui_operation_sender.clone();
            let task = tokio::spawn(async move {
                let result = match pending {
                    Ok(pending) => pending.complete().await.map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                let _ = sender.send(UiOperationCompletion {
                    generation: None,
                    operation: UiOperation::NarrationSummary(generation),
                    result,
                });
            });
            runtime.narration_summary = Some(task.abort_handle());
        }
        narrator::NarratorEffect::Speak { generation, text } => {
            runtime.speech.speak(generation, text);
        }
    }
}

pub(super) fn apply_summary(
    generation: u64,
    result: Result<PublicDispatch, String>,
    runtime: &mut InteractiveRuntime,
    state: &mut TuiState,
) {
    runtime.narration_summary = None;
    let summary = result.ok().and_then(|dispatch| {
        dispatch
            .result
            .get("summary")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    });
    if let Some(narrator::NarratorEffect::Speak { generation, text }) =
        state.narrator.apply_summary(generation, summary)
    {
        runtime.speech.speak(generation, text);
    }
}

pub(super) fn apply_speech_event(event: SpeechEvent, state: &mut TuiState) {
    match event {
        SpeechEvent::PlaybackStarted { generation } => state.narrator.playback_started(generation),
        SpeechEvent::Finished { generation, error } => match error {
            Some(failure) => state.narrator.fail(generation, failure.class),
            None => state.narrator.settle(generation),
        },
    }
}

pub(super) fn record_narrator_telemetry(runtime: &InteractiveRuntime, state: &mut TuiState) {
    for record in &state.narrator.take_telemetry() {
        runtime.report(record);
    }
}

pub(super) fn record_audio_telemetry(runtime: &mut InteractiveRuntime) {
    for record in &runtime.voice.take_telemetry() {
        runtime.report(record);
    }
}

#[cfg(test)]
mod narration_tests;
