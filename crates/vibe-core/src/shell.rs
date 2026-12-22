use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::platform::{Platform, PolicyPath};
use crate::policy::{PermissionContext, PermissionMode, PermissionRequirement, PermissionScope};
use crate::tools::config::ShellCommandConfig;

mod command_policy;
mod extract;
mod guardrails;
mod lexer;
mod operands;
mod repository;
mod windows;

#[cfg(test)]
mod shell_parity_tests;
#[cfg(test)]
mod shell_tests;

use command_policy::has_option_guardrails;
pub use extract::{REDIRECT_MARKER, extract_commands};
use extract::{TextAnalysis, analyze_text};
use guardrails::{
    GuardrailDialect, expand_guardrail_commands, guardrail_requirements, host_basename,
    host_word_split,
};
use lexer::{WordSplit, split_tokens, whitespace_words};
use operands::{
    collect_outside_paths, expand_home, normalize_operand, operand_platform, retain_ungranted,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellFlavor {
    Posix,
    GitBash,
    Cmd,
    PowerShell,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellConfig {
    pub flavor: ShellFlavor,
    pub executable: PathBuf,
    pub arguments: Vec<String>,
}

impl ShellConfig {
    #[must_use]
    pub fn default_for(platform: Platform) -> Self {
        match platform {
            Platform::Posix => Self {
                flavor: ShellFlavor::Posix,
                executable: PathBuf::from("/bin/sh"),
                arguments: vec!["-lc".to_owned()],
            },
            Platform::GitBash => Self {
                flavor: ShellFlavor::GitBash,
                executable: PathBuf::from("bash.exe"),
                arguments: vec!["-lc".to_owned()],
            },
            Platform::Windows => Self {
                flavor: ShellFlavor::PowerShell,
                executable: PathBuf::from("powershell.exe"),
                arguments: vec![
                    "-NoLogo".to_owned(),
                    "-NoProfile".to_owned(),
                    "-Command".to_owned(),
                ],
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellPolicyContext {
    pub platform: Platform,
    pub working_directory: PolicyPath,
    pub roots: Vec<PolicyPath>,
    pub scratchpad: Option<PathBuf>,
    pub resolver: ShellResolver,
    pub context_requirements: Vec<PermissionRequirement>,
    pub environment: Vec<(String, String)>,
    pub unpositioned_cwd: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellResolver {
    #[default]
    Legacy,
    Managed,
}

impl ShellPolicyContext {
    #[must_use]
    pub fn new(platform: Platform, working_directory: PolicyPath) -> Self {
        Self {
            platform,
            roots: vec![working_directory.clone()],
            working_directory,
            scratchpad: None,
            resolver: ShellResolver::Legacy,
            context_requirements: Vec::new(),
            environment: Vec::new(),
            unpositioned_cwd: None,
        }
    }

    #[must_use]
    pub fn with_environment(mut self, environment: Vec<(String, String)>) -> Self {
        self.environment = environment;
        self
    }

    #[must_use]
    pub fn managed(
        mut self,
        flavor: ShellFlavor,
        cwd: Option<&str>,
        context_requirements: Vec<PermissionRequirement>,
    ) -> Self {
        if let Some(raw) = cwd.map(str::trim).filter(|raw| !raw.is_empty()) {
            let expanded = expand_home(raw);
            match normalize_operand(operand_platform(flavor), &self, &expanded) {
                Ok(directory) => self.working_directory = directory,
                Err(_) => self.unpositioned_cwd = Some(expanded),
            }
        }
        self.resolver = ShellResolver::Managed;
        self.context_requirements = context_requirements;
        self
    }

    #[must_use]
    pub fn with_scratchpad(mut self, scratchpad: Option<PathBuf>) -> Self {
        self.scratchpad = scratchpad;
        self
    }

    #[must_use]
    pub fn with_roots(mut self, roots: impl IntoIterator<Item = PolicyPath>) -> Self {
        for root in roots {
            if !self.roots.contains(&root) {
                self.roots.push(root);
            }
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommandLists {
    pub permission: PermissionMode,
    pub allowlist: Vec<String>,
    pub denylist: Vec<String>,
    pub denylist_standalone: Vec<String>,
    pub sensitive_patterns: Vec<String>,
}

impl Default for ShellCommandLists {
    fn default() -> Self {
        Self {
            permission: PermissionMode::Ask,
            allowlist: Vec::new(),
            denylist: Vec::new(),
            denylist_standalone: Vec::new(),
            sensitive_patterns: Vec::new(),
        }
    }
}

impl ShellCommandLists {
    #[must_use]
    pub fn from_config(config: &ShellCommandConfig) -> Self {
        Self {
            permission: config.shared.permission,
            allowlist: config.shared.allowlist.clone(),
            denylist: config.shared.denylist.clone(),
            denylist_standalone: config.denylist_standalone.clone(),
            sensitive_patterns: config.shared.sensitive_patterns.clone(),
        }
    }

    fn matches(pattern: &str, segment: &str) -> bool {
        segment == pattern || segment.starts_with(&format!("{pattern} "))
    }

    fn denied(&self, segment: &str) -> Option<&str> {
        self.denylist
            .iter()
            .find(|pattern| Self::matches(pattern, segment))
            .map(String::as_str)
    }

    fn denied_by_basename(&self, segment: &str) -> Option<&str> {
        let words = whitespace_words(segment);
        let normalized = words.split_first().map(|(program, rest)| {
            std::iter::once(host_basename(program))
                .chain(rest.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" ")
        });
        self.denylist
            .iter()
            .find(|pattern| {
                Self::matches(pattern, segment)
                    || normalized
                        .as_deref()
                        .is_some_and(|normalized| Self::matches(pattern, normalized))
            })
            .map(String::as_str)
    }

    fn denied_standalone(&self, segment: &str) -> Option<&str> {
        let mut words = segment.split_whitespace();
        let first = words.next()?;
        if words.next().is_some() {
            return None;
        }
        let basename = host_basename(first);
        self.denylist_standalone
            .iter()
            .find(|entry| entry.as_str() == first || entry.as_str() == basename)
            .map(String::as_str)
    }

    pub fn sensitive(&self, segment: &str) -> Option<&str> {
        let first = segment.split_whitespace().next()?;
        self.sensitive_patterns
            .iter()
            .find(|entry| entry.as_str() == first)
            .map(String::as_str)
    }

    fn allowed(&self, segment: &str) -> Option<&str> {
        self.allowlist
            .iter()
            .find(|pattern| Self::matches(pattern, segment))
            .map(String::as_str)
    }
}

#[must_use]
pub fn override_requirements(
    shell: Option<&str>,
    environment: &[String],
) -> Vec<PermissionRequirement> {
    let mut requirements = Vec::new();
    if let Some(shell) = shell.filter(|shell| !shell.is_empty()) {
        let pattern = format!("shell override: {shell}");
        requirements.push(PermissionRequirement {
            scope: PermissionScope::CommandPattern,
            invocation_pattern: pattern.clone(),
            session_pattern: pattern,
            label: format!("custom shell ({shell})"),
            literal: false,
            path_scope_root: None,
        });
    }
    if !environment.is_empty() {
        let mut names = environment.to_vec();
        names.sort();
        let names = names.join(", ");
        requirements.push(PermissionRequirement {
            scope: PermissionScope::CommandPattern,
            invocation_pattern: format!("env override: {names}"),
            session_pattern: "env override *".to_owned(),
            label: format!("custom environment ({names})"),
            literal: false,
            path_scope_root: None,
        });
    }
    requirements
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellCommandNode {
    pub program: String,
    pub arguments: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellAnalysis {
    pub mode: PermissionMode,
    pub rationale: Vec<String>,
    pub commands: Vec<ShellCommandNode>,
    pub path_operands: Vec<String>,
    #[serde(default)]
    pub requirements: Vec<PermissionRequirement>,
}

const FIND_EXECUTION_PREDICATES: [&str; 10] = [
    "-delete",
    "-exec",
    "-execdir",
    "-files0-from",
    "-fls",
    "-fprint",
    "-fprint0",
    "-fprintf",
    "-ok",
    "-okdir",
];

pub fn analyze_shell(
    flavor: ShellFlavor,
    command: &str,
    context: &ShellPolicyContext,
    lists: &ShellCommandLists,
) -> ShellAnalysis {
    match flavor {
        ShellFlavor::Posix | ShellFlavor::GitBash => analyze_posix(flavor, command, context, lists),
        ShellFlavor::Cmd => deferred(
            lists,
            vec!["a Windows command shell resolves no policy of its own".to_owned()],
            Vec::new(),
            Vec::new(),
        ),
        ShellFlavor::PowerShell => windows::analyze_powershell(command, context, lists),
    }
}

fn deferred(
    lists: &ShellCommandLists,
    rationale: Vec<String>,
    commands: Vec<ShellCommandNode>,
    path_operands: Vec<String>,
) -> ShellAnalysis {
    ShellAnalysis {
        mode: lists.permission,
        rationale,
        commands,
        path_operands,
        requirements: Vec::new(),
    }
}

fn analyze_posix(
    flavor: ShellFlavor,
    command: &str,
    context: &ShellPolicyContext,
    lists: &ShellCommandLists,
) -> ShellAnalysis {
    let managed = context.resolver == ShellResolver::Managed;
    let text = analyze_text(command);
    let parts = &text.parts;
    if parts.is_empty() && !text.requires_approval() {
        return deferred(
            lists,
            vec!["no command was extracted; the configured permission applies".to_owned()],
            Vec::new(),
            Vec::new(),
        );
    }
    let commands = parts
        .iter()
        .map(|part| command_node(part))
        .collect::<Vec<_>>();

    let dialect = if managed {
        GuardrailDialect::Managed
    } else {
        GuardrailDialect::Legacy
    };
    let guardrails = match guardrail_requirements(parts, context, lists, dialect) {
        Ok(guardrails) => guardrails,
        Err(reason) => return refusal(reason),
    };

    let (mut outside, operands) = collect_outside_paths(flavor, parts, context);
    retain_ungranted(&mut outside, lists);

    let mut rationale = text
        .reasons
        .iter()
        .map(|reason| format!("the text holds {reason}"))
        .collect::<Vec<_>>();
    let sensitive = parts.iter().any(|part| lists.sensitive(part).is_some());
    let unconditional = !sensitive
        && !(managed && !context.context_requirements.is_empty())
        && (lists.permission == PermissionMode::Always
            || (parts.iter().all(|part| lists.allowed(part).is_some()) && outside.is_empty()));
    if unconditional && guardrails.is_empty() && !text.requires_approval() {
        rationale.push("every command is allowed and stays inside the workspace".to_owned());
        return ShellAnalysis {
            mode: PermissionMode::Always,
            rationale,
            commands,
            path_operands: operands,
            requirements: Vec::new(),
        };
    }

    let (scoped, include_allowlisted) = if text.invalidates_scope {
        (&[][..], false)
    } else {
        (parts.as_slice(), text.requires_approval())
    };
    let mut requirements = command_requirements(
        scoped,
        &outside,
        include_allowlisted,
        |part| lists.sensitive(part),
        |part| lists.allowed(part).is_some(),
        &mut rationale,
    );
    for guardrail in &guardrails {
        rationale.push(format!(
            "`{}` carries an option or a repository setting that needs approval",
            guardrail.label
        ));
    }
    requirements.extend(guardrails);
    if needs_exact_command_scope(&text, &requirements) {
        rationale.push("only the text as written can be approved".to_owned());
        requirements.push(PermissionRequirement {
            label: text.approval_label(),
            ..PermissionRequirement::exact_command(command)
        });
    }
    if managed {
        requirements.extend(context.context_requirements.iter().cloned());
    }
    if requirements.is_empty() {
        return deferred(lists, rationale, commands, operands);
    }
    ShellAnalysis {
        mode: PermissionMode::Ask,
        rationale,
        commands,
        path_operands: operands,
        requirements,
    }
}

const PAGER_SESSION_COMMANDS: [&str; 3] = ["git", "less", "more"];

#[must_use]
pub fn session_runs_pager(flavor: ShellFlavor, command: &str) -> bool {
    let mode = match flavor {
        ShellFlavor::Posix => WordSplit::Posix,
        ShellFlavor::GitBash => WordSplit::LiteralBackslash,
        ShellFlavor::Cmd | ShellFlavor::PowerShell => {
            return windows::runs_pager(command, &PAGER_SESSION_COMMANDS);
        }
    };
    let parts = expand_guardrail_commands(&analyze_text(command).parts, host_word_split());
    parts.iter().any(|part| {
        split_tokens(part, mode).first().is_some_and(|program| {
            let name = host_basename(program).to_lowercase();
            let name = name.strip_suffix(".exe").unwrap_or(&name);
            PAGER_SESSION_COMMANDS.contains(&name)
        })
    })
}

#[must_use]
pub fn pager_input_permission(
    flavor: ShellFlavor,
    session_id: &str,
    command: Option<&str>,
) -> PermissionContext {
    if command.is_some_and(|command| !session_runs_pager(flavor, command)) {
        return PermissionContext::deferred();
    }
    let label = format!("input to pager session {session_id}");
    PermissionContext::asking(vec![PermissionRequirement {
        scope: PermissionScope::CommandPattern,
        invocation_pattern: label.clone(),
        session_pattern: label.clone(),
        label,
        literal: false,
        path_scope_root: None,
    }])
}

fn needs_exact_command_scope(text: &TextAnalysis, requirements: &[PermissionRequirement]) -> bool {
    text.invalidates_scope
        || (text.requires_approval()
            && !requirements
                .iter()
                .any(|requirement| requirement.scope == PermissionScope::CommandPattern))
}

fn command_requirements<'lists>(
    parts: &[String],
    outside: &[String],
    include_allowlisted: bool,
    sensitive_pattern: impl Fn(&str) -> Option<&'lists str>,
    allowed: impl Fn(&str) -> bool,
    rationale: &mut Vec<String>,
) -> Vec<PermissionRequirement> {
    let mut requirements = Vec::new();
    let mut seen_session = BTreeSet::new();
    for part in parts {
        let tokens = whitespace_words(part);
        if tokens.is_empty() {
            continue;
        }
        let sensitive = sensitive_pattern(part);
        if sensitive.is_none() && !include_allowlisted && allowed(part) {
            continue;
        }
        if let Some(pattern) = sensitive {
            rationale.push(format!(
                "`{part}` matches the sensitive pattern `{pattern}`"
            ));
            requirements.push(PermissionRequirement::exact_command(part));
            continue;
        }
        let requirement = command_session_requirement(part, &tokens);
        if seen_session.insert(requirement.session_pattern.clone()) {
            requirements.push(requirement);
        }
    }
    for path in outside {
        rationale.push(format!("`{path}` is outside the workspace roots"));
        requirements.push(PermissionRequirement::outside_path(Path::new(path)));
    }
    requirements
}

fn command_session_requirement(part: &str, tokens: &[String]) -> PermissionRequirement {
    if has_option_guardrails(tokens) {
        let literal = tokens.join(" ");
        return PermissionRequirement {
            invocation_pattern: part.to_owned(),
            ..PermissionRequirement::exact_command(&literal)
        };
    }
    PermissionRequirement::command(part)
}

fn refusal(reason: String) -> ShellAnalysis {
    ShellAnalysis {
        mode: PermissionMode::Never,
        rationale: vec![reason],
        commands: Vec::new(),
        path_operands: Vec::new(),
        requirements: Vec::new(),
    }
}

fn command_node(segment: &str) -> ShellCommandNode {
    let mut words = segment.split(' ').filter(|word| !word.is_empty());
    let program = words.next().unwrap_or_default().to_owned();
    ShellCommandNode {
        program,
        arguments: words.map(ToOwned::to_owned).collect(),
    }
}
