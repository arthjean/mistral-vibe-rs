use serde::Deserialize;
use serde_json::{Map, Value};

const fn default_history_limit() -> usize {
    200
}

const fn default_list_limit() -> usize {
    50
}

const fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ListParams {
    #[serde(default = "default_list_limit")]
    pub(super) limit: usize,
    pub(super) cwd: Option<String>,
    #[serde(default)]
    pub(super) include_archived: bool,
    pub(super) pinned: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResumeParams {
    pub(super) session_id: String,
    #[serde(default)]
    pub(super) agent_config: Map<String, Value>,
    #[serde(default = "default_history_limit")]
    pub(super) history_limit: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ForkParams {
    pub(super) source_session_id: String,
    pub(super) entry_id: Option<String>,
    #[serde(default = "default_history_limit")]
    pub(super) history_limit: usize,
    #[serde(default = "default_true")]
    pub(super) attach: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ReadParams {
    pub(super) session_id: String,
    pub(super) history: Option<HistoryPage>,
}

#[derive(Deserialize)]
pub(super) struct HistoryPage {
    pub(super) limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct MarkParams {
    pub(super) session_id: String,
    #[serde(default)]
    pub(super) pinned: bool,
    #[serde(default)]
    pub(super) archived: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RenameParams {
    pub(super) session_id: String,
    pub(super) title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InjectParams {
    pub(super) input: Vec<Value>,
    #[serde(default)]
    pub(super) as_message: bool,
}

#[derive(Deserialize)]
#[serde(try_from = "SentCallbackResult")]
pub(in crate::server) struct CallbackResultParams {
    pub(super) sent: Value,
    pub(in crate::server) callback_id: String,
    pub(in crate::server) output: Option<Value>,
    pub(in crate::server) error: Option<CallbackResultError>,
}

#[derive(Deserialize)]
pub(in crate::server) struct CallbackResultError {
    pub(in crate::server) message: String,
}

#[derive(Deserialize)]
struct SentCallbackResult {
    result: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CallbackResult {
    callback_id: String,
    output: Option<Value>,
    error: Option<CallbackResultError>,
}

impl TryFrom<SentCallbackResult> for CallbackResultParams {
    type Error = serde_json::Error;

    fn try_from(sent: SentCallbackResult) -> Result<Self, Self::Error> {
        let result = CallbackResult::deserialize(&sent.result)?;
        Ok(Self {
            sent: sent.result,
            callback_id: result.callback_id,
            output: result.output,
            error: result.error,
        })
    }
}

#[derive(Deserialize)]
pub(super) struct LoopCreateParams {
    pub(super) interval: String,
    pub(super) prompt: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct LoopDeleteParams {
    pub(super) loop_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProcessOutputParams {
    pub(super) session_id: String,
    pub(super) process_id: String,
    pub(super) from_end: bool,
    pub(super) cursor: u64,
    pub(super) wait_ms: u64,
    pub(super) max_bytes: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ProcessStopParams {
    pub(super) session_id: String,
    pub(super) process_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QueueInputParams {
    pub(super) entries: Vec<Value>,
    pub(super) idempotency_key: Option<String>,
    pub(super) queue_item_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QueueItemParams {
    pub(super) queue_item_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QueueSteerParams {
    pub(super) queue_item_id: String,
    pub(super) expected_turn_id: String,
}
