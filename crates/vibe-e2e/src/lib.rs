#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

mod artifacts;
mod http;
pub mod jail;
mod mcp;
mod otlp;
mod platform;
mod process;
mod pty;
mod routes;
mod rpc;
pub mod screens;
pub mod seams;
mod sentinel;
mod suite;
mod voice;
mod world;

use std::fmt;
use std::time::Duration;

pub use mcp::{Mcp, StdioMcp, text_result};
pub use platform::{Entry, Gate, Platform, Reply};
pub use process::{Child, Command, NO_CONSOLE_INTERRUPT, NO_SURVIVOR_SCAN, Output};
pub use pty::{Key, LIVE_PTYS, Screen, Tui, TuiExit};
pub use routes::RouteReply;
pub use rpc::{Answer, Exchange, Rpc};
pub use suite::{Ctx, LEGACY_HARNESS, Scenario, Subject, Suite};
pub use voice::{Capture, Session as TranscriptionSession, Transcription};
pub use world::{PROVIDER_KEY_VARIABLE, Provider, Setup, WORLDS_VARIABLE, World};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure(pub String);

impl Failure {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<serde_json::Error> for Failure {
    fn from(error: serde_json::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for Failure {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

pub type Outcome<T = ()> = Result<T, Failure>;

pub fn ensure(condition: bool, message: impl FnOnce() -> String) -> Outcome {
    if condition {
        Ok(())
    } else {
        Err(Failure(message()))
    }
}

pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(30);

pub const TIME_SCALE_VARIABLE: &str = "VIBE_E2E_TIME_SCALE";

#[must_use]
pub fn scaled(deadline: Duration) -> Duration {
    deadline.mul_f64(scale_from(
        std::env::var(TIME_SCALE_VARIABLE).ok().as_deref(),
    ))
}

fn scale_from(value: Option<&str>) -> f64 {
    value
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale > 0.0)
        .unwrap_or(1.0)
}

fn tail(bytes: &[u8], limit: usize) -> String {
    let start = bytes.len().saturating_sub(limit);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}
