use std::time::{Duration, Instant};

use vibe_core::telemetry::TelemetryRecord;
use vibe_core::telemetry::records::{ReadAloudStatus, ReadAloudTrigger};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ReadAloudTracking {
    session_id: String,
    requested_at: Option<Instant>,
    play_started_at: Option<Instant>,
}

impl ReadAloudTracking {
    fn reset(&mut self) {
        self.session_id = vibe_core::session_id::generate_session_id(None);
        self.requested_at = Some(Instant::now());
        self.play_started_at = None;
    }

    fn mark_play_started(&mut self) {
        self.play_started_at = Some(Instant::now());
    }

    fn time_to_first_read(&self) -> Duration {
        match (self.play_started_at, self.requested_at) {
            (Some(started), Some(requested)) => started.saturating_duration_since(requested),
            _ => Duration::ZERO,
        }
    }

    fn elapsed_since_play(&self) -> Duration {
        self.play_started_at
            .map_or(Duration::ZERO, |started| started.elapsed())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NarratorState {
    #[default]
    Idle,
    Summarizing,
    Speaking,
}

impl NarratorState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Summarizing => "summarizing",
            Self::Speaking => "speaking",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct TurnData {
    user_message: String,
    message_id: Option<String>,
    assistant_fragments: Vec<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NarratorEffect {
    Summarize {
        generation: u64,
        user_message: String,
        assistant_text: String,
        error: Option<String>,
        message_id: Option<String>,
    },
    Speak {
        generation: u64,
        text: String,
    },
    Stop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarratorManager {
    enabled: bool,
    speech_available: bool,
    state: NarratorState,
    generation: u64,
    data: Option<TurnData>,
    outstanding: Option<u64>,
    tracking: ReadAloudTracking,
    telemetry: Vec<TelemetryRecord>,
}

impl Default for NarratorManager {
    fn default() -> Self {
        Self::new(false, false)
    }
}

impl NarratorManager {
    #[must_use]
    pub const fn new(enabled: bool, speech_available: bool) -> Self {
        Self {
            enabled,
            speech_available,
            state: NarratorState::Idle,
            generation: 0,
            data: None,
            outstanding: None,
            tracking: ReadAloudTracking {
                session_id: String::new(),
                requested_at: None,
                play_started_at: None,
            },
            telemetry: Vec::new(),
        }
    }

    pub fn take_telemetry(&mut self) -> Vec<TelemetryRecord> {
        std::mem::take(&mut self.telemetry)
    }

    #[must_use]
    pub const fn state(&self) -> NarratorState {
        self.state
    }

    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn sync(&mut self, enabled: bool, speech_available: bool) -> Option<NarratorEffect> {
        let effect = self.cancel();
        self.enabled = enabled;
        self.speech_available = speech_available;
        effect
    }

    pub fn on_turn_start(&mut self, user_message: &str) {
        if !self.enabled {
            self.data = None;
            return;
        }
        self.generation = self.generation.saturating_add(1);
        self.data = Some(TurnData {
            user_message: user_message.to_owned(),
            ..TurnData::default()
        });
    }

    pub fn on_user_message(&mut self, message_id: &str) {
        if let Some(data) = self.data.as_mut() {
            data.message_id = Some(message_id.to_owned());
        }
    }

    pub fn on_assistant_text(&mut self, content: &str) {
        if content.is_empty() {
            return;
        }
        if let Some(data) = self.data.as_mut() {
            data.assistant_fragments.push(content.to_owned());
        }
    }

    pub fn on_turn_error(&mut self, message: &str) {
        if let Some(data) = self.data.as_mut() {
            data.error = Some(message.to_owned());
        }
    }

    pub fn on_turn_cancel(&mut self) {
        self.data = None;
    }

    pub fn on_turn_end(&mut self) -> Option<NarratorEffect> {
        let data = self.data.take()?;
        if !self.enabled {
            return None;
        }
        let summarize = NarratorEffect::Summarize {
            generation: self.generation,
            user_message: data.user_message,
            assistant_text: data.assistant_fragments.concat(),
            error: data.error,
            message_id: data.message_id,
        };
        if !self.speech_available {
            return Some(summarize);
        }
        self.state = NarratorState::Summarizing;
        self.outstanding = Some(self.generation);
        self.tracking.reset();
        self.telemetry.push(TelemetryRecord::ReadAloudRequested {
            read_aloud_session_id: self.tracking.session_id.clone(),
            trigger: ReadAloudTrigger::AutoplayNextMessage,
        });
        Some(summarize)
    }

    pub fn apply_summary(
        &mut self,
        generation: u64,
        summary: Option<String>,
    ) -> Option<NarratorEffect> {
        if self.outstanding != Some(generation) || generation != self.generation {
            return None;
        }
        match summary {
            Some(text) if self.speech_available => Some(NarratorEffect::Speak { generation, text }),
            _ => {
                self.settle(generation);
                None
            }
        }
    }

    pub fn playback_started(&mut self, generation: u64) {
        if self.outstanding == Some(generation) {
            self.state = NarratorState::Speaking;
            self.tracking.mark_play_started();
            self.telemetry.push(TelemetryRecord::ReadAloudPlayStarted {
                read_aloud_session_id: self.tracking.session_id.clone(),
                time_to_first_read: self.tracking.time_to_first_read(),
            });
        }
    }

    pub fn settle(&mut self, generation: u64) {
        if self.outstanding != Some(generation) {
            return;
        }
        if self.state == NarratorState::Speaking {
            self.end(ReadAloudStatus::Completed, None);
        }
        self.outstanding = None;
        self.state = NarratorState::Idle;
    }

    pub fn fail(&mut self, generation: u64, error_type: impl Into<String>) {
        if self.outstanding != Some(generation) {
            return;
        }
        self.end(ReadAloudStatus::Error, Some(error_type.into()));
        self.outstanding = None;
        self.state = NarratorState::Idle;
    }

    fn end(&mut self, status: ReadAloudStatus, error_type: Option<String>) {
        self.telemetry.push(TelemetryRecord::ReadAloudEnded {
            read_aloud_session_id: self.tracking.session_id.clone(),
            status,
            error_type,
            elapsed: self.tracking.elapsed_since_play(),
        });
    }

    pub fn cancel(&mut self) -> Option<NarratorEffect> {
        self.data = None;
        if self.state == NarratorState::Idle && self.outstanding.is_none() {
            return None;
        }
        if self.state != NarratorState::Idle {
            self.end(ReadAloudStatus::Canceled, None);
        }
        self.outstanding = None;
        self.state = NarratorState::Idle;
        Some(NarratorEffect::Stop)
    }

    pub fn shutdown(&mut self) -> Option<NarratorEffect> {
        let effect = self.cancel();
        self.enabled = false;
        effect
    }

    #[must_use]
    pub fn status_line(&self, frame: u64) -> Option<String> {
        const SHRINK_FRAMES: [&str; 8] = ["█", "▇", "▆", "▅", "▄", "▃", "▂", "▁"];
        const BAR_FRAMES: [&str; 6] = ["▂▅▇", "▃▆▅", "▅▃▇", "▇▂▅", "▅▇▃", "▃▅▆"];
        let pick = |frames: &[&'static str]| {
            frames[usize::try_from(frame % frames.len() as u64).unwrap_or(0)]
        };
        let glyph = match self.state {
            NarratorState::Idle => return None,
            NarratorState::Summarizing => pick(&SHRINK_FRAMES),
            NarratorState::Speaking => pick(&BAR_FRAMES),
        };
        Some(format!("{glyph} {} Esc/Ctrl+C to stop", self.state.label()))
    }
}

#[cfg(test)]
mod narrator_tests {
    use super::*;

    fn enabled_manager() -> NarratorManager {
        NarratorManager::new(true, true)
    }

    #[test]
    fn a_disabled_narrator_never_summarizes() {
        let mut narrator = NarratorManager::new(false, true);
        narrator.on_turn_start("write the parser");
        narrator.on_assistant_text("done");
        assert_eq!(narrator.on_turn_end(), None);
        assert_eq!(narrator.state(), NarratorState::Idle);
        assert_eq!(narrator.status_line(0), None);
    }

    #[test]
    fn missing_speech_keeps_the_turn_successful_and_silent() {
        let mut narrator = NarratorManager::new(true, false);
        narrator.on_turn_start("write the parser");
        narrator.on_assistant_text("done");
        assert!(matches!(
            narrator.on_turn_end(),
            Some(NarratorEffect::Summarize { generation: 1, .. })
        ));
        assert_eq!(narrator.state(), NarratorState::Idle);
        assert_eq!(narrator.apply_summary(1, Some("Spoken.".to_owned())), None);
        assert_eq!(narrator.state(), NarratorState::Idle);
        assert!(narrator.take_telemetry().is_empty());
    }

    #[test]
    fn a_completed_turn_summarizes_then_speaks() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("write the parser");
        narrator.on_user_message("message-1");
        narrator.on_assistant_text("first ");
        narrator.on_assistant_text("");
        narrator.on_assistant_text("second");
        assert_eq!(
            narrator.on_turn_end(),
            Some(NarratorEffect::Summarize {
                generation: 1,
                user_message: "write the parser".to_owned(),
                assistant_text: "first second".to_owned(),
                error: None,
                message_id: Some("message-1".to_owned()),
            })
        );
        assert_eq!(narrator.state(), NarratorState::Summarizing);
        assert_eq!(
            narrator.status_line(0).as_deref(),
            Some("█ summarizing Esc/Ctrl+C to stop")
        );
        assert_eq!(
            narrator.apply_summary(1, Some("wrote the parser".to_owned())),
            Some(NarratorEffect::Speak {
                generation: 1,
                text: "wrote the parser".to_owned(),
            })
        );
        assert_eq!(narrator.state(), NarratorState::Summarizing);
        narrator.playback_started(1);
        assert_eq!(narrator.state(), NarratorState::Speaking);
        assert_eq!(
            narrator.status_line(7).as_deref(),
            Some("▃▆▅ speaking Esc/Ctrl+C to stop")
        );
        narrator.settle(1);
        assert_eq!(narrator.state(), NarratorState::Idle);
    }

    fn event_names(narrator: &mut NarratorManager) -> Vec<&'static str> {
        narrator
            .take_telemetry()
            .iter()
            .map(|record| record.event().event_name())
            .collect()
    }

    #[test]
    fn a_spoken_summary_reports_the_three_read_aloud_events() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("write the parser");
        narrator.on_assistant_text("done");
        assert!(
            event_names(&mut narrator).is_empty(),
            "nothing is reported before the summary is asked for"
        );
        narrator.on_turn_end();
        assert_eq!(event_names(&mut narrator), ["vibe.read_aloud.requested"]);
        narrator.apply_summary(1, Some("wrote the parser".to_owned()));
        narrator.playback_started(1);
        let started = narrator.take_telemetry();
        assert_eq!(
            started
                .iter()
                .map(|record| record.event().event_name())
                .collect::<Vec<_>>(),
            ["vibe.read_aloud.play_started"]
        );
        narrator.settle(1);
        let ended = narrator.take_telemetry();
        let [record] = ended.as_slice() else {
            panic!("a finished playback reports one event");
        };
        assert_eq!(record.event().event_name(), "vibe.read_aloud.ended");
        let properties = record
            .attributes(None)
            .expect("the payload carries no unsafe label")
            .into_properties();
        assert_eq!(properties["status"], serde_json::json!("completed"));
        assert!(
            properties["elapsed_seconds"].is_number(),
            "playback started, so the elapsed time is a reading"
        );
    }

    #[test]
    fn a_run_that_never_played_reports_no_completion() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("write the parser");
        narrator.on_assistant_text("done");
        narrator.on_turn_end();
        narrator.apply_summary(1, None);
        assert_eq!(
            event_names(&mut narrator),
            ["vibe.read_aloud.requested"],
            "no summary settles without ever speaking"
        );

        let mut narrator = enabled_manager();
        narrator.on_turn_start("write the parser");
        narrator.on_assistant_text("done");
        narrator.on_turn_end();
        narrator.cancel();
        let names = event_names(&mut narrator);
        assert_eq!(
            names,
            ["vibe.read_aloud.requested", "vibe.read_aloud.ended"]
        );
    }

    #[test]
    fn a_failed_playback_reports_an_error_and_zero_elapsed() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("write the parser");
        narrator.on_assistant_text("done");
        narrator.on_turn_end();
        narrator.apply_summary(1, Some("wrote the parser".to_owned()));
        narrator.fail(1, "SpeechError");
        let records = narrator.take_telemetry();
        let [_requested, ended] = records.as_slice() else {
            panic!("a failed playback reports the request and the end");
        };
        let properties = ended
            .attributes(None)
            .expect("the payload carries no unsafe label")
            .into_properties();
        assert_eq!(properties["status"], serde_json::json!("error"));
        assert_eq!(properties["error_type"], serde_json::json!("SpeechError"));
        assert_eq!(properties["elapsed_seconds"], serde_json::json!(0.0));
    }

    #[test]
    fn a_failed_turn_summarizes_its_error() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("deploy");
        narrator.on_turn_error("Rate limits exceeded.");
        let effect = narrator
            .on_turn_end()
            .expect("failed turns still summarize");
        assert!(matches!(
            effect,
            NarratorEffect::Summarize { error: Some(error), .. } if error == "Rate limits exceeded."
        ));
    }

    #[test]
    fn a_cancelled_turn_is_never_summarized() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("deploy");
        narrator.on_turn_cancel();
        assert_eq!(narrator.on_turn_end(), None);
        assert_eq!(narrator.state(), NarratorState::Idle);
    }

    #[test]
    fn late_results_are_rejected_by_identity() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("first");
        narrator.on_turn_end().expect("first summary");
        assert_eq!(narrator.cancel(), Some(NarratorEffect::Stop));
        narrator.on_turn_start("second");
        narrator.on_turn_end().expect("second summary");

        assert_eq!(
            narrator.apply_summary(1, Some("stale".to_owned())),
            None,
            "a summary from a cancelled generation never speaks"
        );
        assert_eq!(narrator.state(), NarratorState::Summarizing);
        narrator.settle(1);
        assert_eq!(
            narrator.state(),
            NarratorState::Summarizing,
            "a stale settle never clears live work"
        );
        assert!(
            narrator
                .apply_summary(2, Some("fresh".to_owned()))
                .is_some()
        );
    }

    #[test]
    fn empty_summaries_are_spoken_and_cancellation_settles_once() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("first");
        narrator.on_turn_end().expect("summary");
        assert_eq!(
            narrator.apply_summary(1, Some(String::new())),
            Some(NarratorEffect::Speak {
                generation: 1,
                text: String::new(),
            })
        );
        narrator.settle(1);
        assert_eq!(narrator.state(), NarratorState::Idle);
        assert_eq!(narrator.cancel(), None, "an idle narrator emits no stop");

        narrator.on_turn_start("second");
        narrator.on_turn_end().expect("summary");
        assert_eq!(narrator.shutdown(), Some(NarratorEffect::Stop));
        assert!(!narrator.enabled());
        narrator.on_turn_start("after shutdown");
        assert_eq!(narrator.on_turn_end(), None);
    }

    #[test]
    fn sync_cancels_live_work_before_applying_the_new_preference() {
        let mut narrator = enabled_manager();
        narrator.on_turn_start("first");
        narrator.on_turn_end().expect("summary");
        assert_eq!(narrator.sync(false, true), Some(NarratorEffect::Stop));
        assert_eq!(narrator.state(), NarratorState::Idle);
        assert!(!narrator.enabled());
    }
}
