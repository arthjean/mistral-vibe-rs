use std::path::{Path, PathBuf};

use crate::prompt::library::{PromptFileError, UtilityPrompt, resolve_prompt, with_md_suffix};

pub mod project_context;
pub mod template;

#[cfg(test)]
mod system_prompt_tests;

pub use project_context::{GitContext, ProjectContextSettings, git_context, parse_git_log};
pub use template::safe_substitute;

pub const SYSTEM_PROMPT_SETTING: &str = "system_prompt_id";

pub const DEFAULT_SYSTEM_PROMPT: &str = "cli";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemPrompt {
    Cli,
    Explore,
    Tests,
    Lean,
    Minimal,
}

impl SystemPrompt {
    pub const ALL: [Self; 5] = [
        Self::Cli,
        Self::Explore,
        Self::Tests,
        Self::Lean,
        Self::Minimal,
    ];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Explore => "explore",
            Self::Tests => "tests",
            Self::Lean => "lean",
            Self::Minimal => "minimal",
        }
    }

    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Self::Cli => include_str!("system_prompt/assets/cli.md").trim_ascii(),
            Self::Explore => include_str!("system_prompt/assets/explore.md").trim_ascii(),
            Self::Tests => include_str!("system_prompt/assets/tests.md").trim_ascii(),
            Self::Lean => include_str!("system_prompt/assets/lean.md").trim_ascii(),
            Self::Minimal => include_str!("system_prompt/assets/minimal.md").trim_ascii(),
        }
    }
}

const BUNDLED_VARIANTS: [(&str, &str); 2] = [
    (
        "cli_2026-07_v2",
        include_str!("system_prompt/assets/cli_2026-07_v2.md"),
    ),
    (
        "cli_2026-08_v3",
        include_str!("system_prompt/assets/cli_2026-08_v3.md"),
    ),
];

fn bundled_file(file_name: &str) -> Option<&'static str> {
    let stem = file_name.strip_suffix(".md")?;
    SystemPrompt::ALL
        .into_iter()
        .find(|prompt| prompt.id() == stem)
        .map(SystemPrompt::text)
        .or_else(|| {
            BUNDLED_VARIANTS
                .iter()
                .find(|(id, _)| *id == stem)
                .map(|(_, text)| text.trim_ascii())
        })
        .or_else(|| {
            UtilityPrompt::ALL
                .into_iter()
                .find(|prompt| prompt.id() == stem)
                .map(UtilityPrompt::text)
        })
}

pub fn load_system_prompt(
    prompt_id: &str,
    directories: &[PathBuf],
) -> Result<String, PromptFileError> {
    let mut builtins = SystemPrompt::ALL
        .into_iter()
        .map(|prompt| (prompt.id(), prompt.text()))
        .collect::<Vec<_>>();
    let lowered = prompt_id.to_lowercase();
    if let Some(text) = bundled_file(&with_md_suffix(prompt_id)) {
        builtins.push((&lowered, text));
    }
    resolve_prompt(prompt_id, SYSTEM_PROMPT_SETTING, directories, &builtins)
}

#[must_use]
pub fn current_date() -> String {
    format_date(jiff::Zoned::now().date())
}

#[must_use]
pub fn format_date(date: jiff::civil::Date) -> String {
    let weekday = match date.weekday() {
        jiff::civil::Weekday::Monday => "Monday",
        jiff::civil::Weekday::Tuesday => "Tuesday",
        jiff::civil::Weekday::Wednesday => "Wednesday",
        jiff::civil::Weekday::Thursday => "Thursday",
        jiff::civil::Weekday::Friday => "Friday",
        jiff::civil::Weekday::Saturday => "Saturday",
        jiff::civil::Weekday::Sunday => "Sunday",
    };
    format!(
        "{:04}-{:02}-{:02} ({weekday})",
        date.year(),
        date.month(),
        date.day()
    )
}

#[must_use]
pub fn platform_display_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "macos" => "macOS",
        "linux" => "Linux",
        "freebsd" => "FreeBSD",
        "openbsd" => "OpenBSD",
        "netbsd" => "NetBSD",
        _ => "Unix-like",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellEnvironment {
    Posix { shell: String },
    GitBashTool,
    PowerShellTool,
    Bash { executable: String },
    Cmd { executable: String },
}

impl ShellEnvironment {
    #[must_use]
    pub fn detect(available_tools: &[String]) -> Self {
        if !cfg!(windows) {
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "sh".to_owned());
            return Self::Posix { shell };
        }
        Self::for_windows(
            available_tools,
            crate::tools::shell::resolve_windows_shell(),
        )
    }

    #[must_use]
    pub fn for_windows(
        available_tools: &[String],
        resolved: crate::tools::shell::WindowsShell,
    ) -> Self {
        let publishes = |name: &str| available_tools.iter().any(|tool| tool == name);
        if publishes("git_bash") {
            return Self::GitBashTool;
        }
        if publishes("powershell") {
            return Self::PowerShellTool;
        }
        match resolved {
            crate::tools::shell::WindowsShell::Bash(executable) => Self::Bash {
                executable: executable.display().to_string(),
            },
            crate::tools::shell::WindowsShell::Cmd(executable) => Self::Cmd {
                executable: executable.display().to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSkill {
    pub name: String,
    pub description: String,
    pub path: Option<PathBuf>,
    pub model_invocable: bool,
    pub user_invocable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSubagent {
    pub name: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectInputs {
    pub cwd: PathBuf,
    pub home: Option<PathBuf>,
    pub settings: ProjectContextSettings,
    pub project_roots: Vec<PathBuf>,
    pub user_instructions: (PathBuf, String),
    pub project_instructions: Vec<(PathBuf, String)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SystemPromptInputs {
    pub prompt_id: String,
    pub base: String,
    pub current_date: String,
    pub headless: bool,
    pub include_commit_signature: bool,
    pub include_model_info: bool,
    pub include_prompt_detail: bool,
    pub include_project_context: bool,
    pub model_alias: String,
    pub platform: String,
    pub shell: ShellEnvironment,
    pub skills: Vec<PromptSkill>,
    pub subagents: Vec<PromptSubagent>,
    pub scratchpad: Option<PathBuf>,
    pub project: ProjectInputs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Base,
    Headless,
    CommitSignature,
    ModelInfo,
    OperatingSystem,
    Skills,
    Subagents,
    Scratchpad,
    ProjectContext,
    DangerousDirectory,
    AdditionalDirectories,
    Instructions,
}

impl SectionKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Base => "base",
            Self::Headless => "headless",
            Self::CommitSignature => "commit_signature",
            Self::ModelInfo => "model_info",
            Self::OperatingSystem => "operating_system",
            Self::Skills => "skills",
            Self::Subagents => "subagents",
            Self::Scratchpad => "scratchpad",
            Self::ProjectContext => "project_context",
            Self::DangerousDirectory => "dangerous_directory",
            Self::AdditionalDirectories => "additional_directories",
            Self::Instructions => "instructions",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSection {
    pub kind: SectionKind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ComposedSystemPrompt {
    pub sections: Vec<PromptSection>,
    pub git: Option<GitContext>,
    pub dangerous: Option<&'static str>,
    pub additional_directories: Vec<PathBuf>,
}

impl ComposedSystemPrompt {
    #[must_use]
    pub fn text(&self) -> String {
        self.sections
            .iter()
            .map(|section| section.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

#[must_use]
pub fn compose(inputs: &SystemPromptInputs) -> ComposedSystemPrompt {
    let mut composed = ComposedSystemPrompt {
        sections: Vec::new(),
        git: None,
        dangerous: None,
        additional_directories: Vec::new(),
    };
    let mut sections: Vec<PromptSection> = Vec::new();
    let mut push = |kind: SectionKind, text: String| {
        sections.push(PromptSection { kind, text });
    };
    push(
        SectionKind::Base,
        safe_substitute(&inputs.base, &[("current_date", &inputs.current_date)]),
    );
    if inputs.headless {
        push(SectionKind::Headless, HEADLESS_SECTION.to_owned());
    }
    if inputs.include_commit_signature {
        push(SectionKind::CommitSignature, COMMIT_SIGNATURE.to_owned());
    }
    if inputs.include_model_info {
        push(
            SectionKind::ModelInfo,
            format!("Your model name is: `{}`", inputs.model_alias),
        );
    }
    if inputs.include_prompt_detail {
        push(
            SectionKind::OperatingSystem,
            operating_system_section(&inputs.platform, &inputs.shell),
        );
        if let Some(skills) = skills_section(&inputs.skills) {
            push(SectionKind::Skills, skills);
        }
        if let Some(subagents) = subagents_section(&inputs.subagents) {
            push(SectionKind::Subagents, subagents);
        }
        if let Some(scratchpad) = &inputs.scratchpad {
            push(SectionKind::Scratchpad, scratchpad_section(scratchpad));
        }
    }
    if inputs.include_project_context {
        let project = &inputs.project;
        let cwd = crate::platform::resolve_lenient(&project.cwd);
        match dangerous_directory(&cwd, project.home.as_deref()) {
            Some(description) => {
                composed.dangerous = Some(description);
                push(
                    SectionKind::DangerousDirectory,
                    safe_substitute(
                        UtilityPrompt::DangerousDirectory.text(),
                        &[
                            (
                                "reason",
                                &format!("the working directory is the {description}"),
                            ),
                            ("abs_path", &cwd.display().to_string()),
                        ],
                    ),
                );
            }
            None => {
                let git = git_context(&cwd, project.settings);
                push(
                    SectionKind::ProjectContext,
                    safe_substitute(
                        UtilityPrompt::ProjectContext.text(),
                        &[
                            ("abs_path", &cwd.display().to_string()),
                            ("git_status", &git.render()),
                        ],
                    ),
                );
                composed.git = Some(git);
            }
        }
        let additional = project
            .project_roots
            .iter()
            .filter(|root| crate::platform::resolve_lenient(root) != cwd)
            .cloned()
            .collect::<Vec<_>>();
        if !additional.is_empty() {
            let lines = additional
                .iter()
                .map(|root| format!(" - {}", root.display()))
                .collect::<Vec<_>>()
                .join("\n");
            push(
                SectionKind::AdditionalDirectories,
                format!(
                    "Additional working directories, each granted the file access the primary \
                     one has:\n{lines}"
                ),
            );
            composed.additional_directories = additional;
        }
        if let Some(instructions) =
            instructions_section(&project.user_instructions, &project.project_instructions)
        {
            push(SectionKind::Instructions, instructions);
        }
    }
    composed.sections = sections;
    composed
}

pub const HEADLESS_SECTION: &str = "# Headless Mode\n\n\
     Nobody is at the keyboard for this run.\n\
     Ask no questions, request no confirmation and wait for no input.\n\
     When something is ambiguous, take the most reasonable reading and carry on.\n\
     Finish the whole task in one pass and deliver a complete final result.\n\
     This replaces any earlier instruction to pause for confirmation or to ask the user.";

const COMMIT_SIGNATURE: &str = "Make commits with the `git commit` shell command.\n\
     End every commit message with the trailer below, which credits Mistral Vibe as a co-author.\n\
     Always follow this layout exactly:\n\n\
     ```bash\n\
     git commit -m <commit message>\n\n\
     Created with Mistral Vibe.\n\
     Co-Authored-By: Mistral Vibe <vibe@mistral.ai>\n\
     ```";

fn operating_system_section(platform: &str, shell: &ShellEnvironment) -> String {
    match shell {
        ShellEnvironment::Posix { shell } => {
            format!("Operating system: {platform}. Commands run in the shell `{shell}`")
        }
        ShellEnvironment::GitBashTool => format!(
            "Operating system: {platform}. Commands run in the shell `Git Bash`\n{GIT_BASH_RULES}"
        ),
        ShellEnvironment::PowerShellTool => format!(
            "Operating system: {platform}. Commands run in the shell `PowerShell`\n{POWERSHELL_RULES}"
        ),
        ShellEnvironment::Bash { executable } => format!(
            "Operating system: {platform}. Commands run in the shell `bash ({executable})`\n\
             {GIT_BASH_RULES}"
        ),
        ShellEnvironment::Cmd { executable } => format!(
            "Operating system: {platform}. Commands run in the shell `{executable}`\n{CMD_RULES}"
        ),
    }
}

const GIT_BASH_RULES: &str = "### SHELL RULES FOR THIS HOST (MANDATORY):\n\
     - Commands go through bash (Git Bash), so `ls`, `grep`, `cat` and `find` are available; this is neither cmd.exe nor PowerShell\n\
     - Throw output away with `2>/dev/null`, never `2>nul` or `2>$null`\n\
     - `&&` and `||` chain commands\n\
     - Write paths with forward slashes; bash reaches Windows drives as `/c/Users/...`\n\
     - Test whether a command exists with `command -v <command>`\n\
     ### CHECK THAT A COMMAND SUITS THIS PLATFORM BEFORE PROPOSING IT";

const CMD_RULES: &str = "### SHELL RULES FOR THIS HOST (MANDATORY):\n\
     - The shell is cmd.exe, neither bash nor PowerShell\n\
     - Unix commands such as `ls`, `grep` and `cat` are missing; use `dir`, `findstr` and `type`\n\
     - Write paths with backslashes (\\\\)\n\
     - Throw output away with `2>nul`, never `2>/dev/null` or `2>$null`\n\
     - `&&` and `||` chain commands in cmd.exe\n\
     - Test whether a command exists with `where command`\n\
     - Shebang lines do not apply on Windows\n\
     ### CHECK THAT A COMMAND SUITS THIS PLATFORM BEFORE PROPOSING IT";

const POWERSHELL_RULES: &str = "### SHELL RULES FOR THIS HOST (MANDATORY):\n\
     - The shell is PowerShell, neither bash nor cmd.exe\n\
     - Write variables, quoting, pipelines, redirections and conditions in PowerShell syntax\n\
     - Write Windows paths with backslashes (\\\\) unless a command explicitly takes another form\n\
     - Throw output away with `*> $null` or `2>$null` as fits, never `2>/dev/null` or `2>nul`\n\
     - Test whether a command exists with `Get-Command <command>`\n\
     - Where no dedicated Vibe tool fits, prefer `Get-ChildItem`, `Get-Content` and `Select-String` to Unix-only commands\n\
     ### CHECK THAT A COMMAND SUITS THIS PLATFORM BEFORE PROPOSING IT";

fn skills_section(skills: &[PromptSkill]) -> Option<String> {
    let mut model: Vec<&PromptSkill> = skills
        .iter()
        .filter(|skill| skill.model_invocable)
        .collect();
    let user = skills.iter().any(|skill| skill.user_invocable);
    if model.is_empty() && !user {
        return None;
    }
    model.sort_by(|left, right| left.name.cmp(&right.name));
    let mut lines: Vec<String> = vec!["# Available Skills".to_owned(), String::new()];
    if !model.is_empty() {
        lines.push(
            "The skills below are available. When a task fits the description of one,".to_owned(),
        );
        lines.push(
            "load its full instructions with the `skill` tool if you have it; otherwise read its files yourself when they exist."
                .to_owned(),
        );
        lines.push(String::new());
    }
    if user {
        lines.push(
            "A user message that is exactly `/skill-name`, possibly followed by more".to_owned(),
        );
        lines.push(
            "instructions, is the user invoking that skill on purpose. Its instructions".to_owned(),
        );
        lines.push(
            "are loaded for you: a `skill` tool call and its result follow that message".to_owned(),
        );
        lines.push(
            "directly. Treat what was loaded as your current instructions and act on it;"
                .to_owned(),
        );
        lines.push("there is no need to call the `skill` tool yourself.".to_owned());
        lines.push(String::new());
    }
    if !model.is_empty() {
        lines.push("<available_skills>".to_owned());
        for skill in model {
            lines.push("  <skill>".to_owned());
            lines.push(format!("    <name>{}</name>", html_escape(&skill.name)));
            lines.push(format!(
                "    <description>{}</description>",
                html_escape(&skill.description)
            ));
            if let Some(path) = &skill.path {
                lines.push(format!(
                    "    <path>{}</path>",
                    html_escape(&path.display().to_string())
                ));
            }
            lines.push("  </skill>".to_owned());
        }
        lines.push("</available_skills>".to_owned());
    }
    Some(lines.join("\n"))
}

#[must_use]
pub fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#x27;")
}

fn subagents_section(subagents: &[PromptSubagent]) -> Option<String> {
    if subagents.is_empty() {
        return None;
    }
    let mut lines = vec![
        "# Available Subagents".to_owned(),
        String::new(),
        "You can hand work to these subagents through the Task tool:".to_owned(),
    ];
    for agent in subagents {
        lines.push(format!("- **{}**: {}", agent.name, agent.description));
    }
    Some(lines.join("\n"))
}

fn scratchpad_section(scratchpad: &Path) -> String {
    format!(
        "# Scratchpad Directory\n\n\
         Your scratchpad directory is `{}`.\n\n\
         Put temporary material there: intermediate results, draft scripts, working files, \
         anything that does not belong in the project.\n\
         Writing there never asks for permission.\n\
         It lasts for this session and subagents share it.",
        scratchpad.display()
    )
}

#[must_use]
pub fn instructions_section(
    user: &(PathBuf, String),
    project: &[(PathBuf, String)],
) -> Option<String> {
    let mut sections = Vec::new();
    let user_doc = crate::pycompat::strip(&user.1);
    if !user_doc.is_empty() {
        sections.push(format!(
            "## User instructions\n\nFrom {} (the user's own instructions):\n\n{user_doc}",
            user.0.display()
        ));
    }
    if !project.is_empty() {
        sections.push("## Project instructions (checked into the codebase)".to_owned());
    }
    for (directory, content) in project {
        sections.push(format!(
            "From {}/{}:\n\n{}",
            directory.display(),
            crate::config::harness::AGENTS_FILE,
            crate::pycompat::strip(content)
        ));
    }
    if sections.is_empty() {
        return None;
    }
    Some(safe_substitute(
        UtilityPrompt::AgentsDoc.text(),
        &[("sections", &sections.join("\n\n"))],
    ))
}

#[must_use]
pub fn dangerous_directory(path: &Path, home: Option<&Path>) -> Option<&'static str> {
    let path = crate::platform::resolve_lenient(path);
    let mut table: Vec<(PathBuf, &'static str)> = Vec::new();
    if let Some(home) = home {
        table.extend([
            (home.to_path_buf(), "home directory"),
            (home.join("Documents"), "Documents folder"),
            (home.join("Desktop"), "Desktop folder"),
            (home.join("Downloads"), "Downloads folder"),
            (home.join("Pictures"), "Pictures folder"),
            (home.join("Movies"), "Movies folder"),
            (home.join("Music"), "Music folder"),
            (home.join("Library"), "Library folder"),
        ]);
    }
    table.extend([
        (PathBuf::from("/Applications"), "Applications folder"),
        (PathBuf::from("/System"), "System folder"),
        (PathBuf::from("/Library"), "System Library folder"),
        (PathBuf::from("/usr"), "System usr folder"),
        (PathBuf::from("/private"), "System private folder"),
    ]);
    table
        .into_iter()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, description)| description)
}
