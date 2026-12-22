use std::path::Path;

use super::chat_input::ChatInputState;
use super::commands::{CommandContext, CommandId, definition, parse_command_in};
use super::composer::apply_effects as apply_composer_effects;
use super::prompt::{PromptContext, enqueue_prompt, is_user_skill, start_prompt};
use super::remote_project_workflow::handle_teleport_command;
use super::shell::start_shell;
use super::state::TuiState;
use super::{CliError, InteractiveRuntime};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Submission {
    Command { side_channel: bool },
    Teleport(String),
    Skill,
    Shell(String),
    EmptyShell,
    Prompt,
}

#[must_use]
pub(super) fn classify(
    value: &str,
    context: &CommandContext,
    runtime: Option<&InteractiveRuntime>,
) -> Submission {
    if let Some(target) = value.strip_prefix('&')
        && context.is_available(CommandId::Teleport)
    {
        return Submission::Teleport(target.to_owned());
    }
    if let Some(parsed) = parse_command_in(value, context) {
        if context.forwards_to_model(parsed.id) {
            return Submission::Prompt;
        }
        return Submission::Command {
            side_channel: definition(parsed.id).is_some_and(|command| command.side_channel),
        };
    }
    if value.starts_with('/') && is_user_skill(runtime, value) {
        return Submission::Skill;
    }
    match value.strip_prefix('!') {
        Some("") => Submission::EmptyShell,
        Some(command) => Submission::Shell(command.to_owned()),
        None => Submission::Prompt,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Occupancy {
    pub turn: bool,
    pub shell: bool,
    pub paused: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    SlashCommand,
    Shell,
    Teleport,
    ShellRunning,
    SideChannelBusy,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hint {
    Busy,
    Paused,
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Route {
    Command,
    Teleport(String),
    Skill,
    Shell(String),
    Prompt,
    EmptyShell { restore: bool },
    Queue { skill: bool, resume: bool },
    Refuse { reason: Refusal, hint: Hint },
}

#[must_use]
pub(super) fn route(
    submission: Submission,
    occupancy: Occupancy,
    side_channel_free: bool,
) -> Route {
    let busy = occupancy.turn || occupancy.shell;
    if !occupancy.paused && !busy {
        return match submission {
            Submission::Command { .. } => Route::Command,
            Submission::Teleport(target) => Route::Teleport(target),
            Submission::Skill => Route::Skill,
            Submission::Shell(command) => Route::Shell(command),
            Submission::EmptyShell => Route::EmptyShell { restore: false },
            Submission::Prompt => Route::Prompt,
        };
    }
    if let Submission::Command { side_channel: true } = submission {
        return if side_channel_free {
            Route::Command
        } else {
            Route::Refuse {
                reason: Refusal::SideChannelBusy,
                hint: Hint::None,
            }
        };
    }
    let hint = if occupancy.paused {
        Hint::Paused
    } else {
        Hint::Busy
    };
    let refuse = |reason| Route::Refuse { reason, hint };
    if occupancy.shell {
        return refuse(Refusal::ShellRunning);
    }
    match submission {
        Submission::Command { .. } => refuse(Refusal::SlashCommand),
        Submission::Teleport(_) => refuse(Refusal::Teleport),
        Submission::Shell(_) => refuse(Refusal::Shell),
        Submission::EmptyShell => Route::EmptyShell { restore: true },
        Submission::Skill => Route::Queue {
            skill: true,
            resume: occupancy.paused,
        },
        Submission::Prompt => Route::Queue {
            skill: false,
            resume: occupancy.paused,
        },
    }
}

#[must_use]
pub(super) fn refusal_message(reason: Refusal, hint: Hint) -> String {
    let subject = match reason {
        Refusal::SlashCommand => "Slash commands cannot be queued",
        Refusal::Shell => "Shell commands cannot be queued",
        Refusal::Teleport => "Teleport cannot be queued",
        Refusal::ShellRunning => "Nothing can be queued while a shell command runs",
        Refusal::SideChannelBusy => {
            return "Another slash command is still running; try again once it finishes".to_owned();
        }
    };
    let remedy = match hint {
        Hint::Paused => "clear the paused queue or remove this input first",
        Hint::Busy | Hint::None => "let the running job finish first",
    };
    format!("{subject}: {remedy}")
}

pub(super) const EMPTY_SHELL_ERROR: &str = "No command provided after '!'";

pub(super) fn restore_draft(
    input: &mut ChatInputState,
    text: impl Into<String>,
    working_directory: &Path,
    state: &mut TuiState,
) {
    input.replace_text(text);
    let effects = input.refresh_after_adapter_mutation();
    apply_composer_effects(input, effects, working_directory, state);
}

pub(super) async fn execute(
    submitted: String,
    route: Route,
    mut context: PromptContext<'_>,
    input: &mut ChatInputState,
) -> Result<(), CliError> {
    let working_directory = context.working_directory;
    match route {
        Route::Command => {}
        Route::Refuse { reason, hint } => {
            context.state.push_diagnostic(refusal_message(reason, hint));
            restore_draft(input, submitted, working_directory, context.state);
        }
        Route::EmptyShell { restore } => {
            context.state.push_diagnostic(EMPTY_SHELL_ERROR);
            if restore {
                restore_draft(input, submitted, working_directory, context.state);
            }
        }
        Route::Teleport(target) => {
            if let Some(runtime) = context.runtime.as_mut() {
                handle_teleport_command(Some(&target), runtime, context.state);
            }
        }
        Route::Shell(_) => {
            if !start_shell(&submitted, context.runtime, context.state) {
                restore_draft(input, submitted, working_directory, context.state);
            }
        }
        Route::Queue { skill, resume } => {
            let draft = context.clipboard_images.draft(working_directory, submitted);
            if enqueue_prompt(working_directory, &draft, context.runtime, context.state).await? {
                let label = if skill { "Skill" } else { "Input" };
                let pending = context.state.prompt_queue.len();
                context
                    .state
                    .push_diagnostic(format!("{label} queued ({pending} pending)"));
                if resume {
                    context.state.prompt_queue.resume();
                }
            } else {
                restore_draft(input, draft.into_text(), working_directory, context.state);
            }
        }
        Route::Skill | Route::Prompt => {
            let draft = context.clipboard_images.draft(working_directory, submitted);
            if !start_prompt(context.reborrow(), &draft).await? {
                restore_draft(input, draft.into_text(), working_directory, context.state);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "submission_tests.rs"]
mod submission_tests;
