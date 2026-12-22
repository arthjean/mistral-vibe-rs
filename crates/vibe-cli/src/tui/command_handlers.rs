use std::collections::BTreeMap;

use vibe_core::storage::short_session_id;
use vibe_core::telemetry::TelemetryRecord;
use vibe_core::telemetry::records::TelemetryCommandKind;
use vibe_core::workspace::WARNING_TAG;

use super::commands::{CommandContext, CommandId, ParsedCommand, command_echo, command_name};
use super::help;
use super::interaction::IntegrationKind;
use super::plugins::{self, PluginCatalog, PluginsPort, ReloadOutcome};

pub(super) mod log_level;
pub(super) mod loops;
pub(super) mod mcp;
mod mcp_arguments;
pub(super) mod status;

pub(in crate::tui) use mcp_arguments::AddArguments as McpAddArguments;

#[cfg(test)]
#[path = "command_handlers/command_handlers_tests.rs"]
mod command_handlers_tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Panel {
    Config,
    Model,
    Skills,
    Thinking,
    LogLevel,
    DebugConsole,
    RemoteProjects,
    ProxySetup,
    Sessions,
    Mcp,
    ConnectorAuth,
    Voice,
    Rewind,
    Theme,
    Todos,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NotifySeverity {
    Information,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Effect {
    Echo(String),
    Message(String),
    Error(String),
    Warning(String),
    Status {
        text: String,
        ok: bool,
    },
    Notify {
        severity: NotifySeverity,
        text: String,
    },
    Panel {
        panel: Panel,
        initial: Option<String>,
    },
    ClosePanel,
    RemoveEcho,
    ResetTranscript,
    Submit {
        text: String,
        injected: bool,
    },
    ClipboardImage,
    Exit,
    Teleport {
        target: String,
        echo: bool,
    },
    SessionsLoaded(usize),
    Title(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Reloaded {
    pub stripped_images: u64,
    pub model_display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SessionLog {
    pub enabled: bool,
    pub persisted: bool,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(super) struct Stats {
    pub steps: u64,
    pub session_prompt_tokens: u64,
    pub session_cached_tokens: u64,
    pub session_completion_tokens: u64,
    pub session_total_llm_tokens: u64,
    pub last_turn_total_tokens: u64,
    pub last_turn_cached_tokens: u64,
    pub session_cost: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct ProviderAuth {
    pub model_display_name: String,
    pub provider_name: String,
    pub api_base: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct Identity {
    pub name: Option<String>,
    pub email: Option<String>,
    pub workspace: Option<String>,
    pub organization: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct McpState {
    pub sources: Vec<(String, IntegrationKind)>,
    pub connector_error: Option<String>,
    pub statuses: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(super) struct McpLogin {
    pub urls: Vec<String>,
    pub completed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct ScheduledLoop {
    pub id: String,
    pub prompt: String,
    pub interval_seconds: u64,
    pub next_fire_at: f64,
}

#[allow(async_fn_in_trait)]
pub(super) trait CommandBackend {
    fn emit(&mut self, effect: Effect);
    fn report(&mut self, record: TelemetryRecord);
    fn session_id(&self) -> String;
    fn turn_active(&self) -> bool;
    fn session_log(&self) -> SessionLog;
    async fn reload(&mut self) -> Result<Reloaded, String>;
    async fn clear_history(&mut self) -> Result<(), String>;
    fn last_assistant_message(&self) -> Option<String>;
    fn copy_text(&mut self, text: &str) -> bool;
    fn history_is_empty(&self) -> bool;
    async fn compact(&mut self, instructions: &str) -> Result<(), String>;
    fn stats(&mut self) -> Stats;
    fn experimental_harness(&self) -> bool;
    async fn provider_auth(&mut self) -> Result<ProviderAuth, String>;
    async fn identity(&mut self) -> Result<Option<Identity>, String>;
    async fn account_plan(&mut self) -> Result<Option<String>, String>;
    async fn open_projects(&mut self) -> Result<(), String>;
    async fn saved_sessions(&mut self) -> usize;
    async fn rename(&mut self, title: &str) -> Result<String, String>;
    async fn mcp_state(&mut self) -> McpState;
    async fn mcp_login(&mut self, alias: &str) -> Result<McpLogin, String>;
    async fn mcp_logout(&mut self, alias: &str) -> Result<(), String>;
    async fn mcp_add(&mut self, arguments: &McpAddArguments) -> Result<(String, bool), String>;
    fn open_url(&mut self, url: &str);
    fn has_todos(&self) -> bool;
    async fn agent_names(&mut self) -> Vec<String>;
    async fn set_agent_installed(&mut self, name: &str, installed: bool) -> Result<(), String>;
    async fn fork(&mut self) -> Result<String, String>;
    fn retry_offered(&self) -> bool;
    fn now(&self) -> f64;
    async fn loops_list(&mut self) -> Result<Vec<ScheduledLoop>, String>;
    async fn loops_create(&mut self, interval: &str, prompt: &str)
    -> Result<ScheduledLoop, String>;
    async fn loops_delete(&mut self, id: &str) -> Result<ScheduledLoop, String>;
    async fn loops_clear(&mut self) -> Result<u64, String>;
    fn plugin_catalog(&mut self) -> Result<Option<PluginCatalog>, String>;
    fn reload_plugins(&mut self) -> Result<(), String>;
    fn open_plugins(&mut self, catalog: PluginCatalog);
}

struct BackendPlugins<'a, B>(&'a mut B);

impl<B: CommandBackend> PluginsPort for BackendPlugins<'_, B> {
    fn read_catalog(&mut self) -> Result<Option<PluginCatalog>, String> {
        self.0.plugin_catalog()
    }

    fn reload(&mut self) -> Result<(), String> {
        self.0.reload_plugins()
    }
}

fn show_plugins<B: CommandBackend>(backend: &mut B) {
    match backend.plugin_catalog() {
        Err(error) => backend.emit(Effect::Error(error)),
        Ok(None) => backend.emit(Effect::Message(plugins::NO_PLUGINS.to_owned())),
        Ok(Some(catalog)) if catalog.is_empty() => {
            backend.emit(Effect::Message(plugins::NOTHING_INSTALLED.to_owned()));
        }
        Ok(Some(catalog)) => {
            backend.emit(Effect::Message(plugins::OPENED.to_owned()));
            backend.open_plugins(catalog);
        }
    }
}

fn reload_plugins<B: CommandBackend>(backend: &mut B) {
    let outcome = plugins::reload_plugins(&mut BackendPlugins(&mut *backend));
    backend.emit(match outcome {
        ReloadOutcome::NoPlugins => Effect::Message(plugins::NO_PLUGINS.to_owned()),
        ReloadOutcome::Failed(error) => Effect::Error(plugins::reload_failure(&error)),
        ReloadOutcome::Reloaded { report, .. } => Effect::Message(report),
    });
}

pub(super) async fn run<B: CommandBackend>(
    line: &str,
    parsed: &ParsedCommand<'_>,
    context: &CommandContext,
    backend: &mut B,
) {
    let id = parsed.id;
    backend.report(TelemetryRecord::SlashCommandUsed {
        command: command_name(id).to_owned(),
        kind: TelemetryCommandKind::Builtin,
    });
    backend.emit(Effect::Echo(command_echo(line, id)));
    let arguments = parsed.arguments;
    match id {
        CommandId::Help => backend.emit(Effect::Message(help::document(context))),
        CommandId::Config => open(backend, Panel::Config),
        CommandId::Model => open(backend, Panel::Model),
        CommandId::Skills => {
            backend.emit(Effect::Message("Skills browser opened.".to_owned()));
            open(backend, Panel::Skills);
        }
        CommandId::Thinking => open(backend, Panel::Thinking),
        CommandId::Reload => reload(backend).await,
        CommandId::Clear => clear(arguments, backend).await,
        CommandId::Copy => copy(backend),
        CommandId::PasteImage => backend.emit(Effect::ClipboardImage),
        CommandId::Log => log(backend),
        CommandId::LogLevel => open(backend, Panel::LogLevel),
        CommandId::Debug => open(backend, Panel::DebugConsole),
        CommandId::Compact => compact(arguments, backend).await,
        CommandId::Exit => backend.emit(Effect::Exit),
        CommandId::Status => status::show(backend).await,
        CommandId::Whoami => status::whoami(backend).await,
        CommandId::Teleport => backend.emit(Effect::Teleport {
            target: String::new(),
            echo: false,
        }),
        CommandId::RemoteProject => match backend.open_projects().await {
            Ok(()) => open(backend, Panel::RemoteProjects),
            Err(error) => backend.emit(Effect::Error(error)),
        },
        CommandId::ProxySetup => open(backend, Panel::ProxySetup),
        CommandId::Resume => resume(backend).await,
        CommandId::Rename => rename(arguments, backend).await,
        CommandId::Mcp => mcp::handle(arguments, backend).await,
        CommandId::Plugins => show_plugins(backend),
        CommandId::ReloadPlugins => reload_plugins(backend),
        CommandId::Todo => {
            if backend.has_todos() {
                open(backend, Panel::Todos);
            } else {
                backend.emit(Effect::Message("No todos yet.".to_owned()));
            }
        }
        CommandId::Voice => open(backend, Panel::Voice),
        CommandId::InstallLean => set_lean(backend, true).await,
        CommandId::UninstallLean => set_lean(backend, false).await,
        CommandId::Rewind => open(backend, Panel::Rewind),
        CommandId::Branch => branch(backend).await,
        CommandId::Retry => {
            if !backend.turn_active() && backend.retry_offered() {
                backend.emit(Effect::Submit {
                    text: retry_prompt(arguments),
                    injected: true,
                });
            }
        }
        CommandId::Loop => loops::handle(arguments, backend).await,
        CommandId::DataRetention => {
            backend.emit(Effect::Message(DATA_RETENTION_MESSAGE.to_owned()));
        }
        CommandId::Theme => open(backend, Panel::Theme),
    }
}

fn open<B: CommandBackend>(backend: &mut B, panel: Panel) {
    backend.emit(Effect::Panel {
        panel,
        initial: None,
    });
}

pub(super) const DATA_RETENTION_MESSAGE: &str = "\
## How Your Data Improves Mistral AI

Mistral AI works to give you the best experience it can. Conversations you hold with Mistral models through our API may be gathered to train better models and keep them current, accurate and useful.

You can change your data settings [here](https://chat.mistral.ai/work?profile_dialog=privacy)";

const RELOADED: &str = "Configuration reloaded (includes agent instructions and skills).";

async fn reload<B: CommandBackend>(backend: &mut B) {
    match backend.reload().await {
        Ok(reloaded) => {
            backend.emit(Effect::Status {
                text: RELOADED.to_owned(),
                ok: true,
            });
            if reloaded.stripped_images > 0 {
                let noun = if reloaded.stripped_images == 1 {
                    "image"
                } else {
                    "images"
                };
                backend.emit(Effect::Warning(format!(
                    "{} {noun} from earlier turns will be omitted when sending to {} (no vision \
                     support).",
                    reloaded.stripped_images, reloaded.model_display_name
                )));
            }
        }
        Err(error) => backend.emit(Effect::Status {
            text: format!("Failed to reload config: {error}"),
            ok: false,
        }),
    }
}

async fn clear<B: CommandBackend>(arguments: &str, backend: &mut B) {
    let previous = backend.session_id();
    let log = backend.session_log();
    let resumable = log.enabled && log.persisted;
    let prompt = arguments.trim();
    if let Err(error) = backend.clear_history().await {
        backend.emit(Effect::Error(format!("Failed to clear history: {error}")));
        return;
    }
    backend.emit(Effect::ResetTranscript);
    backend.emit(Effect::Echo(command_name(CommandId::Clear).to_owned()));
    let message = if resumable {
        let short = short_session_id(&previous);
        format!(
            "New conversation started.\n\nThe previous session is `{short}`; reopen it any \
             time with `vibe --resume {short}`"
        )
    } else {
        "New conversation started.".to_owned()
    };
    backend.emit(Effect::Message(message));
    if !prompt.is_empty() {
        backend.emit(Effect::Submit {
            text: prompt.to_owned(),
            injected: false,
        });
    }
}

pub(super) const NATIVE_COPY_HINT: &str = "if paste fails, hold Shift (Option in iTerm2, Fn in Terminal.app) while selecting for native \
     copy";

fn copy<B: CommandBackend>(backend: &mut B) {
    let Some(content) = backend.last_assistant_message() else {
        backend.emit(Effect::Notify {
            severity: NotifySeverity::Warning,
            text: "No agent message available to copy".to_owned(),
        });
        return;
    };
    let verified = backend.copy_text(&content);
    let success = "Last agent message copied to clipboard";
    backend.emit(Effect::Notify {
        severity: NotifySeverity::Information,
        text: if verified {
            success.to_owned()
        } else {
            format!("{success} · {NATIVE_COPY_HINT}")
        },
    });
    backend.report(TelemetryRecord::UserCopiedText {
        text_length: content.chars().count() as u64,
    });
}

fn log<B: CommandBackend>(backend: &mut B) {
    let log = backend.session_log();
    if !log.enabled {
        backend.emit(Effect::Error(
            "Session logging is disabled in configuration.".to_owned(),
        ));
    } else if !log.persisted {
        backend.emit(Effect::Error(
            "Nothing is saved for this session yet.".to_owned(),
        ));
    } else {
        backend.emit(Effect::Message(format!(
            "## Current Log Directory\n\n`{}`\n\nShare this directory to pass your \
             interaction along.",
            log.path
        )));
    }
}

async fn compact<B: CommandBackend>(arguments: &str, backend: &mut B) {
    if backend.turn_active() {
        backend.emit(Effect::Error(
            "Compaction has to wait until the agent loop finishes processing.".to_owned(),
        ));
        return;
    }
    if backend.history_is_empty() {
        backend.emit(Effect::Error(
            "No conversation history to compact yet.".to_owned(),
        ));
        return;
    }
    let status = match backend.compact(arguments.trim()).await {
        Ok(()) => Effect::Status {
            text: "Compaction completed.".to_owned(),
            ok: true,
        },
        Err(error) => Effect::Status {
            text: format!("Error: {error}"),
            ok: false,
        },
    };
    backend.emit(status);
}

async fn resume<B: CommandBackend>(backend: &mut B) {
    backend.emit(Effect::RemoveEcho);
    backend.emit(Effect::Panel {
        panel: Panel::Sessions,
        initial: None,
    });
    let count = if backend.session_log().enabled {
        backend.saved_sessions().await
    } else {
        0
    };
    if count > 0 {
        backend.emit(Effect::SessionsLoaded(count));
    } else {
        backend.emit(Effect::ClosePanel);
        backend.emit(Effect::Message(
            "No sessions found for this directory.".to_owned(),
        ));
    }
}

async fn rename<B: CommandBackend>(arguments: &str, backend: &mut B) {
    let title = arguments.trim();
    if title.is_empty() {
        backend.emit(Effect::Error("Usage: /rename <title>".to_owned()));
        return;
    }
    match backend.rename(title).await {
        Ok(renamed) => {
            backend.emit(Effect::Title(renamed.clone()));
            backend.emit(Effect::Message(format!(
                "Session renamed to \"{renamed}\"."
            )));
        }
        Err(error) => backend.emit(Effect::Error(format!("Failed to rename session: {error}"))),
    }
}

async fn set_lean<B: CommandBackend>(backend: &mut B, install: bool) {
    let present = backend
        .agent_names()
        .await
        .iter()
        .any(|name| name == "lean");
    if install && present {
        backend.emit(Effect::Message(
            "Lean agent is already installed.".to_owned(),
        ));
        return;
    }
    if !install && !present {
        backend.emit(Effect::Message("Lean agent is not installed.".to_owned()));
        return;
    }
    if let Err(error) = backend.set_agent_installed("lean", install).await {
        backend.emit(Effect::Error(error));
        return;
    }
    backend.emit(Effect::Message(
        if install {
            "Lean agent installed."
        } else {
            "Lean agent uninstalled."
        }
        .to_owned(),
    ));
}

async fn branch<B: CommandBackend>(backend: &mut B) {
    let source = backend.session_id();
    let copy = match backend.fork().await {
        Ok(copy) => copy,
        Err(error) => {
            backend.emit(Effect::Error(format!("Failed to branch session: {error}")));
            return;
        }
    };
    backend.report(TelemetryRecord::SessionBranched {
        source_session_id: source.clone(),
        new_session_id: copy.clone(),
    });
    let (short_source, short_copy) = (short_session_id(&source), short_session_id(&copy));
    backend.emit(Effect::Status {
        text: format!(
            "Branched to a new session.\nsession: {short_source} → {short_copy}\nResume the copy \
             with: vibe --resume {short_copy}"
        ),
        ok: true,
    });
}

pub(super) fn retry_prompt(additional_instructions: &str) -> String {
    let mut message = "The previous model stream stopped before it finished. Pick the response up \
                       where it broke off, without restating anything already written. If nothing \
                       was written yet, answer the pending request from the start."
        .to_owned();
    let instructions = additional_instructions.trim();
    if !instructions.is_empty() {
        message.push_str(&format!(
            "\n\nApply these further instructions from the operator while continuing:\n\
             {instructions}"
        ));
    }
    format!("<{WARNING_TAG}>{message}</{WARNING_TAG}>")
}
