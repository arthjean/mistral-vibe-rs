use super::*;
use vibe_core::tools::document::Document;

pub(crate) const DEFAULT_SUBAGENT: &str = "explore";

pub(crate) fn task_spec() -> ToolSpec {
    ToolSpec {
        name: "task".to_owned(),
        description: "Hand a bounded task to a subagent, which runs in its own session and \
                      reports back once. State the task self-contained: the subagent sees none \
                      of this conversation."
            .to_owned(),
        input_schema: ObjectSchema::new()
            .required(
                "task",
                Property::string().described("The task for the subagent to perform"),
            )
            .optional(
                "agent",
                Property::string()
                    .described("Which specialized subagent runs the task")
                    .with_default(DEFAULT_SUBAGENT),
            )
            .forbid_extra_properties()
            .build(),
        output_schema: None,
        config: Value::Null,
        state: Value::Null,
        availability: ToolAvailability::Available,
        presentation: vibe_core::tools::ToolPresentationKind::Generic,
        source: ToolSource::BuiltIn,
        selection_priority: 40,
    }
}

pub(super) struct ProviderSubagentRunner {
    provider: Arc<dyn CompletionProvider>,
    system_prompt: String,
    subagent_prompt: Option<crate::client::SubagentPromptComposer>,
    subagent_model: Option<crate::client::SubagentModelResolver>,
    tools: ToolRegistry,
    input_price_per_million_micros: u64,
    output_price_per_million_micros: u64,
    pricing: (f64, f64, Option<f64>),
    parent_intent: SessionIntent,
    hooks: crate::session_hooks::SessionHooks,
}

pub(super) struct ProviderSamplingHandler {
    pub(super) provider: Arc<dyn CompletionProvider>,
    pub(super) model: String,
}

impl LiveTurnDriver {
    pub(super) fn register_task_tool(
        &self,
        reservation: &TurnReservation,
        store: SessionStore,
        parent_session_id: String,
    ) -> Result<(), DriverError> {
        let agents = reservation
            .system_prompt
            .as_ref()
            .map_or_else(|| vec![built_in_subagent()], |prompt| prompt.agents.clone())
            .into_iter()
            .map(|profile| (profile.name.clone(), profile))
            .collect::<BTreeMap<_, _>>();
        let runner = Arc::new(ProviderSubagentRunner {
            provider: self.provider.clone(),
            system_prompt: self.system_prompt.clone(),
            subagent_prompt: reservation
                .system_prompt
                .as_ref()
                .map(|prompt| Arc::clone(&prompt.subagent)),
            subagent_model: reservation
                .system_prompt
                .as_ref()
                .map(|prompt| Arc::clone(&prompt.subagent_model)),
            tools: reservation.tools.clone(),
            input_price_per_million_micros: self.input_price_per_million_micros,
            output_price_per_million_micros: self.output_price_per_million_micros,
            pricing: reservation.pricing,
            parent_intent: reservation.intent.clone(),
            hooks: reservation.hooks.clone(),
        });
        let manager = Arc::new(SubagentManager::new(store, runner));
        let guard = reservation.tools.guard().ok_or_else(|| {
            DriverError::Tool(
                "`task` cannot be published for a session with no permission guard".to_owned(),
            )
        })?;
        let settings = guard.config.clone();
        reservation
            .tools
            .register(
                task_spec(),
                Arc::new(PolicyGuardedTool::new(
                    "task",
                    guard.policy.clone(),
                    guard.approval.clone(),
                    Arc::new(move |invocation: &vibe_core::tools::ToolInvocation| {
                        Ok(resolve_task_tool_permission(
                            requested_agent(&invocation.arguments),
                            &settings.view::<SharedToolConfig>("task"),
                        ))
                    }),
                    task_handler(manager, agents, parent_session_id),
                )),
            )
            .map(drop)
            .map_err(|error| DriverError::Tool(error.to_string()))
    }
}

fn requested_agent(arguments: &Value) -> &str {
    arguments
        .get("agent")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_SUBAGENT)
}

pub(crate) fn built_in_subagent() -> AgentProfile {
    AgentProfile {
        name: DEFAULT_SUBAGENT.to_owned(),
        display_name: "Explore".to_owned(),
        description: "Inspect a bounded task in an independent child session".to_owned(),
        kind: AgentKind::Subagent,
        safety: "read_only".to_owned(),
        overrides: toml::Table::new(),
        source: ExtensionSource::Builtin,
        path: None,
    }
}

pub(crate) fn task_handler(
    manager: Arc<SubagentManager>,
    agents: BTreeMap<String, AgentProfile>,
    parent_session_id: String,
) -> Arc<dyn ToolHandler> {
    Arc::new(
        move |invocation: &vibe_core::tools::ToolInvocation,
              output: vibe_core::tools::ToolOutputSink|
              -> OwnedToolHandlerFuture {
            let manager = manager.clone();
            let agents = agents.clone();
            let parent_session_id = parent_session_id.clone();
            let arguments = invocation.arguments.clone();
            let tool_call_id = invocation.call_id.clone();
            Box::pin(async move {
                let agent_name = requested_agent(&arguments);
                let task = arguments
                    .get("task")
                    .and_then(Value::as_str)
                    .filter(|task| !task.is_empty())
                    .ok_or_else(|| vibe_core::tools::ToolError::SchemaViolation {
                        path: "/task".to_owned(),
                        message: "must be a non-empty string".to_owned(),
                    })?;
                let agent = agents.get(agent_name).cloned().ok_or_else(|| {
                    vibe_core::tools::ToolError::Unavailable(format!(
                        "no agent named `{agent_name}` can be delegated to"
                    ))
                })?;
                if agent.kind != AgentKind::Subagent {
                    return Err(vibe_core::tools::ToolError::Unavailable(format!(
                        "`{agent_name}` is a primary agent, and `task` only starts subagents: \
                         a delegated run may not open another top-level loop"
                    )));
                }
                let signal: DelegationSignal = Arc::new(move |update| {
                    let _ = match update {
                        DelegationUpdate::Linked(child) => output.link_child_session(&child),
                        DelegationUpdate::Progress(line) => output.emit(line),
                    };
                });
                let effect = manager
                    .delegate(
                        DelegationRequest {
                            parent_session_id,
                            tool_call_id,
                            agent,
                            prompt: task.to_owned(),
                            logging: ChildLoggingPolicy::SummaryOnly,
                            signal: Some(signal),
                        },
                        crate::host::now_millis(),
                    )
                    .await
                    .map_err(|error| vibe_core::tools::ToolError::Execution(error.to_string()))?;
                Ok(Document::new()
                    .field("response", effect.result.as_str())
                    .field("turns_used", effect.turns_used)
                    .field("completed", effect.completed)
                    .into_output(json!({"kind": "subagent", "effect": effect})))
            })
        },
    )
}

fn subagent_prompt(task: &str, scratchpad: Option<&Path>) -> String {
    match scratchpad {
        Some(directory) => format!(
            "Your parent session's scratchpad is {}; files there can be read and written \
             without asking.\n\n{task}",
            directory.display()
        ),
        None => task.to_owned(),
    }
}

struct SubagentProgress {
    reducer: Mutex<ProjectionReducer>,
    signal: Option<DelegationSignal>,
    skipped: std::sync::atomic::AtomicBool,
}

impl EventObserver for SubagentProgress {
    fn observe(&self, envelope: &vibe_core::events::EventEnvelope) -> Result<(), String> {
        let mut reducer = lock(&self.reducer);
        let _ = reducer.apply(envelope);
        let vibe_core::events::EngineEvent::ToolResult {
            call_id, skipped, ..
        } = &envelope.event
        else {
            return Ok(());
        };
        if *skipped {
            self.skipped
                .store(true, std::sync::atomic::Ordering::Release);
            return Ok(());
        }
        let line = reducer
            .state()
            .history
            .iter()
            .find_map(|entry| match entry {
                vibe_core::events::PublicHistoryEntry::Effect {
                    metadata,
                    detail,
                    state: vibe_core::events::PublicEffectState::Completed { display, .. },
                    ..
                } if metadata.id == *call_id => Some(format!(
                    "{}: {}",
                    detail.tool_name,
                    format!("{} {}", display.verb, display.message).trim()
                )),
                _ => None,
            });
        if let (Some(line), Some(signal)) = (line, &self.signal) {
            signal(DelegationUpdate::Progress(line));
        }
        Ok(())
    }
}

impl SubagentRunner for ProviderSubagentRunner {
    fn run<'a>(
        &'a self,
        context: ChildContext,
        cancellation: CancellationToken,
    ) -> SubagentFuture<'a> {
        Box::pin(async move {
            let metadata = context
                .store
                .open(&context.child_session_id)
                .map_err(|error| error.to_string())?
                .metadata;
            let parent_executor = SessionToolExecutor::new(self.tools.clone(), &self.parent_intent);
            let settings = context.agent.runtime_settings();
            let enabled_by_agent = context
                .agent
                .overrides
                .contains_key("enabled_tools")
                .then(|| NameFilter::new(&settings.enabled_tools));
            let disabled_by_agent = NameFilter::new(&settings.disabled_tools);
            let policy_restricted_tools = settings
                .permission_rules
                .iter()
                .map(|rule| rule.tool.clone())
                .collect::<BTreeSet<_>>();
            let allowed = self
                .tools
                .available(None, &NameFilter::default())
                .into_iter()
                .filter(|spec| {
                    parent_executor.permits(&spec.name)
                        && !disabled_by_agent.matches(&spec.name)
                        && !policy_restricted_tools.contains(&spec.name)
                        && enabled_by_agent
                            .as_ref()
                            .is_none_or(|enabled| enabled.matches(&spec.name))
                })
                .map(|spec| spec.name)
                .collect();
            let mut executor = parent_executor.with_allowed_tools(allowed);
            if let Some(refusal) = context.delegation_refusal() {
                executor = executor.refusing("task", refusal);
            }
            let definitions = executor.definitions();
            let content = match &self.subagent_prompt {
                Some(compose) => compose(&context.agent)?,
                None => self.system_prompt.clone(),
            };
            let messages = vec![ModelMessage::System { content }];
            let model = self
                .subagent_model
                .as_ref()
                .and_then(|resolve| resolve(&context.agent));
            let input = ProviderInput {
                dialect: Default::default(),
                turn_id: Some(format!("{}-turn", context.child_session_id)),
                session_id: None,
                model_override: settings.model,
                model,
                messages,
                stream: true,
                images: Vec::new(),
                tools: definitions,
                tool_choice: None,
                thinking: settings.thinking.unwrap_or(false),
                reasoning_effort: settings.reasoning_effort,
                headers: BTreeMap::new(),
                limits: RequestLimits::default(),
                metadata: BTreeMap::from([
                    (
                        "parent_session_id".to_owned(),
                        context.parent_session_id.clone(),
                    ),
                    ("agent".to_owned(), context.agent.name.clone()),
                    (
                        "working_directory".to_owned(),
                        context.working_directory.clone(),
                    ),
                ]),
            };
            let transcript_path = if context.logging == ChildLoggingPolicy::Disabled {
                String::new()
            } else {
                crate::session_hooks::transcript_path(&context.store.session_path(&metadata))
            };
            let hooks = crate::session_hooks::SessionHooks::from_config(
                self.hooks.config().clone(),
                std::path::Path::new(&context.working_directory),
            )
            .turn_hooks(
                transcript_path,
                context.working_directory.clone(),
                Some(context.parent_session_id.clone()),
            );
            let progress = Arc::new(SubagentProgress {
                reducer: Mutex::new(ProjectionReducer::new(context.child_session_id.clone())),
                signal: context.signal.clone(),
                skipped: std::sync::atomic::AtomicBool::new(false),
            });
            let mut engine = ConversationEngine::new(self.provider.clone())
                .with_tools(executor)
                .with_working_directory(context.working_directory)
                .with_sink(
                    SessionTranscriptSink::new(context.store.clone(), metadata)
                        .with_pricing(self.pricing),
                )
                .with_observer(progress.clone())
                .with_limits(EngineLimits {
                    input_price_per_million_micros: self.input_price_per_million_micros,
                    output_price_per_million_micros: self.output_price_per_million_micros,
                    ..EngineLimits::default()
                });
            if let Some(hooks) = hooks {
                engine = engine.with_hooks(hooks);
            }
            let scratchpad = self.tools.guard().and_then(|guard| guard.scratchpad);
            let prompt = subagent_prompt(&context.prompt, scratchpad.as_deref());
            let outcome = engine
                .run_turn(
                    context.child_session_id.clone(),
                    input,
                    prompt,
                    cancellation,
                )
                .await;
            let (messages, completed, error) = match outcome {
                Ok(outcome) => (
                    outcome.messages,
                    outcome.stop_reason == TurnStopReason::Complete,
                    None,
                ),
                Err(error) => (
                    context
                        .store
                        .open(&context.child_session_id)
                        .map(|session| session.messages)
                        .unwrap_or_default(),
                    false,
                    Some(error.to_string()),
                ),
            };
            let assistant = messages
                .iter()
                .filter_map(|message| match message {
                    ModelMessage::Assistant { content, .. } => Some(content.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            let mut response = assistant.concat();
            if let Some(error) = &error {
                response.push_str(&format!("\n[Subagent error: {error}]"));
            }
            Ok(SubagentRun {
                response,
                turns_used: u32::try_from(assistant.len()).unwrap_or(u32::MAX),
                completed: completed
                    && !progress.skipped.load(std::sync::atomic::Ordering::Acquire),
            })
        })
    }
}

impl SamplingHandler for ProviderSamplingHandler {
    fn complete<'a>(&'a self, request: SamplingRequest) -> McpFuture<'a, SamplingResponse> {
        Box::pin(async move {
            let input = ProviderInput {
                dialect: Default::default(),
                turn_id: None,
                session_id: None,
                model_override: None,
                model: None,
                messages: request
                    .messages
                    .into_iter()
                    .map(|message| match message.role {
                        SamplingRole::System => ModelMessage::System {
                            content: message.content,
                        },
                        SamplingRole::User => ModelMessage::user(message.content),
                        SamplingRole::Assistant => ModelMessage::Assistant {
                            message_id: None,
                            reasoning_message_id: None,
                            content: message.content,
                            reasoning: None,
                            reasoning_payloads: Vec::new(),
                            tool_calls: Vec::new(),
                            keeps_empty_content: false,
                        },
                    })
                    .collect(),
                stream: false,
                images: Vec::new(),
                tools: Vec::new(),
                tool_choice: None,
                thinking: false,
                reasoning_effort: None,
                headers: BTreeMap::new(),
                limits: RequestLimits {
                    max_tokens: request.max_tokens,
                    temperature_millis: request.temperature_millis,
                },
                metadata: BTreeMap::from([("operation".to_owned(), "mcp_sampling".to_owned())]),
            };
            let message = self
                .provider
                .complete(&input)
                .await
                .map_err(|error| McpError::Tool(error.to_string()))?;
            Ok(SamplingResponse {
                text: message.text,
                model: self.model.clone(),
            })
        })
    }
}
