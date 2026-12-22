pub mod context;
pub mod manager;
pub mod tokens;

use serde::{Deserialize, Serialize};

use crate::provider::Usage;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionFailureReason {
    ToolCall,
    EmptySummary,
}

impl CompactionFailureReason {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ToolCall => "tool_call",
            Self::EmptySummary => "empty_summary",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompactionFailure {
    pub reason: Option<CompactionFailureReason>,
    pub message: String,
    pub usage: Usage,
}

impl CompactionFailure {
    #[must_use]
    pub fn classified(reason: CompactionFailureReason, message: impl Into<String>) -> Self {
        Self {
            reason: Some(reason),
            message: message.into(),
            usage: Usage::default(),
        }
    }
}

impl From<String> for CompactionFailure {
    fn from(message: String) -> Self {
        Self {
            reason: None,
            message,
            usage: Usage::default(),
        }
    }
}

impl From<&str> for CompactionFailure {
    fn from(message: &str) -> Self {
        Self::from(message.to_owned())
    }
}

impl std::fmt::Display for CompactionFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionStatus {
    Success,
    Failure,
    Cancelled,
}

impl CompactionStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Cancelled => "cancelled",
        }
    }
}

#[cfg(test)]
mod compaction_parity_tests;
#[cfg(test)]
mod context_tests;
#[cfg(test)]
mod manager_tests;
#[cfg(test)]
mod tokens_tests;
