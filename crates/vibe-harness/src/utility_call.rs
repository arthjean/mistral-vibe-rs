use std::collections::BTreeMap;

use vibe_core::events::ModelMessage;
use vibe_core::provider::config::{ModelConfig, ThinkingLevel};
use vibe_core::provider::{ProviderInput, RequestDialect, RequestLimits};

pub(crate) struct UtilityCall<'a> {
    pub(crate) model: &'a ModelConfig,
    pub(crate) metadata: &'a BTreeMap<String, String>,
    pub(crate) session_id: &'a str,
    pub(crate) call_type: &'a str,
    pub(crate) message_id: Option<&'a str>,
    pub(crate) system_prompt: &'a str,
}

impl UtilityCall<'_> {
    pub(crate) fn input(&self, prompt: String) -> ProviderInput {
        let mut model = self.model.clone();
        model.temperature = 0.0;
        model.thinking = ThinkingLevel::Off;
        let mut metadata = self.metadata.clone();
        metadata.insert("call_type".to_owned(), self.call_type.to_owned());
        if let Some(message_id) = self.message_id {
            metadata.insert("message_id".to_owned(), message_id.to_owned());
        }
        ProviderInput {
            turn_id: None,
            session_id: Some(self.session_id.to_owned()),
            model_override: Some(model.alias.clone()),
            model: Some(model),
            messages: vec![
                ModelMessage::System {
                    content: self.system_prompt.to_owned(),
                },
                ModelMessage::user(prompt),
            ],
            stream: false,
            images: Vec::new(),
            tools: Vec::new(),
            tool_choice: None,
            thinking: false,
            reasoning_effort: None,
            headers: BTreeMap::new(),
            limits: RequestLimits::default(),
            metadata,
            dialect: RequestDialect::Unified,
        }
    }
}
