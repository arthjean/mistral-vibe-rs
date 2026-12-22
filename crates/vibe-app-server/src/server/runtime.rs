use super::*;
use vibe_core::engine::ToolCallTally;
use vibe_harness::reconcile::AgentStatsSnapshot;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Idle,
    Running,
    WaitingCallback,
    Cancelled,
    Failed,
    Closed,
}

#[derive(Clone)]
pub(crate) struct SessionRuntime {
    pub(crate) id: String,
    pub(crate) working_directory: String,
    pub(crate) intent: SessionIntent,
    pub(crate) status: SessionStatus,
    pub(crate) active_turn: Option<String>,
    pub(crate) active_turn_started_at: Option<u64>,
    pub(crate) active_scheduled_loop: Option<String>,
    pub(crate) compaction_pending: bool,
    pub(crate) pending_callback: Option<PendingCallback>,
    pub(crate) resolved_callbacks: BTreeMap<String, ResolvedCallback>,
    pub(crate) callback_rejection: Option<String>,
    pub(crate) shell_operation: Option<ShellOperation>,
    pub(crate) teleport_operation: Option<String>,
    pub(crate) vibe_code: Arc<crate::vibe_code::VibeCodeController>,
    pub(crate) connectors: crate::connector_catalog::SessionConnectors,
    pub(crate) context: Vec<String>,
    pub(crate) steering: Vec<String>,
    pub(crate) snapshot: Option<ProjectionSnapshot>,
    pub(crate) attachments: u32,
    pub(crate) resource_generation: u64,
    pub(crate) aliases: BTreeSet<String>,
    pub(crate) created_at: u64,
    pub(crate) updated_at: u64,
    pub(crate) latest_turn: Option<PublicTurn>,
    pub(crate) turns: Vec<PublicTurn>,
    pub(crate) bumped_at: Option<u64>,
    pub(crate) active_model_alias: Option<String>,
    pub(crate) displayed_workdir: Option<String>,
    pub(crate) pinned_model: Option<String>,
    pub(crate) agent_summary: Option<Value>,
    pub(crate) event_watermark: u64,
    pub(crate) stats: SessionStats,
    pub(crate) context_window: u64,
    pub(crate) pricing: (f64, f64, Option<f64>),
    pub(crate) preview_pending: bool,
    pub(crate) turn_queue: super::turn_queue::TurnQueue,
    pub(crate) compaction: CompactionSettings,
    pub(crate) policy: PermissionStore,
    pub(crate) tools: ToolRegistry,
    pub(crate) scratchpad: Option<Arc<Scratchpad>>,
    pub(crate) hooks: crate::session_hooks::SessionHooks,
    pub(crate) system_prompt: Option<ComposedPrompt>,
    pub(crate) persisted: Option<HydratedSession>,
    pub(crate) review: Option<Arc<ReviewManager>>,
    pub(crate) created_worktree: Option<PreparedWorktree>,
    pub(crate) auto_title: bool,
    pub(crate) title_cadence: vibe_core::session_title::TitleCadence,
    pub(crate) title_in_flight: bool,
    pub(crate) trust_taken_by_move: Option<std::path::PathBuf>,
}

impl SessionRuntime {
    pub(crate) fn release_workspace(&mut self) {
        for source in [
            vibe_core::tools::ToolSource::BuiltIn,
            vibe_core::tools::ToolSource::Mcp,
            vibe_core::tools::ToolSource::Connector,
        ] {
            let _ = self.tools.retract_source(source);
        }
        self.review = None;
    }

    pub(crate) fn new(
        id: String,
        working_directory: String,
        intent: SessionIntent,
        policy: PermissionStore,
        tools: ToolRegistry,
        review: Option<Arc<ReviewManager>>,
        created_at: u64,
    ) -> Self {
        Self {
            id,
            working_directory,
            intent,
            status: SessionStatus::Idle,
            active_turn: None,
            active_turn_started_at: None,
            active_scheduled_loop: None,
            compaction_pending: false,
            pending_callback: None,
            resolved_callbacks: BTreeMap::new(),
            callback_rejection: None,
            shell_operation: None,
            teleport_operation: None,
            vibe_code: super::vibe_code_host::new_controller(),
            connectors: Default::default(),
            context: Vec::new(),
            steering: Vec::new(),
            snapshot: None,
            agent_summary: None,
            attachments: 1,
            resource_generation: 1,
            aliases: BTreeSet::new(),
            created_at,
            updated_at: created_at,
            latest_turn: None,
            turns: Vec::new(),
            bumped_at: None,
            active_model_alias: None,
            displayed_workdir: None,
            pinned_model: None,
            event_watermark: 0,
            stats: SessionStats::default(),
            context_window: 0,
            pricing: (0.0, 0.0, None),
            preview_pending: false,
            turn_queue: super::turn_queue::TurnQueue::default(),
            compaction: CompactionSettings::default(),
            policy,
            tools,
            scratchpad: None,
            hooks: crate::session_hooks::SessionHooks::default(),
            system_prompt: None,
            persisted: None,
            review,
            created_worktree: None,
            auto_title: false,
            title_cadence: vibe_core::session_title::TitleCadence::default(),
            title_in_flight: false,
            trust_taken_by_move: None,
        }
    }
}

impl SessionRuntime {
    pub(crate) fn record_turn(&mut self, turn: PublicTurn) {
        match self.turns.iter_mut().find(|known| known.id == turn.id) {
            Some(known) => known.clone_from(&turn),
            None => self.turns.push(turn.clone()),
        }
        self.latest_turn = Some(turn);
    }

    pub(crate) fn rebind_turns(&mut self, session_id: &str) {
        for turn in self.turns.iter_mut().chain(self.latest_turn.as_mut()) {
            session_id.clone_into(&mut turn.session_id);
        }
    }

    pub(crate) fn projection(&mut self) -> &mut ProjectionSnapshot {
        let session_id = &self.id;
        self.snapshot
            .get_or_insert_with(|| empty_projection(session_id, None, LifecycleState::Completed))
    }

    pub(crate) fn restart_fresh(&mut self, now: u64) {
        self.created_at = now;
        self.updated_at = now;
        self.bumped_at = None;
        self.event_watermark = 0;
        self.stats = SessionStats::default();
        self.turns.clear();
        self.latest_turn = None;
        self.status = SessionStatus::Idle;
    }

    pub(crate) fn replace_idle(&mut self, history: Vec<PublicHistoryEntry>) {
        let session_id = self.id.clone();
        let snapshot = self.projection();
        snapshot.session_id = session_id;
        snapshot.turn_id = None;
        snapshot.lifecycle = LifecycleState::Idle;
        snapshot.history = history;
        self.turns.clear();
        self.latest_turn = None;
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SessionStats {
    pub(crate) steps: u64,
    pending_step: bool,
    pending_user_step: bool,
    pub(crate) injected_turn: bool,
    pub(crate) session_prompt_tokens: u64,
    pub(crate) session_completion_tokens: u64,
    pub(crate) session_cached_tokens: u64,
    pub(crate) context_tokens: u64,
    pub(crate) published_context_tokens: u64,
    pub(crate) last_turn_prompt_tokens: u64,
    pub(crate) last_turn_completion_tokens: u64,
    pub(crate) last_turn_cached_tokens: u64,
    pub(crate) last_turn_duration_ms: u64,
    pub(crate) tokens_per_second: f64,
    round_trip_started_at: u64,
    pub(crate) tool_calls: ToolCallTally,
    pub(crate) deferred_tool_calls: ToolCallTally,
}

impl SessionStats {
    pub(crate) fn observe(&mut self, input_tokens: u64, output_tokens: u64, cached_tokens: u64) {
        self.count_user_message();
        if self.pending_step {
            self.steps = self.steps.saturating_add(1);
        }
        self.pending_step = true;
        let now = now_millis();
        self.last_turn_prompt_tokens = input_tokens.saturating_sub(self.session_prompt_tokens);
        self.last_turn_completion_tokens =
            output_tokens.saturating_sub(self.session_completion_tokens);
        self.last_turn_cached_tokens = cached_tokens.saturating_sub(self.session_cached_tokens);
        self.session_cached_tokens = cached_tokens;
        self.last_turn_duration_ms = now.saturating_sub(self.round_trip_started_at).max(1);
        self.round_trip_started_at = now;
        self.session_prompt_tokens = input_tokens;
        self.session_completion_tokens = output_tokens;
        self.context_tokens = self
            .last_turn_prompt_tokens
            .saturating_add(self.last_turn_completion_tokens);
        let seconds = as_f64(self.last_turn_duration_ms) / 1_000.0;
        if seconds > 0.0 && self.last_turn_completion_tokens > 0 {
            self.tokens_per_second = as_f64(self.last_turn_completion_tokens) / seconds;
        }
    }

    pub(crate) fn begin_turn(&mut self) {
        self.pending_user_step = !std::mem::take(&mut self.injected_turn);
        self.round_trip_started_at = now_millis();
    }

    fn count_user_message(&mut self) {
        if std::mem::take(&mut self.pending_user_step) {
            self.steps = self.steps.saturating_add(1);
        }
    }

    pub(crate) fn finish_turn(&mut self, interrupted: bool) {
        self.count_user_message();
        if interrupted {
            self.pending_step = false;
        }
        if self.pending_step {
            self.steps = self.steps.saturating_add(1);
            self.pending_step = false;
        }
    }

    pub(crate) fn restored(hydrated: &vibe_core::storage::HydratedSession) -> Self {
        if hydrated.metadata.statistics.is_empty() {
            return Self::default();
        }
        let stored = |key: &str| hydrated.metadata.statistics.get(key);
        let count = |key: &str| stored(key).and_then(Value::as_u64).unwrap_or_default();
        let real = |key: &str| stored(key).and_then(Value::as_f64).unwrap_or_default();
        let steps = hydrated
            .messages
            .iter()
            .filter(|message| {
                matches!(
                    message,
                    vibe_core::events::ModelMessage::User {
                        injected: false,
                        ..
                    } | vibe_core::events::ModelMessage::Assistant { .. }
                )
            })
            .count();
        let duration_ms = (real("last_turn_duration") * 1_000.0).round();
        Self {
            steps: u64::try_from(steps).unwrap_or(u64::MAX),
            session_prompt_tokens: count("session_prompt_tokens"),
            session_completion_tokens: count("session_completion_tokens"),
            session_cached_tokens: count("session_cached_tokens"),
            context_tokens: count("context_tokens"),
            last_turn_prompt_tokens: count("last_turn_prompt_tokens"),
            last_turn_completion_tokens: count("last_turn_completion_tokens"),
            last_turn_cached_tokens: count("last_turn_cached_tokens"),
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            last_turn_duration_ms: if duration_ms.is_finite() && duration_ms > 0.0 {
                duration_ms as u64
            } else {
                0
            },
            tokens_per_second: real("tokens_per_second"),
            tool_calls: ToolCallTally {
                agreed: count("tool_calls_agreed"),
                rejected: count("tool_calls_rejected"),
                hook_denied: count("tool_calls_hook_denied"),
                failed: count("tool_calls_failed"),
                succeeded: count("tool_calls_succeeded"),
            },
            ..Self::default()
        }
    }

    pub(crate) fn count_deferred_tool_calls(&mut self) {
        self.tool_calls = self
            .tool_calls
            .plus(std::mem::take(&mut self.deferred_tool_calls));
    }

    pub(crate) fn abandon_turn(&mut self) {
        self.count_user_message();
        self.pending_step = false;
    }
}

pub(crate) fn public_stats(session: Option<&SessionRuntime>) -> Value {
    let owned;
    let stats = match session {
        Some(session) => &session.stats,
        None => {
            owned = SessionStats::default();
            &owned
        }
    };
    json!(AgentStatsSnapshot {
        steps: stats.steps,
        session_prompt_tokens: stats.session_prompt_tokens,
        session_completion_tokens: stats.session_completion_tokens,
        session_cached_tokens: stats.session_cached_tokens,
        tool_calls_agreed: stats.tool_calls.agreed,
        tool_calls_rejected: stats.tool_calls.rejected,
        tool_calls_failed: stats.tool_calls.failed,
        tool_calls_succeeded: stats.tool_calls.succeeded,
        context_tokens: stats.context_tokens,
        last_turn_prompt_tokens: stats.last_turn_prompt_tokens,
        last_turn_completion_tokens: stats.last_turn_completion_tokens,
        last_turn_cached_tokens: stats.last_turn_cached_tokens,
        last_turn_duration: as_f64(stats.last_turn_duration_ms) / 1_000.0,
        tokens_per_second: stats.tokens_per_second,
        ..AgentStatsSnapshot::default()
    })
}

pub(crate) fn priced(mut stats: Value, (input, output, cached): (f64, f64, Option<f64>)) -> Value {
    if let Some(fields) = stats.as_object_mut() {
        fields.insert("inputPricePerMillion".to_owned(), json!(input));
        fields.insert("outputPricePerMillion".to_owned(), json!(output));
        fields.insert("cachedInputPricePerMillion".to_owned(), json!(cached));
    }
    stats
}

pub(crate) fn as_f64(value: u64) -> f64 {
    u32::try_from(value).map_or(f64::from(u32::MAX), f64::from)
}

pub(crate) fn server_error_frame(message: &str) -> Vec<u8> {
    encode_notification(
        "error",
        result_map([(
            "error",
            json!({"message": redact(message), "code": null, "details": null}),
        )]),
    )
}

pub(crate) fn stats_updated_frame(session: &mut SessionRuntime) -> Vec<u8> {
    session.stats.published_context_tokens = session.stats.context_tokens;
    let stats = priced(public_stats(Some(session)), session.pricing);
    let context_window = session.context_window;
    let event_id = next_event_id(session);
    encode_notification(
        "session/statsUpdated",
        result_map([
            ("eventId", json!(event_id)),
            ("sessionId", json!(session.id)),
            ("stats", stats),
            ("contextWindow", json!(context_window)),
            ("emittedAt", json!(now_millis())),
        ]),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PendingCallback {
    pub(crate) id: String,
    pub(crate) kind: EngineCallbackKind,
    pub(crate) entry: PublicHistoryEntry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedCallback {
    pub(crate) kind: EngineCallbackKind,
    pub(crate) output: Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallbackRoute {
    pub(crate) session_id: String,
    pub(crate) turn_id: String,
    pub(crate) callback_id: String,
    pub(crate) answered: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionView {
    pub id: String,
    pub working_directory: String,
    pub intent: SessionIntent,
    pub compaction: CompactionSettings,
    pub status: SessionStatus,
    pub active_turn: Option<String>,
    pub pending_callback: Option<String>,
    pub context: Vec<String>,
    pub steering: Vec<String>,
    pub snapshot: Option<ProjectionSnapshot>,
    pub attachments: u32,
}

impl From<&SessionRuntime> for SessionView {
    fn from(session: &SessionRuntime) -> Self {
        Self {
            id: session.id.clone(),
            working_directory: session.working_directory.clone(),
            intent: session.intent.clone(),
            compaction: session.compaction.clone(),
            status: session.status,
            active_turn: session.active_turn.clone(),
            pending_callback: session
                .pending_callback
                .as_ref()
                .map(|callback| callback.id.clone()),
            context: session.context.clone(),
            steering: session.steering.clone(),
            snapshot: session.snapshot.clone(),
            attachments: session.attachments,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct ComposedPrompt {
    pub(crate) scope: crate::workspace::SessionPromptScope,
    pub(crate) settings: toml::Table,
    pub(crate) text: String,
}
