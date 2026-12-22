use serde::{Deserialize, Serialize};

use super::lines::FileState;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CheckpointError {
    #[error("a turn is already open, so another cannot begin before it is sealed")]
    TurnAlreadyOpen,
    #[error("no turn is open, so there is nothing to record {operation} against")]
    NoOpenTurn { operation: &'static str },
    #[error("review decisions are refused while a turn is open")]
    DecisionDuringTurn,
    #[error("{path} carries no region {}.{}", .region.version_index, .region.ordinal)]
    UnknownRegion { path: String, region: RegionId },
    #[error("a decision is a keep or a revert, never pending")]
    PendingDecision,
    #[error(
        "file history for this session has reached its {limit}-byte limit; new changes are no longer tracked"
    )]
    RetentionExhausted { limit: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OpaqueReason {
    Missing,
    BinaryOrUndecodable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Region {
    pub baseline_start: usize,
    pub baseline_lines: Vec<String>,
    pub current_start: usize,
    pub current_lines: Vec<String>,
}

impl Region {
    #[must_use]
    pub fn baseline_end(&self) -> usize {
        self.baseline_start + self.baseline_lines.len()
    }

    #[must_use]
    pub fn current_end(&self) -> usize {
        self.current_start + self.current_lines.len()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpaqueChange {
    pub reason: OpaqueReason,
    pub baseline: FileState,
    pub current: FileState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Text(Region),
    Opaque(OpaqueChange),
}

impl Change {
    #[must_use]
    pub const fn as_text(&self) -> Option<&Region> {
        match self {
            Self::Text(region) => Some(region),
            Self::Opaque(_) => None,
        }
    }

    #[must_use]
    pub const fn is_opaque(&self) -> bool {
        matches!(self, Self::Opaque(_))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegionId {
    pub version_index: u64,
    pub ordinal: usize,
}

impl RegionId {
    #[must_use]
    pub const fn new(version_index: u64, ordinal: usize) -> Self {
        Self {
            version_index,
            ordinal,
        }
    }
}

impl std::fmt::Display for RegionId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}.{}", self.version_index, self.ordinal)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum Owner {
    Agent { turn_id: u64 },
    Manual { index: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Decision {
    Pending,
    Keep,
    Revert,
}

impl Decision {
    pub const fn as_keep(self) -> Result<bool, CheckpointError> {
        match self {
            Self::Pending => Err(CheckpointError::PendingDecision),
            Self::Keep => Ok(true),
            Self::Revert => Ok(false),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TurnRegion {
    pub region_id: RegionId,
    pub owner: Owner,
    pub change: Change,
    pub decision: Decision,
    pub depends_on: Vec<RegionId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HunkSide {
    Additions,
    Deletions,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HunkAnchor {
    pub side: HunkSide,
    pub line: usize,
    pub regions: Vec<RegionId>,
}
