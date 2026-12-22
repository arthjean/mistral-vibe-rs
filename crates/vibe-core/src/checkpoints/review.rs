use serde::{Deserialize, Serialize};

use super::checkpointer::Checkpointer;
use super::files::FileAccessError;
use super::history::History;
use super::lines::FileState;
use super::models::{Change, CheckpointError, Decision, OpaqueReason, Owner, RegionId, TurnRegion};
use crate::workspace::text_file::decode;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReviewError {
    #[error(transparent)]
    Log(#[from] CheckpointError),
    #[error(transparent)]
    File(#[from] FileAccessError),
    #[error("{0}")]
    Persist(FileAccessError),
}

impl ReviewError {
    #[must_use]
    pub const fn is_request_failure(&self) -> bool {
        matches!(
            self,
            Self::Persist(_)
                | Self::Log(
                    CheckpointError::DecisionDuringTurn
                        | CheckpointError::TurnAlreadyOpen
                        | CheckpointError::NoOpenTurn { .. }
                )
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewFileStatus {
    Modified,
    Created,
    Deleted,
    BinaryOrUndecodable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TextReviewRegion {
    pub version_index: u64,
    pub ordinal: usize,
    pub owner: Owner,
    pub baseline_start: usize,
    pub baseline_line_count: usize,
    pub current_start: usize,
    pub current_line_count: usize,
    pub decision: Decision,
    pub depends_on: Vec<RegionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpaqueReviewRegion {
    pub version_index: u64,
    pub ordinal: usize,
    pub owner: Owner,
    pub reason: OpaqueReason,
    pub decision: Decision,
    pub depends_on: Vec<RegionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ReviewRegion {
    Text(TextReviewRegion),
    Opaque(OpaqueReviewRegion),
}

impl ReviewRegion {
    #[must_use]
    pub const fn owner(&self) -> Owner {
        match self {
            Self::Text(region) => region.owner,
            Self::Opaque(region) => region.owner,
        }
    }

    #[must_use]
    pub const fn decision(&self) -> Decision {
        match self {
            Self::Text(region) => region.decision,
            Self::Opaque(region) => region.decision,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
    pub path: String,
    pub status: ReviewFileStatus,
    pub regions: Vec<ReviewRegion>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewScopeFile {
    pub path: String,
    pub status: ReviewFileStatus,
    pub region_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewScope {
    pub owner: Owner,
    pub files: Vec<ReviewScopeFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewState {
    pub files: Vec<ReviewFile>,
    pub scopes: Vec<ReviewScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnFileDiff {
    pub status: ReviewFileStatus,
    pub baseline: String,
    pub current: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ReviewTarget {
    Region {
        path: String,
        version_index: u64,
        ordinal: usize,
    },
    Regions {
        path: String,
        regions: Vec<RegionId>,
    },
    Scope {
        owner: Owner,
    },
    ScopeFile {
        owner: Owner,
        path: String,
    },
    File {
        path: String,
    },
    All,
    LastTurns {
        count: i64,
    },
}

fn project_region(region: &TurnRegion) -> ReviewRegion {
    let depends_on = region.depends_on.clone();
    match &region.change {
        Change::Opaque(change) => ReviewRegion::Opaque(OpaqueReviewRegion {
            version_index: region.region_id.version_index,
            ordinal: region.region_id.ordinal,
            owner: region.owner,
            reason: change.reason,
            decision: region.decision,
            depends_on,
        }),
        Change::Text(change) => ReviewRegion::Text(TextReviewRegion {
            version_index: region.region_id.version_index,
            ordinal: region.region_id.ordinal,
            owner: region.owner,
            baseline_start: change.baseline_start,
            baseline_line_count: change.baseline_lines.len(),
            current_start: change.current_start,
            current_line_count: change.current_lines.len(),
            decision: region.decision,
            depends_on,
        }),
    }
}

fn project_status(
    log: &History<'_>,
    path: &str,
    current: &FileState,
    view: &[TurnRegion],
) -> ReviewFileStatus {
    if current.data().is_none() {
        return ReviewFileStatus::Deleted;
    }
    let undecodable = view.iter().any(|region| match &region.change {
        Change::Opaque(change) => change.reason == OpaqueReason::BinaryOrUndecodable,
        Change::Text(_) => false,
    });
    if undecodable {
        return ReviewFileStatus::BinaryOrUndecodable;
    }
    if log.original(path).data().is_none() {
        return ReviewFileStatus::Created;
    }
    ReviewFileStatus::Modified
}

fn project_file(
    log: &History<'_>,
    path: &str,
    current: &FileState,
    view: &[TurnRegion],
) -> Option<ReviewFile> {
    if view.is_empty()
        || view
            .iter()
            .all(|region| region.decision != Decision::Pending)
    {
        return None;
    }
    Some(ReviewFile {
        path: path.to_owned(),
        status: project_status(log, path, current, view),
        regions: view.iter().map(project_region).collect(),
    })
}

fn project_scopes(log: &History<'_>, files: &[ReviewFile]) -> Vec<ReviewScope> {
    log.scopes()
        .into_iter()
        .map(|owner| ReviewScope {
            owner,
            files: files
                .iter()
                .filter_map(|file| {
                    let region_count = file
                        .regions
                        .iter()
                        .filter(|region| {
                            region.owner() == owner && region.decision() == Decision::Pending
                        })
                        .count();
                    (region_count > 0).then(|| ReviewScopeFile {
                        path: file.path.clone(),
                        status: file.status,
                        region_count,
                    })
                })
                .collect(),
        })
        .collect()
}

#[must_use]
pub fn project_state(
    view: &History<'_>,
    log: &History<'_>,
    current: &[(String, FileState)],
) -> ReviewState {
    let absent = FileState::absent();
    let files: Vec<ReviewFile> = view
        .tracked_paths()
        .into_iter()
        .filter_map(|path| {
            let regions = view.regions(&path);
            let state = current
                .iter()
                .find(|(known, _)| *known == path)
                .map_or(&absent, |(_, state)| state);
            project_file(log, &path, state, &regions)
        })
        .collect();
    let scopes = project_scopes(log, &files);
    ReviewState { files, scopes }
}

#[must_use]
pub fn project_scope_diff(history: &History<'_>, path: &str, owner: Owner) -> TurnFileDiff {
    let Some((baseline, current)) = history.scope_pending_diff(path, owner) else {
        return TurnFileDiff {
            status: ReviewFileStatus::Modified,
            baseline: String::new(),
            current: String::new(),
        };
    };
    let (baseline_text, baseline_opaque) = diff_side(&baseline);
    let (current_text, current_opaque) = diff_side(&current);
    if baseline_opaque || current_opaque {
        return TurnFileDiff {
            status: ReviewFileStatus::BinaryOrUndecodable,
            baseline: String::new(),
            current: String::new(),
        };
    }
    let status = if baseline.data().is_none() {
        ReviewFileStatus::Created
    } else if current.data().is_none() {
        ReviewFileStatus::Deleted
    } else {
        ReviewFileStatus::Modified
    };
    TurnFileDiff {
        status,
        baseline: baseline_text,
        current: current_text,
    }
}

fn diff_side(state: &FileState) -> (String, bool) {
    match state.data() {
        None => (String::new(), false),
        Some(_) if state.is_binary() => (String::new(), true),
        Some(bytes) => (decode(bytes).text, false),
    }
}

#[must_use]
pub fn state_text(state: &FileState) -> String {
    state
        .data()
        .map(|bytes| decode(bytes).text)
        .unwrap_or_default()
}

pub fn decide_target(
    log: &mut Checkpointer,
    target: &ReviewTarget,
    decision: Decision,
) -> Result<Vec<String>, CheckpointError> {
    match target {
        ReviewTarget::Region {
            path,
            version_index,
            ordinal,
        } => {
            log.decide_region(path, RegionId::new(*version_index, *ordinal), decision)?;
            Ok(vec![path.clone()])
        }
        ReviewTarget::Regions { path, regions } => {
            for region in regions {
                log.decide_region(path, *region, decision)?;
            }
            Ok(vec![path.clone()])
        }
        ReviewTarget::File { path } => {
            log.decide_file(path, decision)?;
            Ok(vec![path.clone()])
        }
        ReviewTarget::ScopeFile { owner, path } => {
            log.decide_scope(path, *owner, decision)?;
            Ok(vec![path.clone()])
        }
        ReviewTarget::Scope { owner } => decide_scope_everywhere(log, *owner, decision),
        ReviewTarget::All => {
            let paths = paths_with_pending(log);
            for path in &paths {
                log.decide_file(path, decision)?;
            }
            Ok(paths)
        }
        ReviewTarget::LastTurns { count } => decide_last_turns(log, *count, decision),
    }
}

fn decide_scope_everywhere(
    log: &mut Checkpointer,
    owner: Owner,
    decision: Decision,
) -> Result<Vec<String>, CheckpointError> {
    let tracked = log.history().tracked_paths();
    let mut touched = Vec::new();
    for path in tracked {
        if log
            .history()
            .regions(&path)
            .iter()
            .any(|region| region.owner == owner)
        {
            touched.push(path);
        }
    }
    for path in &touched {
        log.decide_scope(path, owner, decision)?;
    }
    Ok(touched)
}

fn decide_last_turns(
    log: &mut Checkpointer,
    count: i64,
    decision: Decision,
) -> Result<Vec<String>, CheckpointError> {
    let Ok(count) = usize::try_from(count) else {
        return Ok(Vec::new());
    };
    if count == 0 {
        return Ok(Vec::new());
    }
    let (frontier, turn_ids) = {
        let history = log.history();
        (history.accepted_turn_frontier(), history.turn_ids())
    };
    let pending = turn_ids.get(frontier..).unwrap_or_default();
    let selected = pending
        .get(pending.len().saturating_sub(count)..)
        .unwrap_or_default()
        .to_vec();
    let mut affected = Vec::new();
    for turn_id in selected {
        affected.extend(decide_scope_everywhere(
            log,
            Owner::Agent { turn_id },
            decision,
        )?);
    }
    Ok(affected)
}

fn paths_with_pending(log: &Checkpointer) -> Vec<String> {
    let history = log.history();
    history
        .tracked_paths()
        .into_iter()
        .filter(|path| {
            history
                .effective(path)
                .values()
                .any(|decision| *decision == Decision::Pending)
        })
        .collect()
}
