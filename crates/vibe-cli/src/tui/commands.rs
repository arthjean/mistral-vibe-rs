use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommandId {
    Help,
    Config,
    Model,
    Skills,
    Thinking,
    Reload,
    Clear,
    Copy,
    PasteImage,
    Log,
    LogLevel,
    Debug,
    Compact,
    Exit,
    Status,
    Whoami,
    Teleport,
    RemoteProject,
    ProxySetup,
    Resume,
    Rename,
    Mcp,
    Plugins,
    ReloadPlugins,
    Todo,
    Voice,
    InstallLean,
    UninstallLean,
    Rewind,
    Branch,
    Retry,
    Loop,
    DataRetention,
    Theme,
}

impl CommandId {
    pub const ALL: &'static [Self] = &[
        Self::Help,
        Self::Config,
        Self::Model,
        Self::Skills,
        Self::Thinking,
        Self::Reload,
        Self::Clear,
        Self::Copy,
        Self::PasteImage,
        Self::Log,
        Self::LogLevel,
        Self::Debug,
        Self::Compact,
        Self::Exit,
        Self::Status,
        Self::Whoami,
        Self::Teleport,
        Self::RemoteProject,
        Self::ProxySetup,
        Self::Resume,
        Self::Rename,
        Self::Mcp,
        Self::Plugins,
        Self::ReloadPlugins,
        Self::Todo,
        Self::Voice,
        Self::InstallLean,
        Self::UninstallLean,
        Self::Rewind,
        Self::Branch,
        Self::Retry,
        Self::Loop,
        Self::DataRetention,
        Self::Theme,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandGate {
    Always,
    ClipboardImage,
    RegistrySkills,
    ExperimentalHarness,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandContext {
    pub registry_skills_enabled: bool,
    pub experimental_harness: bool,
    pub clipboard_image_supported: bool,
    excluded: BTreeSet<String>,
}

impl Default for CommandContext {
    fn default() -> Self {
        Self::new(false, false)
    }
}

const fn clipboard_image_supported_by_platform() -> bool {
    cfg!(target_os = "macos")
}

impl CommandContext {
    #[must_use]
    pub fn new(registry_skills_enabled: bool, experimental_harness: bool) -> Self {
        Self {
            registry_skills_enabled,
            experimental_harness,
            clipboard_image_supported: clipboard_image_supported_by_platform(),
            excluded: BTreeSet::new(),
        }
    }

    #[must_use]
    pub fn with_excluded<'a>(mut self, excluded: impl IntoIterator<Item = &'a str>) -> Self {
        self.excluded = excluded.into_iter().map(str::to_owned).collect();
        self
    }

    #[must_use]
    pub fn with_clipboard_image_supported(mut self, supported: bool) -> Self {
        self.clipboard_image_supported = supported;
        self
    }

    #[must_use]
    pub fn is_available(&self, id: CommandId) -> bool {
        definition(id).is_some_and(|command| command_available_in(command, self))
    }

    #[must_use]
    pub fn forwards_to_model(&self, id: CommandId) -> bool {
        id == CommandId::Loop && self.experimental_harness
    }

    #[must_use]
    pub fn description(&self, command: &CommandDefinition) -> &'static str {
        if self.forwards_to_model(command.id) {
            UNIFIED_LOOP_DESCRIPTION
        } else {
            command.description
        }
    }
}

const UNIFIED_LOOP_DESCRIPTION: &str =
    "Schedule a recurring prompt in natural language: `/loop [schedule] [prompt]`";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandDefinition {
    pub id: CommandId,
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub description: &'static str,
    pub side_channel: bool,
    pub exits: bool,
    pub gate: CommandGate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedCommand<'a> {
    pub id: CommandId,
    pub alias: &'a str,
    pub arguments: &'a str,
}

pub const COMMANDS: &[CommandDefinition] = &[
    command(CommandId::Help, "help", &["/help"], "Show help message").side_channel(),
    command(
        CommandId::Config,
        "config",
        &["/config"],
        "Edit config settings",
    ),
    command(
        CommandId::Model,
        "model",
        &["/model"],
        "Select active model",
    ),
    command(
        CommandId::Skills,
        "skills",
        &["/skills"],
        "Browse, import, and manage skills",
    )
    .gated(CommandGate::RegistrySkills),
    command(
        CommandId::Thinking,
        "thinking",
        &["/thinking"],
        "Select thinking level",
    ),
    command(
        CommandId::Reload,
        "reload",
        &["/reload"],
        "Read config, agent instructions and skills from disk once more",
    ),
    command(
        CommandId::Clear,
        "clear",
        &["/clear", "/new"],
        "Open a fresh conversation, optionally seeded with your prompt.",
    ),
    command(
        CommandId::Copy,
        "copy",
        &["/copy"],
        "Put the agent's final reply on the clipboard",
    )
    .side_channel(),
    command(
        CommandId::PasteImage,
        "paste-image",
        &["/paste-image"],
        "Put the image the OS clipboard holds into the prompt",
    )
    .side_channel()
    .gated(CommandGate::ClipboardImage),
    command(
        CommandId::Log,
        "log",
        &["/log"],
        "Print where the interaction log is stored",
    )
    .side_channel(),
    command(
        CommandId::LogLevel,
        "log-level",
        &["/log-level"],
        "Set the log level for this session, or save it in your config.toml.",
    ),
    command(
        CommandId::Debug,
        "debug",
        &["/debug"],
        "Toggle debug console",
    )
    .side_channel(),
    command(
        CommandId::Compact,
        "compact",
        &["/compact"],
        "Shrink the history into a summary; any instructions you pass along will then steer what it says",
    ),
    command(
        CommandId::Exit,
        "exit",
        &["/exit", "exit", "quit", ":q", ":quit"],
        "Exit the application",
    )
    .side_channel()
    .exits(),
    command(
        CommandId::Status,
        "status",
        &["/status"],
        "Show agent statistics plus the model and provider in use",
    )
    .side_channel(),
    command(
        CommandId::Whoami,
        "whoami",
        &["/whoami"],
        "Show the signed-in Mistral user, workspace and the plan",
    )
    .side_channel(),
    command(
        CommandId::Teleport,
        "teleport",
        &["/teleport"],
        "Teleport session to Vibe Code Web",
    ),
    command(
        CommandId::RemoteProject,
        "remote-project",
        &["/remote-project"],
        "Pick which Vibe Code Web project this repository uses",
    ),
    command(
        CommandId::ProxySetup,
        "proxy-setup",
        &["/proxy-setup"],
        "Set up the proxy and SSL certificate options",
    ),
    command(
        CommandId::Resume,
        "resume",
        &["/resume", "/continue"],
        "Browse, resume, or delete saved sessions",
    ),
    command(
        CommandId::Rename,
        "rename",
        &["/rename"],
        "Rename the current session",
    )
    .side_channel(),
    command(
        CommandId::Mcp,
        "mcp",
        &["/mcp", "/connectors"],
        "Show the MCP servers and connectors, or a server's tools when given its name; subcommands: status, login <alias>, logout <alias>, add <url> [--transport http|streamable-http]",
    ),
    command(
        CommandId::Plugins,
        "plugins",
        &["/plugins"],
        "List each plugin that runs in this session",
    )
    .gated(CommandGate::ExperimentalHarness),
    command(
        CommandId::ReloadPlugins,
        "reload-plugins",
        &["/reload-plugins"],
        "Pin this session's plugins again and say what changed",
    )
    .gated(CommandGate::ExperimentalHarness),
    command(
        CommandId::Todo,
        "todo",
        &["/todo"],
        "Show the current todo list",
    )
    .gated(CommandGate::ExperimentalHarness),
    command(
        CommandId::Voice,
        "voice",
        &["/voice"],
        "Configure voice settings",
    ),
    command(
        CommandId::InstallLean,
        "leanstall",
        &["/leanstall"],
        "Install the Lean 4 agent (leanstral)",
    ),
    command(
        CommandId::UninstallLean,
        "unleanstall",
        &["/unleanstall"],
        "Uninstall the Lean 4 agent",
    ),
    command(
        CommandId::Rewind,
        "rewind",
        &["/rewind"],
        "Go back to an earlier message (or hit Esc twice)",
    ),
    command(
        CommandId::Branch,
        "branch",
        &["/branch"],
        "Copy this conversation into a new resumable session and keep the current one as it is now. Reopen the copy with `vibe --resume <id>`.",
    ),
    command(
        CommandId::Retry,
        "retry",
        &["/retry"],
        "Continue an interrupted model response; optionally pass additional instructions",
    ),
    command(
        CommandId::Loop,
        "loop",
        &["/loop"],
        "Schedule a recurring prompt. Use `/loop <interval> <prompt>`, `/loop list`, or `/loop cancel <id|all>`",
    ),
    command(
        CommandId::DataRetention,
        "data-retention",
        &["/data-retention"],
        "Show data retention information",
    )
    .side_channel(),
    command(CommandId::Theme, "theme", &["/theme"], "Select theme"),
];

const fn command(
    id: CommandId,
    name: &'static str,
    aliases: &'static [&'static str],
    description: &'static str,
) -> CommandDefinition {
    CommandDefinition {
        id,
        name,
        aliases,
        description,
        side_channel: false,
        exits: false,
        gate: CommandGate::Always,
    }
}

impl CommandDefinition {
    const fn side_channel(mut self) -> Self {
        self.side_channel = true;
        self
    }

    const fn exits(mut self) -> Self {
        self.exits = true;
        self
    }

    const fn gated(mut self, gate: CommandGate) -> Self {
        self.gate = gate;
        self
    }
}

#[must_use]
pub fn definition(id: CommandId) -> Option<&'static CommandDefinition> {
    COMMANDS.iter().find(|command| command.id == id)
}

#[must_use]
pub fn parse_command(input: &str) -> Option<ParsedCommand<'_>> {
    parse_command_in(input, &CommandContext::default())
}

#[must_use]
pub fn parse_command_in<'a>(input: &'a str, context: &CommandContext) -> Option<ParsedCommand<'a>> {
    let trimmed = input.trim();
    let split = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
    let alias = &trimmed[..split];
    let arguments = trimmed[split..].trim();
    if !alias.starts_with('/') && !arguments.is_empty() {
        return None;
    }
    let lowered = alias.to_lowercase();
    COMMANDS
        .iter()
        .filter(|command| command_available_in(command, context))
        .find_map(|command| {
            command
                .aliases
                .contains(&lowered.as_str())
                .then_some(ParsedCommand {
                    id: command.id,
                    alias,
                    arguments,
                })
        })
}

#[must_use]
pub fn command_name(id: CommandId) -> &'static str {
    definition(id).map_or("", |command| command.name)
}

#[must_use]
pub fn command_echo(input: &str, id: CommandId) -> String {
    let trimmed = input.trim();
    trimmed
        .strip_prefix('/')
        .map_or_else(|| command_name(id).to_owned(), str::to_owned)
}

pub fn command_aliases() -> impl Iterator<Item = &'static str> {
    command_aliases_in(&CommandContext::default())
}

pub fn command_aliases_in(context: &CommandContext) -> impl Iterator<Item = &'static str> + use<> {
    let mut aliases = COMMANDS
        .iter()
        .filter(|command| command_available_in(command, context))
        .flat_map(|command| command.aliases.iter().copied())
        .filter(|alias| alias.starts_with('/'))
        .collect::<Vec<_>>();
    aliases.sort_unstable();
    aliases.into_iter()
}

#[must_use]
pub fn command_description(alias: &str, context: &CommandContext) -> &'static str {
    COMMANDS
        .iter()
        .find(|command| command.aliases.contains(&alias))
        .map_or("", |command| context.description(command))
}

#[must_use]
pub fn command_available_in(command: &CommandDefinition, context: &CommandContext) -> bool {
    if context.excluded.contains(command.name) {
        return false;
    }
    match command.gate {
        CommandGate::Always => true,
        CommandGate::ClipboardImage => context.clipboard_image_supported,
        CommandGate::RegistrySkills => context.registry_skills_enabled,
        CommandGate::ExperimentalHarness => context.experimental_harness,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_ids_and_definitions_agree() {
        for id in CommandId::ALL {
            assert!(
                COMMANDS.iter().any(|command| command.id == *id),
                "{id:?} has no alias, so its handlers are unreachable"
            );
        }
        for command in COMMANDS {
            assert!(
                CommandId::ALL.contains(&command.id),
                "{:?} is missing from CommandId::ALL",
                command.id
            );
        }
        assert_eq!(CommandId::ALL.len(), COMMANDS.len());
    }
}
