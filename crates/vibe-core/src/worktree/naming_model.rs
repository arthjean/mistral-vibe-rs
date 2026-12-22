use std::sync::Arc;
use std::time::Duration;

use crate::engine::CompletionProvider;
use crate::events::ModelMessage;
use crate::llm::availability::ModelAvailability;
use crate::llm::completion::LlmCompletion;
use crate::llm::{BackendContext, Credentials, utility};
use crate::observability::{self, LogLevel};
use crate::prompt::library::UtilityPrompt;
use crate::provider::config::{ApiSettings, ModelRouting};
use crate::provider::{ProviderInput, RequestLimits};
use crate::telemetry::{LaunchContext, TelemetryCallType};

pub const REQUEST_TIMEOUT: Duration = Duration::from_millis(1_500);
pub const TOTAL_TIMEOUT: Duration = Duration::from_millis(2_000);
pub const MAX_TOKENS: u32 = 24;

#[must_use]
pub fn utility_provider(
    routing: &ModelRouting,
    credentials: Arc<dyn Credentials>,
) -> Option<Arc<dyn CompletionProvider>> {
    let selection = utility::select(
        routing,
        credentials.as_ref(),
        ModelAvailability::global(),
        None,
    )
    .ok()?;
    let key = &selection.provider.api_key_env_var;
    if !key.is_empty() && credentials.resolve(key).is_none() {
        return None;
    }
    let context = BackendContext::ambient(
        ApiSettings {
            timeout: REQUEST_TIMEOUT,
            retry_max_elapsed_time: Duration::ZERO,
            ..ApiSettings::default()
        },
        credentials,
    );
    let name = selection.model.name.clone();
    let completion =
        LlmCompletion::new(selection.provider, vec![selection.model], name, context).ok()?;
    Some(Arc::new(completion))
}

#[must_use]
pub fn suggest_worktree_name_blocking(
    prompt: Option<&str>,
    provider: Option<&dyn CompletionProvider>,
    launch: Option<&LaunchContext>,
) -> Option<String> {
    let prompt = prompt.filter(|prompt| !prompt.is_empty())?;
    let provider = provider?;
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .ok()?;
                runtime.block_on(suggest_worktree_name(Some(prompt), Some(provider), launch))
            })
            .join()
            .ok()
            .flatten()
    })
}

pub async fn suggest_worktree_name(
    prompt: Option<&str>,
    provider: Option<&dyn CompletionProvider>,
    launch: Option<&LaunchContext>,
) -> Option<String> {
    let prompt = prompt.filter(|prompt| !prompt.is_empty())?;
    let provider = provider?;
    match tokio::time::timeout(TOTAL_TIMEOUT, complete(prompt, provider, launch)).await {
        Ok(answer) => answer,
        Err(_) => {
            observability::log(LogLevel::Debug, "Worktree name suggestion timed out");
            None
        }
    }
}

async fn complete(
    prompt: &str,
    provider: &dyn CompletionProvider,
    launch: Option<&LaunchContext>,
) -> Option<String> {
    let input = ProviderInput {
        dialect: Default::default(),
        turn_id: None,
        session_id: None,
        model_override: None,
        model: None,
        messages: vec![
            ModelMessage::System {
                content: UtilityPrompt::WorktreeName.text().to_owned(),
            },
            ModelMessage::user(prompt.to_owned()),
        ],
        stream: false,
        images: Vec::new(),
        tools: Vec::new(),
        tool_choice: None,
        thinking: false,
        reasoning_effort: None,
        headers: std::collections::BTreeMap::new(),
        limits: RequestLimits {
            max_tokens: Some(MAX_TOKENS),
            temperature_millis: Some(0),
        },
        metadata: utility::request_metadata(launch, None, TelemetryCallType::WorktreeTitle)
            .into_iter()
            .filter_map(|(key, value)| match value {
                serde_json::Value::String(value) => Some((key, value)),
                _ => None,
            })
            .collect(),
    };
    match tokio::time::timeout(REQUEST_TIMEOUT, provider.complete(&input)).await {
        Ok(Ok(answer)) => {
            let text = answer.text.trim().to_owned();
            (!text.is_empty()).then_some(text)
        }
        Ok(Err(error)) => {
            observability::log(
                LogLevel::Warning,
                &format!("Worktree name suggestion failed: {error}"),
            );
            None
        }
        Err(_) => {
            observability::log(LogLevel::Debug, "Worktree name suggestion timed out");
            None
        }
    }
}
