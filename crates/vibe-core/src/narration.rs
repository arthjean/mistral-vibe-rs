use serde_json::{Map, Value};

use crate::llm::retry::NoRetryObserver;
use crate::llm::types::Message;
use crate::llm::{Backend, BackendContext, ModelRequest, call, utility};
use crate::observability::{self, LogLevel};
use crate::prompt::library::UtilityPrompt;
use crate::provider::config::{BackendKind, ProviderConfig};

pub const NARRATION_PROVIDER: &str = "mistral";
pub const MAX_TOKENS: u64 = 512;

#[derive(Debug, Clone, Copy)]
pub struct TurnSummaryInput<'a> {
    pub user_message: &'a str,
    pub assistant_text: &'a str,
    pub error: Option<&'a str>,
}

#[must_use]
pub fn user_content(input: &TurnSummaryInput<'_>) -> String {
    let mut sections = vec![format!("## User Request\n{}", input.user_message)];
    if !input.assistant_text.is_empty() {
        sections.push(format!("## Assistant Response\n{}", input.assistant_text));
    }
    if let Some(error) = input.error.filter(|error| !error.is_empty()) {
        sections.push(format!("## Error\n{error}"));
    }
    sections.join("\n\n")
}

pub async fn summarize(
    providers: &[ProviderConfig],
    context: &BackendContext,
    input: &TurnSummaryInput<'_>,
    metadata: &Map<String, Value>,
) -> Option<String> {
    let provider = providers
        .iter()
        .find(|provider| provider.name == NARRATION_PROVIDER)?
        .clone();
    if !provider.api_key_env_var.is_empty()
        && context
            .credentials
            .resolve(&provider.api_key_env_var)
            .is_none()
    {
        return None;
    }
    let backend = match Backend::new(provider, context.clone()) {
        Ok(backend) => backend,
        Err(error) => {
            observability::log(
                LogLevel::Warning,
                &format!("Turn summary generation failed: {error}"),
            );
            return None;
        }
    };
    let messages = [
        Message::system(UtilityPrompt::TurnSummary.text()),
        Message::user(user_content(input)),
    ];
    let headers = [(
        "user-agent".to_owned(),
        call::user_agent(BackendKind::Mistral),
    )];
    let model = utility::fast_model();
    let answer = backend
        .complete(
            &ModelRequest {
                unified: false,
                model: &model,
                messages: &messages,
                temperature: 0.0,
                tools: None,
                max_tokens: Some(MAX_TOKENS),
                tool_choice: None,
                extra_headers: &headers,
                metadata: Some(metadata),
            },
            &NoRetryObserver,
        )
        .await;
    match answer {
        Ok(chunk) => Some(chunk.message.content.unwrap_or_default()),
        Err(error) => {
            observability::log(
                LogLevel::Warning,
                &format!("Turn summary generation failed: {error}"),
            );
            None
        }
    }
}

#[cfg(test)]
mod narration_tests;
