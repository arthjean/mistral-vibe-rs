use std::path::Path;

use vibe_core::telemetry::TelemetryRecord;
use vibe_core::telemetry::records::{Startup, TelemetryCommandKind};

use super::Arguments;
use super::runtime::InteractiveRuntime;

pub(super) fn report_session_opened(
    runtime: &InteractiveRuntime,
    working_directory: &Path,
    arguments: &Arguments,
) {
    let census = TelemetryRecord::NewSession(crate::session_census(
        &runtime.workspace,
        working_directory,
        arguments.trust,
    ));
    report_when_ready(runtime, move || {
        vec![
            TelemetryRecord::Ready {
                init_duration_ms: crate::since_process_start_ms(),
            },
            census,
        ]
    });
}

pub(super) fn refresh_account_when_ready(
    runtime: &InteractiveRuntime,
) -> Option<tokio::sync::oneshot::Receiver<Option<String>>> {
    let handle = tokio::runtime::Handle::try_current().ok()?;
    let workspace = runtime.workspace.clone();
    let experiments = runtime.experiments.clone();
    let (sender, receiver) = tokio::sync::oneshot::channel();
    handle.spawn(async move {
        if let Some(experiments) = experiments.as_ref() {
            experiments.settle().await;
        }
        let ((account, lookup), _) =
            tokio::join!(workspace.read_account_lookup(), workspace.read_identity());
        if let Some(experiments) = experiments.as_ref() {
            experiments.apply_account(&lookup).await;
        }
        let plan = account
            .get("plan")
            .and_then(|plan| plan.get("title"))
            .and_then(serde_json::Value::as_str)
            .map(ToOwned::to_owned);
        let _ = sender.send(plan);
    });
    Some(receiver)
}

fn report_when_ready(
    runtime: &InteractiveRuntime,
    records: impl FnOnce() -> Vec<TelemetryRecord> + Send + 'static,
) {
    if let (Some(experiments), Some(telemetry)) =
        (runtime.experiments.clone(), runtime.telemetry.clone())
        && let Ok(handle) = tokio::runtime::Handle::try_current()
    {
        let session_id = runtime.session_id.clone();
        handle.spawn(async move {
            experiments.settle().await;
            for record in records() {
                let _ = telemetry.enqueue(&record, Some(&session_id));
            }
        });
        return;
    }
    for record in records() {
        runtime.report(&record);
    }
}

pub(super) fn report_startup(
    runtime: &InteractiveRuntime,
    arguments: &Arguments,
    first_frame_ms: Option<u64>,
) {
    let session_init_duration_ms = runtime.session_init_duration_ms;
    let startup = Startup {
        first_frame_duration_ms: first_frame_ms,
        agent_ready_duration_ms: None,
        session_init_duration_ms,
        has_initial_prompt: arguments
            .initial_prompt
            .as_deref()
            .is_some_and(|prompt| !prompt.is_empty()),
        teleport_on_start: arguments.teleport,
        show_resume_picker: arguments.resume.as_deref() == Some(""),
        is_resuming_session: arguments.continue_session
            || arguments.resume.as_deref().is_some_and(|id| !id.is_empty()),
        prompt_for_workspace_trust: !(arguments.trust || arguments.worktree.is_some()),
        is_cold_start: None,
        harness_selection_source: Some(
            vibe_app_server::harness::HarnessSelection::resolve(
                arguments.experimental_harness,
                arguments.legacy_harness,
            )
            .source
            .as_str()
            .to_owned(),
        ),
    };
    report_when_ready(runtime, move || {
        vec![TelemetryRecord::Startup(Startup {
            agent_ready_duration_ms: Some(crate::since_process_start_ms()),
            ..startup
        })]
    });
}

pub(super) fn report_slash_command(
    runtime: &InteractiveRuntime,
    command_line: &str,
    kind: TelemetryCommandKind,
) {
    let Some(command) = command_line.split_whitespace().next() else {
        return;
    };
    runtime.report(&TelemetryRecord::SlashCommandUsed {
        command: command.to_owned(),
        kind,
    });
}

pub(super) fn report_voice_mode_toggled(runtime: &InteractiveRuntime, enabled: bool) {
    runtime.report(&TelemetryRecord::VoiceModeToggled { enabled });
}

pub(super) fn report_copied_text(runtime: Option<&InteractiveRuntime>, copied: &str) {
    if let Some(runtime) = runtime {
        runtime.report(&TelemetryRecord::UserCopiedText {
            text_length: copied.chars().count() as u64,
        });
    }
}

pub(super) fn report_cancelled_action(
    runtime: Option<&InteractiveRuntime>,
    action: CancelledAction,
) {
    if let Some(runtime) = runtime {
        runtime.report(&TelemetryRecord::UserCancelledAction {
            action: action.label().to_owned(),
            outcome: None,
        });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CancelledAction {
    InterruptAgent,
    RejectApproval,
    CancelQuestion,
}

impl CancelledAction {
    const fn label(self) -> &'static str {
        match self {
            Self::InterruptAgent => "interrupt_agent",
            Self::RejectApproval => "reject_approval",
            Self::CancelQuestion => "cancel_question",
        }
    }
}
