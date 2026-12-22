use std::collections::HashMap;
use std::convert::Infallible;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::{Map, Value};

use super::executor::run_hook;
use super::models::{
    HookConfig, HookEvent, HookExecutionResult, HookInvocation, HookSeverity, HookType, HookYield,
};
use crate::matching::NameFilter;
use crate::pycompat::{self, pydantic};
use crate::sync::lock;

pub const MAX_RETRIES: u32 = 3;

#[derive(Debug)]
pub struct HooksManager {
    hooks: Vec<HookConfig>,
    cwd: PathBuf,
    retries: Mutex<HashMap<String, u32>>,
}

struct HookAction {
    status: HookSeverity,
    content: Option<String>,
    decision: Option<HookYield>,
    next: Option<HookInvocation>,
    stop: bool,
}

impl HookAction {
    const fn completed(status: HookSeverity, content: Option<String>) -> Self {
        Self {
            status,
            content,
            decision: None,
            next: None,
            stop: false,
        }
    }
}

#[derive(Debug, Default)]
struct StructuredResponse {
    deny: bool,
    reason: Option<String>,
    system_message: Option<String>,
    tool_input: Option<Map<String, Value>>,
    additional_context: Option<String>,
}

impl HooksManager {
    #[must_use]
    pub fn new(hooks: Vec<HookConfig>, cwd: PathBuf) -> Self {
        Self {
            hooks,
            cwd,
            retries: Mutex::new(HashMap::new()),
        }
    }

    #[must_use]
    pub fn has_hooks(&self, hook_type: HookType) -> bool {
        self.hooks.iter().any(|hook| hook.hook_type == hook_type)
    }

    pub fn reset_retry_count(&self) {
        lock(&self.retries).clear();
    }

    pub async fn run<F>(&self, invocation: HookInvocation, mut sink: F)
    where
        F: FnMut(HookYield) -> ControlFlow<()>,
    {
        let hook_type = invocation.hook_type();
        let hooks = self
            .hooks
            .iter()
            .filter(|hook| hook.hook_type == hook_type && matches(hook, &invocation))
            .collect::<Vec<_>>();
        if hooks.is_empty() {
            return;
        }
        let tool_name = invocation.tool_name().map(ToOwned::to_owned);
        let tool_call_id = invocation.tool_call_id().map(ToOwned::to_owned);
        if sink(HookYield::Event(HookEvent::RunStarted {
            scope: hook_type,
            tool_name: tool_name.clone(),
            tool_call_id: tool_call_id.clone(),
        }))
        .is_break()
        {
            return;
        }
        let mut current = invocation;
        for hook in hooks {
            if sink(HookYield::Event(HookEvent::Started {
                hook_name: hook.name.clone(),
                scope: hook_type,
                tool_call_id: tool_call_id.clone(),
            }))
            .is_break()
            {
                return;
            }
            let result = self
                .execute(
                    hook,
                    &current,
                    tool_name.as_deref(),
                    tool_call_id.as_deref(),
                )
                .await;
            let action = self.process(hook, &current, &result);
            let completed = HookYield::Event(HookEvent::Completed {
                hook_name: hook.name.clone(),
                status: action.status,
                content: action.content,
                scope: hook_type,
                tool_call_id: tool_call_id.clone(),
            });
            for item in std::iter::once(completed).chain(action.decision) {
                if sink(item).is_break() {
                    return;
                }
            }
            if let Some(next) = action.next {
                current = next;
            }
            if action.stop {
                break;
            }
        }
        let _ = sink(HookYield::Event(HookEvent::RunCompleted {
            scope: hook_type,
            tool_call_id,
        }));
    }

    async fn execute(
        &self,
        hook: &HookConfig,
        invocation: &HookInvocation,
        tool_name: Option<&str>,
        tool_call_id: Option<&str>,
    ) -> HookExecutionResult {
        let stdin = invocation.to_json().unwrap_or_default();
        let Ok(result) = crate::tracing::hook_span(
            crate::tracing::HookSpan {
                hook_name: &hook.name,
                hook_type: hook.hook_type.label(),
                tool_name,
                tool_call_id,
            },
            async { Ok::<_, Infallible>(run_hook(hook, &stdin, &self.cwd).await) },
        )
        .await;
        result
    }

    fn process(
        &self,
        hook: &HookConfig,
        invocation: &HookInvocation,
        result: &HookExecutionResult,
    ) -> HookAction {
        if result.timed_out || result.exit_code != Some(0) {
            let timed_out = result.timed_out || result.exit_code.is_none();
            return self.failure(
                hook,
                invocation,
                failure_reason(result),
                timed_out
                    .then(|| format!("Timed out after {}s", pycompat::repr_float(hook.timeout))),
            );
        }
        match parse_structured_response(&result.stdout) {
            Err(message) => self.failure(
                hook,
                invocation,
                format!("invalid response: {message}"),
                None,
            ),
            Ok(Some(response)) if response.deny => self.on_deny(hook, invocation, response),
            Ok(Some(response)) => self.on_allow(hook, invocation, response),
            Ok(None) => {
                self.on_passthrough(hook);
                HookAction::completed(HookSeverity::Ok, None)
            }
        }
    }

    fn failure(
        &self,
        hook: &HookConfig,
        invocation: &HookInvocation,
        reason: String,
        warning: Option<String>,
    ) -> HookAction {
        if hook.strict
            && let Some(escalation) = on_strict_failure(hook, invocation, &reason)
        {
            return escalation;
        }
        self.on_passthrough(hook);
        HookAction::completed(HookSeverity::Warning, Some(warning.unwrap_or(reason)))
    }

    fn on_passthrough(&self, hook: &HookConfig) {
        if hook.hook_type == HookType::PostAgent {
            lock(&self.retries).remove(&hook.name);
        }
    }

    fn on_deny(
        &self,
        hook: &HookConfig,
        invocation: &HookInvocation,
        response: StructuredResponse,
    ) -> HookAction {
        let reason = response.reason.unwrap_or_default();
        match invocation {
            HookInvocation::PreTool { tool_name, .. } => HookAction {
                status: HookSeverity::Error,
                content: Some(format!("Denied tool '{tool_name}'")),
                decision: Some(HookYield::ToolDenial {
                    hook_name: hook.name.clone(),
                    content: reason,
                }),
                next: None,
                stop: true,
            },
            HookInvocation::PostTool { .. } => {
                let text = match response.additional_context {
                    Some(additional) => append_text(&reason, &additional),
                    None => reason,
                };
                HookAction {
                    status: HookSeverity::Warning,
                    content: Some(response.system_message.unwrap_or_else(|| {
                        format!("Replaced tool result ({} chars)", text.chars().count())
                    })),
                    decision: Some(HookYield::TextReplacement(text.clone())),
                    next: Some(with_output_text(invocation, text)),
                    stop: false,
                }
            }
            HookInvocation::PostAgent { .. } => {
                let mut retries = lock(&self.retries);
                let used = retries.get(&hook.name).copied().unwrap_or_default();
                if used >= MAX_RETRIES {
                    return HookAction::completed(
                        HookSeverity::Error,
                        Some(format!(
                            "Failed, retries exhausted ({MAX_RETRIES}/{MAX_RETRIES})"
                        )),
                    );
                }
                let remaining = MAX_RETRIES - used;
                retries.insert(hook.name.clone(), used.saturating_add(1));
                HookAction {
                    status: HookSeverity::Error,
                    content: Some(format!(
                        "Failed, retrying ({remaining} {} remaining)",
                        if remaining == 1 { "retry" } else { "retries" }
                    )),
                    decision: Some(HookYield::UserMessage(reason)),
                    next: None,
                    stop: true,
                }
            }
        }
    }

    fn on_allow(
        &self,
        hook: &HookConfig,
        invocation: &HookInvocation,
        response: StructuredResponse,
    ) -> HookAction {
        match invocation {
            HookInvocation::PreTool {
                context,
                tool_name,
                tool_call_id,
                ..
            } => {
                let Some(rewrite) = response.tool_input else {
                    return HookAction::completed(HookSeverity::Ok, response.system_message);
                };
                let rewrite = Value::Object(rewrite);
                HookAction {
                    status: HookSeverity::Warning,
                    content: Some(
                        response
                            .system_message
                            .unwrap_or_else(|| format!("Rewrote tool_input for '{tool_name}'")),
                    ),
                    decision: Some(HookYield::ToolInputRewrite {
                        hook_name: hook.name.clone(),
                        tool_input: rewrite.clone(),
                    }),
                    next: Some(HookInvocation::PreTool {
                        context: context.clone(),
                        tool_name: tool_name.clone(),
                        tool_call_id: tool_call_id.clone(),
                        tool_input: rewrite,
                    }),
                    stop: false,
                }
            }
            HookInvocation::PostTool {
                tool_output_text, ..
            } => {
                let Some(additional) = response.additional_context else {
                    return HookAction::completed(HookSeverity::Ok, response.system_message);
                };
                let text = append_text(tool_output_text, &additional);
                HookAction {
                    status: HookSeverity::Warning,
                    content: Some(response.system_message.unwrap_or_else(|| {
                        format!(
                            "Appended {} chars to tool result",
                            additional.chars().count()
                        )
                    })),
                    decision: Some(HookYield::TextReplacement(text.clone())),
                    next: Some(with_output_text(invocation, text)),
                    stop: false,
                }
            }
            HookInvocation::PostAgent { .. } => {
                lock(&self.retries).remove(&hook.name);
                HookAction::completed(HookSeverity::Ok, response.system_message)
            }
        }
    }
}

fn matches(hook: &HookConfig, invocation: &HookInvocation) -> bool {
    match invocation.tool_name() {
        None => true,
        Some(tool_name) => {
            NameFilter::new(&[hook.matcher.as_deref().unwrap_or("*")]).matches(tool_name)
        }
    }
}

fn on_strict_failure(
    hook: &HookConfig,
    invocation: &HookInvocation,
    reason: &str,
) -> Option<HookAction> {
    match invocation {
        HookInvocation::PreTool { tool_name, .. } => Some(HookAction {
            status: HookSeverity::Error,
            content: Some(format!("Denied tool '{tool_name}' (strict)")),
            decision: Some(HookYield::ToolDenial {
                hook_name: hook.name.clone(),
                content: reason.to_owned(),
            }),
            next: None,
            stop: true,
        }),
        HookInvocation::PostTool { .. } => Some(HookAction {
            status: HookSeverity::Error,
            content: Some("Cleared tool result (strict)".to_owned()),
            decision: Some(HookYield::TextReplacement(String::new())),
            next: Some(with_output_text(invocation, String::new())),
            stop: true,
        }),
        HookInvocation::PostAgent { .. } => None,
    }
}

fn with_output_text(invocation: &HookInvocation, text: String) -> HookInvocation {
    let mut next = invocation.clone();
    if let HookInvocation::PostTool {
        tool_output_text, ..
    } = &mut next
    {
        *tool_output_text = text;
    }
    next
}

fn append_text(base: &str, addition: &str) -> String {
    if base.is_empty() {
        addition.to_owned()
    } else {
        format!("{base}\n{addition}")
    }
}

fn failure_reason(result: &HookExecutionResult) -> String {
    let Some(code) = result.exit_code.filter(|_| !result.timed_out) else {
        return "timed out".to_owned();
    };
    if !result.stderr.is_empty() {
        return result.stderr.clone();
    }
    if !result.stdout.is_empty() {
        return result.stdout.clone();
    }
    format!("exited with code {code}")
}

fn parse_structured_response(stdout: &str) -> Result<Option<StructuredResponse>, String> {
    if stdout.is_empty() {
        return Ok(None);
    }
    if let Some((message, line, column)) = super::json::decode_error(stdout) {
        return Err(format!(
            "stdout was not valid JSON: {message} at line {line} col {column}"
        ));
    }
    let parsed: Value = match serde_json::from_str(stdout) {
        Ok(parsed) => parsed,
        Err(_) if super::json::is_non_finite_literal(stdout) => {
            return Err("stdout was a JSON float, expected an object".to_owned());
        }
        Err(_) => {
            return Err("stdout was not valid JSON: Expecting value at line 1 col 1".to_owned());
        }
    };
    let Value::Object(object) = parsed else {
        return Err(format!(
            "stdout was a JSON {}, expected an object",
            pydantic::type_name(&parsed)
        ));
    };
    validate_response(&object).map(Some).map_err(|errors| {
        format!(
            "stdout JSON did not match the hook response schema: {}",
            render_validation_error(&errors)
        )
    })
}

struct ResponseError {
    location: &'static str,
    kind: &'static str,
    message: &'static str,
    input: Value,
}

fn validate_response(
    object: &Map<String, Value>,
) -> Result<StructuredResponse, Vec<ResponseError>> {
    let mut errors = Vec::new();
    let mut response = StructuredResponse::default();
    match object.get("decision") {
        None => {}
        Some(Value::String(decision)) if decision == "allow" => {}
        Some(Value::String(decision)) if decision == "deny" => response.deny = true,
        Some(other) => errors.push(ResponseError {
            location: "decision",
            kind: "literal_error",
            message: "Input should be 'allow' or 'deny'",
            input: other.clone(),
        }),
    }
    response.reason = optional_text(object, "reason", "reason", &mut errors);
    response.system_message =
        optional_text(object, "system_message", "system_message", &mut errors);
    match object.get("hook_specific_output") {
        None => {}
        Some(Value::Object(output)) => {
            match output.get("tool_input") {
                None | Some(Value::Null) => {}
                Some(Value::Object(input)) => response.tool_input = Some(input.clone()),
                Some(other) => errors.push(ResponseError {
                    location: "hook_specific_output.tool_input",
                    kind: "dict_type",
                    message: "Input should be a valid dictionary",
                    input: other.clone(),
                }),
            }
            response.additional_context = optional_text(
                output,
                "additional_context",
                "hook_specific_output.additional_context",
                &mut errors,
            );
        }
        Some(other) => errors.push(ResponseError {
            location: "hook_specific_output",
            kind: "model_type",
            message: "Input should be a valid dictionary or instance of HookSpecificOutput",
            input: other.clone(),
        }),
    }
    if errors.is_empty() {
        Ok(response)
    } else {
        Err(errors)
    }
}

fn optional_text(
    object: &Map<String, Value>,
    key: &str,
    location: &'static str,
    errors: &mut Vec<ResponseError>,
) -> Option<String> {
    match object.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(other) => {
            errors.push(ResponseError {
                location,
                kind: "string_type",
                message: "Input should be a valid string",
                input: other.clone(),
            });
            None
        }
    }
}

fn render_validation_error(errors: &[ResponseError]) -> String {
    let lines = errors
        .iter()
        .map(|error| pydantic::LineError {
            location: error.location,
            kind: error.kind,
            message: error.message,
            input: &error.input,
        })
        .collect::<Vec<_>>();
    pydantic::validation_error("HookStructuredResponse", &lines)
}
