use std::time::{Duration, Instant};

use vibe_core::telemetry::TelemetryRecord;

pub(crate) const MIN_SIGNAL_RECORDING_DURATION: Duration = Duration::from_millis(500);

#[derive(Debug)]
pub(crate) struct TranscriptionTracking {
    recording_id: String,
    start: Instant,
    accumulated_transcript_length: usize,
    last_recording_duration: Option<Duration>,
}

impl Default for TranscriptionTracking {
    fn default() -> Self {
        Self {
            recording_id: String::new(),
            start: Instant::now(),
            accumulated_transcript_length: 0,
            last_recording_duration: None,
        }
    }
}

impl TranscriptionTracking {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn set_recording_id(&mut self, recording_id: String) {
        self.recording_id = recording_id;
    }

    pub(crate) fn record_text(&mut self, text: &str) {
        self.accumulated_transcript_length = self
            .accumulated_transcript_length
            .saturating_add(text.chars().count());
    }

    pub(crate) fn set_recording_duration(&mut self, duration: Duration) {
        self.last_recording_duration = Some(duration);
    }

    pub(crate) fn transcript_length(&self) -> usize {
        self.accumulated_transcript_length
    }

    pub(crate) fn recorded_long_enough_for_signal(&self) -> bool {
        self.last_recording_duration
            .is_some_and(|duration| duration >= MIN_SIGNAL_RECORDING_DURATION)
    }

    pub(crate) fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    pub(crate) fn start_event(&self) -> TelemetryRecord {
        TelemetryRecord::TranscriptionStarted {
            recording_id: self.recording_id.clone(),
        }
    }

    pub(crate) fn cancel_event(&self) -> TelemetryRecord {
        TelemetryRecord::TranscriptionCancelled {
            recording_id: self.recording_id.clone(),
            recording_duration: self.elapsed(),
        }
    }

    pub(crate) fn done_event(&self) -> TelemetryRecord {
        let transcription_duration = self.elapsed();
        TelemetryRecord::TranscriptionDone {
            recording_id: self.recording_id.clone(),
            transcript_length: self.accumulated_transcript_length as u64,
            transcription_duration,
            recording_duration: self
                .last_recording_duration
                .unwrap_or(transcription_duration),
        }
    }

    pub(crate) fn error_event(&self, message: &str) -> TelemetryRecord {
        TelemetryRecord::TranscriptionFailed {
            recording_id: self.recording_id.clone(),
            message: message.to_owned(),
            transcription_duration: self.elapsed(),
            recording_duration: self.last_recording_duration,
        }
    }
}
