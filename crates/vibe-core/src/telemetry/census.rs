use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::TELEMETRY_ATTACHMENT_IMAGE;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchContext {
    pub agent_entrypoint: String,
    pub agent_version: String,
    pub client_name: String,
    pub client_version: String,
    #[serde(default)]
    pub terminal_emulator: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryBaseMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_entrypoint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_emulator: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiments: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiment_assignments: Option<Vec<ExperimentAssignment>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experiment_attributes: Option<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_backend: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExperimentAssignment {
    pub experiment_id: String,
    pub experiment_name: String,
    pub variation_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variation_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_experiment: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash_attribute: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature_id: Option<String>,
}

pub const HARNESS_LEGACY: &str = "legacy";

pub const HARNESS_UNIFIED: &str = "unified";

#[must_use]
pub fn harness_backend(use_unified: bool) -> &'static str {
    if use_unified {
        HARNESS_UNIFIED
    } else {
        HARNESS_LEGACY
    }
}

impl TelemetryBaseMetadata {
    #[must_use]
    pub fn properties(&self) -> Map<String, Value> {
        properties_of(self)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetryCallType {
    #[default]
    MainCall,
    SecondaryCall,
    SmartApprove,
    TitleGeneration,
    WorktreeTitle,
}

impl TelemetryCallType {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MainCall => "main_call",
            Self::SecondaryCall => "secondary_call",
            Self::SmartApprove => "smart_approve",
            Self::TitleGeneration => "title_generation",
            Self::WorktreeTitle => "worktree_title",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TelemetryRequestMetadata {
    #[serde(flatten)]
    pub base: TelemetryBaseMetadata,
    pub call_type: TelemetryCallType,
    pub call_source: String,
    pub host_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
}

impl TelemetryRequestMetadata {
    #[must_use]
    pub fn properties(&self) -> Map<String, Value> {
        properties_of(self)
    }
}

fn properties_of<T: Serialize>(census: &T) -> Map<String, Value> {
    serde_json::to_value(census)
        .ok()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExperimentCensus {
    pub assignments: Vec<ExperimentAssignment>,
    pub attributes: Option<Map<String, Value>>,
    pub user_plan: Option<String>,
}

impl ExperimentCensus {
    #[must_use]
    pub fn user_plan(&self) -> Option<String> {
        match &self.attributes {
            Some(attributes) => crate::whoami::resolve_user_plan(
                attributes.get("planType").and_then(Value::as_str),
                attributes.get("planName").and_then(Value::as_str),
            ),
            None => self.user_plan.clone(),
        }
    }

    #[must_use]
    pub fn experiments(&self) -> BTreeMap<String, String> {
        self.assignments
            .iter()
            .map(|assignment| {
                (
                    assignment.experiment_id.clone(),
                    assignment.variation_name.clone(),
                )
            })
            .collect()
    }
}

#[must_use]
pub fn attachment_counts(images: usize, supports_images: bool) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    if supports_images && images > 0 {
        counts.insert(TELEMETRY_ATTACHMENT_IMAGE.to_owned(), images as u64);
    }
    counts
}
