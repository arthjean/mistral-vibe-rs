#![cfg_attr(
    test,
    allow(
        clippy::expect_used,
        clippy::panic,
        clippy::unwrap_in_result,
        clippy::unwrap_used
    )
)]

pub mod capture;
pub mod identity;
pub mod manager;
pub mod narrator;
pub mod playback;
pub mod settings;
pub mod speech;
mod tracking;
pub mod transcribe;

#[cfg(test)]
mod test_endpoint;
#[cfg(test)]
mod voice_parity_tests;

pub use manager::{RecordingStartError, StartRequest, TranscribeState, VoiceEvent, VoiceManager};
pub use narrator::{NarratorEffect, NarratorManager, NarratorState};
pub use speech::{SpeechEvent, SpeechFailure, SpeechManager};
