mod params;
#[cfg(test)]
mod params_tests;

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::Value;

use super::{ParamsRejection, ProtocolFault, ServerRequest};
use params::{ReviewCall, ReviewRequest};
use vibe_core::checkpoints::ReviewError;
use vibe_core::workspace::ReviewManager;
use vibe_protocol::ProtocolErrorCode;

pub(super) fn is_review_method(method: &str) -> bool {
    matches!(
        method,
        "review/approve"
            | "review/baseline"
            | "review/hunks"
            | "review/revert"
            | "review/state"
            | "review/turnDiff"
    )
}

pub(super) fn no_session() -> ProtocolFault {
    ProtocolFault::plain(
        ProtocolErrorCode::Conflict,
        "This method needs a session: start, resume or continue one first",
    )
}

pub(super) fn in_lifecycle(session_id: &str) -> ProtocolFault {
    ProtocolFault::plain(
        ProtocolErrorCode::Conflict,
        format!("Session lifecycle transition is active: compact:{session_id}"),
    )
}

pub(super) fn validate(request: &ServerRequest) -> Result<ReviewRequest, ProtocolFault> {
    params::parse(&request.method, &request.params)
        .map_err(|issues| ProtocolFault::InvalidParams(ParamsRejection::with_issues(issues)))
}

pub(super) fn busy(turn_id: &str) -> ProtocolFault {
    ProtocolFault::plain(
        ProtocolErrorCode::Conflict,
        format!("Session is busy running turn {turn_id}"),
    )
}

pub(super) fn answer(
    call: &ReviewCall,
    review: Option<&ReviewManager>,
) -> Result<BTreeMap<String, Value>, ProtocolFault> {
    let Some(review) = review else {
        return Ok(empty_answer(call));
    };
    match call {
        ReviewCall::State => {
            let state = review.review_state().map_err(refused)?;
            Ok(entries([
                ("files", encoded(&state.files)?),
                ("scopes", encoded(&state.scopes)?),
            ]))
        }
        ReviewCall::Baseline { path } => {
            let content = review.baseline_text(path).map_err(refused)?;
            Ok(entries([("content", Value::String(content))]))
        }
        ReviewCall::Hunks { path, owner } => {
            let hunks = review.file_hunks(path, *owner).map_err(refused)?;
            Ok(entries([("hunks", encoded(&hunks)?)]))
        }
        ReviewCall::TurnDiff { path, owner } => {
            let diff = review.scope_file_diff(path, *owner).map_err(refused)?;
            Ok(entries([
                ("status", encoded(&diff.status)?),
                ("baseline", Value::String(diff.baseline)),
                ("current", Value::String(diff.current)),
            ]))
        }
        ReviewCall::Approve(target) => {
            review.approve_review(target).map_err(refused)?;
            Ok(BTreeMap::new())
        }
        ReviewCall::Revert(target) => {
            review.revert_review(target).map_err(refused)?;
            Ok(BTreeMap::new())
        }
    }
}

fn empty_answer(call: &ReviewCall) -> BTreeMap<String, Value> {
    match call {
        ReviewCall::State => entries([
            ("files", Value::Array(Vec::new())),
            ("scopes", Value::Array(Vec::new())),
        ]),
        ReviewCall::Baseline { .. } => entries([("content", Value::String(String::new()))]),
        ReviewCall::Hunks { .. } => entries([("hunks", Value::Array(Vec::new()))]),
        ReviewCall::TurnDiff { .. } => entries([
            ("status", Value::String("modified".to_owned())),
            ("baseline", Value::String(String::new())),
            ("current", Value::String(String::new())),
        ]),
        ReviewCall::Approve(_) | ReviewCall::Revert(_) => BTreeMap::new(),
    }
}

fn refused(error: ReviewError) -> ProtocolFault {
    let code = if error.is_request_failure() {
        ProtocolErrorCode::InvalidParams
    } else {
        ProtocolErrorCode::InternalError
    };
    ProtocolFault::plain(code, error.to_string())
}

fn encoded<T: Serialize>(value: &T) -> Result<Value, ProtocolFault> {
    serde_json::to_value(value).map_err(|error| {
        ProtocolFault::internal(format!("review answer is not encodable: {error}"))
    })
}

fn entries<const N: usize>(pairs: [(&str, Value); N]) -> BTreeMap<String, Value> {
    pairs
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}
