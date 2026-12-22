use std::collections::BTreeSet;

use super::adapter::processed;
use super::error::{BackendFailure, CallFailure, LocalFailure, LocalKind, WrappedCause};
use super::transport::merge_headers;
use super::types::{Chunk, Message, Role, Usage};
use crate::provider::config::{BackendKind, ProviderConfig};

#[must_use]
pub fn reorder_for_tool_adjacency(messages: Vec<Message>) -> Vec<Message> {
    let mut ordered = Vec::with_capacity(messages.len());
    let mut remaining = messages.into_iter();
    while let Some(message) = remaining.next() {
        let pending: BTreeSet<String> = if message.role == Role::Assistant {
            message
                .tool_calls
                .iter()
                .flatten()
                .filter_map(|call| call.id.clone())
                .collect()
        } else {
            BTreeSet::new()
        };
        ordered.push(message);
        if pending.is_empty() {
            continue;
        }
        let mut pending = pending;
        let mut displaced = Vec::new();
        while !pending.is_empty() {
            let Some(following) = remaining.next() else {
                break;
            };
            let answers = following.role == Role::Tool
                && following
                    .tool_call_id
                    .as_ref()
                    .is_some_and(|id| pending.contains(id));
            if answers {
                if let Some(id) = &following.tool_call_id {
                    pending.remove(id);
                }
                ordered.push(following);
            } else {
                displaced.push(following);
            }
        }
        ordered.extend(reorder_for_tool_adjacency(displaced));
    }
    ordered
}

#[must_use]
pub fn messages_for_backend(messages: Vec<Message>, supports_images: bool) -> Vec<Message> {
    let mut messages = reorder_for_tool_adjacency(messages);
    if !supports_images {
        for message in &mut messages {
            message.images.clear();
        }
    }
    messages
}

#[must_use]
pub fn user_agent(backend: BackendKind) -> String {
    let agent = format!("Mistral-Vibe/{}", env!("CARGO_PKG_VERSION"));
    match backend {
        BackendKind::Mistral => format!("mistral-client-python/{agent}"),
        BackendKind::Generic => agent,
    }
}

#[must_use]
pub fn extra_headers(provider: &ProviderConfig, session_id: &str) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = provider
        .extra_headers
        .iter()
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    let user_agent = user_agent(provider.backend);
    merge_headers(
        &mut headers,
        [
            ("user-agent", user_agent.as_str()),
            ("x-affinity", session_id),
        ],
    );
    headers
}

#[derive(Debug, Clone, PartialEq)]
pub struct Answered {
    pub chunk: Chunk,
    pub usage: Usage,
    pub correlation_id: Option<String>,
}

impl Answered {
    #[must_use]
    pub fn message(&self) -> &Message {
        &self.chunk.message
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Failed {
    pub failure: CallFailure,
    pub appended: Option<Message>,
    pub usage: Option<Usage>,
    pub partial: Option<Chunk>,
}

#[must_use]
pub fn classify(failure: BackendFailure, provider: &str, model: &str) -> CallFailure {
    let wrap = |cause| CallFailure::Wrapped {
        provider: provider.to_owned(),
        model: model.to_owned(),
        cause,
    };
    match failure {
        BackendFailure::Backend(error) => {
            if error.status == Some(429) {
                CallFailure::RateLimit {
                    provider: provider.to_owned(),
                    model: model.to_owned(),
                    cause: error,
                }
            } else if error.is_context_too_long() {
                CallFailure::ContextTooLong {
                    provider: provider.to_owned(),
                    model: model.to_owned(),
                    cause: error,
                }
            } else if error.is_response_too_long() {
                CallFailure::ResponseTooLong {
                    provider: provider.to_owned(),
                    model: model.to_owned(),
                    cause: error,
                }
            } else if error.is_invalid_model() {
                CallFailure::InvalidModel(error)
            } else {
                wrap(WrappedCause::Backend(error))
            }
        }
        BackendFailure::Local(local) => wrap(WrappedCause::Local(local)),
        BackendFailure::ResponsesStream(error) => wrap(WrappedCause::Local(LocalFailure::new(
            LocalKind::Runtime,
            error.message,
        ))),
    }
}

fn interrupted(partial: Option<&Chunk>) -> Option<Message> {
    let content = partial?.message.content.as_deref()?;
    (!content.is_empty()).then(|| Message::assistant().with_content(content))
}

fn refusal(chunk: &Chunk, provider: &str, model: &str) -> Option<CallFailure> {
    let stop = chunk.stop.as_ref().filter(|stop| stop.is_refusal())?;
    Some(CallFailure::Refusal {
        provider: provider.to_owned(),
        model: model.to_owned(),
        category: stop.category.clone(),
        explanation: stop.explanation.clone(),
    })
}

#[derive(Debug)]
pub struct StreamingCall {
    provider: String,
    model: String,
    emits_finish_reason: bool,
    aggregate: Option<Chunk>,
    usage: Usage,
    correlation_id: Option<String>,
}

impl StreamingCall {
    #[must_use]
    pub fn new(provider: &ProviderConfig, model: &str) -> Self {
        Self {
            provider: provider.name.clone(),
            model: model.to_owned(),
            emits_finish_reason: provider.emits_finish_reason,
            aggregate: None,
            usage: Usage::default(),
            correlation_id: None,
        }
    }

    #[must_use]
    pub fn correlation_id(&self) -> Option<&str> {
        self.correlation_id.as_deref()
    }

    pub fn push(&mut self, chunk: Chunk) -> Result<Chunk, Box<Failed>> {
        if let Some(correlation) = chunk.correlation_id.clone() {
            self.correlation_id = Some(correlation);
        }
        self.usage = self.usage + chunk.usage.unwrap_or_default();
        let piece = Chunk {
            message: processed(chunk.message),
            usage: chunk.usage,
            correlation_id: None,
            stop: chunk.stop,
        };
        let folded = match self.aggregate.take() {
            None => piece.clone(),
            Some(aggregate) => match aggregate.clone().merge(piece.clone()) {
                Ok(folded) => folded,
                Err(error) => {
                    return Err(Box::new(Failed {
                        failure: CallFailure::Wrapped {
                            provider: self.provider.clone(),
                            model: self.model.clone(),
                            cause: WrappedCause::Local(LocalFailure::new(
                                LocalKind::Value,
                                error.to_string(),
                            )),
                        },
                        appended: None,
                        usage: None,
                        partial: Some(aggregate),
                    }));
                }
            },
        };
        self.aggregate = Some(folded);
        Ok(piece)
    }

    #[must_use]
    pub fn fail(self, failure: BackendFailure) -> Failed {
        let appended = match failure {
            BackendFailure::Backend(_) => interrupted(self.aggregate.as_ref()),
            _ => None,
        };
        Failed {
            failure: classify(failure, &self.provider, &self.model),
            appended,
            usage: None,
            partial: self.aggregate,
        }
    }

    pub fn finish(self) -> Result<Answered, Box<Failed>> {
        let emits_finish_reason = self.emits_finish_reason;
        let aggregate = match self.aggregate {
            Some(aggregate) if !(emits_finish_reason && aggregate.stop.is_none()) => aggregate,
            partial => {
                return Err(Box::new(Failed {
                    failure: CallFailure::IncompleteStream {
                        provider: self.provider,
                        model: self.model,
                    },
                    appended: interrupted(partial.as_ref()),
                    usage: None,
                    partial,
                }));
            }
        };
        if aggregate.usage.is_none() {
            return Err(Box::new(Failed {
                failure: CallFailure::Wrapped {
                    provider: self.provider,
                    model: self.model,
                    cause: WrappedCause::MissingUsage { streaming: true },
                },
                appended: None,
                usage: None,
                partial: Some(aggregate),
            }));
        }
        if let Some(failure) = refusal(&aggregate, &self.provider, &self.model) {
            return Err(Box::new(Failed {
                failure,
                appended: Some(aggregate.message.clone()),
                usage: Some(self.usage),
                partial: Some(aggregate),
            }));
        }
        Ok(Answered {
            chunk: aggregate,
            usage: self.usage,
            correlation_id: self.correlation_id,
        })
    }
}

pub fn finish_complete(
    result: Result<Chunk, BackendFailure>,
    provider: &ProviderConfig,
    model: &str,
) -> Result<Answered, Box<Failed>> {
    let chunk = result.map_err(|failure| {
        Box::new(Failed {
            failure: classify(failure, &provider.name, model),
            appended: None,
            usage: None,
            partial: None,
        })
    })?;
    let Some(usage) = chunk.usage else {
        return Err(Box::new(Failed {
            failure: CallFailure::Wrapped {
                provider: provider.name.clone(),
                model: model.to_owned(),
                cause: WrappedCause::MissingUsage { streaming: false },
            },
            appended: None,
            usage: None,
            partial: Some(chunk),
        }));
    };
    let correlation_id = chunk.correlation_id;
    let chunk = Chunk {
        message: processed(chunk.message),
        usage: Some(usage),
        correlation_id: None,
        stop: chunk.stop,
    };
    if let Some(failure) = refusal(&chunk, &provider.name, model) {
        return Err(Box::new(Failed {
            failure,
            appended: Some(chunk.message.clone()),
            usage: Some(usage),
            partial: Some(chunk),
        }));
    }
    Ok(Answered {
        chunk,
        usage,
        correlation_id,
    })
}
