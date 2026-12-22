pub mod builtins;
pub mod parser;
pub mod registry;
pub mod schema;

#[cfg(test)]
mod builtins_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod skills_parity_tests;
#[cfg(test)]
mod skills_registry_parity_tests;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{Value, json};

use crate::events::{ModelMessage, ModelToolCall};
use crate::extensions::{DiscoveryIssue, SkillDefinition};
use crate::matching::NameFilter;
use crate::tools::ToolExecutionOutput;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillSource {
    Builtin,
    Local,
    Registry,
    Plugin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScope {
    Builtin,
    Global,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryRef {
    pub skill_id: String,
    pub version: i64,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegistrySources {
    pub vibe_home: PathBuf,
    pub project_roots: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default)]
pub struct SkillDiscovery {
    pub roots: Vec<(PathBuf, SkillScope)>,
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
    pub registry: Option<RegistrySources>,
}

#[derive(Debug, Clone, Copy)]
pub struct SearchInputs<'a> {
    pub configured: &'a [String],
    pub projects: &'a [PathBuf],
    pub vibe_home: &'a Path,
    pub user_home: Option<&'a Path>,
    pub working_directory: &'a Path,
}

#[must_use]
pub fn search_paths(inputs: &SearchInputs<'_>) -> Vec<(PathBuf, SkillScope)> {
    let mut candidates = Vec::new();
    for entry in inputs.configured {
        candidates.push((
            anchor(entry, inputs.user_home, inputs.working_directory),
            SkillScope::Global,
        ));
    }
    for project in inputs.projects {
        candidates.push((project.join(".vibe").join("skills"), SkillScope::Project));
        candidates.push((project.join(".agents").join("skills"), SkillScope::Project));
    }
    candidates.push((inputs.vibe_home.join("skills"), SkillScope::Global));
    if let Some(home) = inputs.user_home {
        candidates.push((home.join(".agents").join("skills"), SkillScope::Global));
    }
    candidates.push((
        inputs.vibe_home.join("extensions").join("skills"),
        SkillScope::Global,
    ));

    let existing = candidates
        .into_iter()
        .filter(|(candidate, _)| candidate.is_dir())
        .map(|(candidate, scope)| {
            (
                crate::platform::canonicalize(&candidate).unwrap_or(candidate),
                scope,
            )
        })
        .collect::<Vec<_>>();
    let global = existing
        .iter()
        .filter(|(_, scope)| *scope == SkillScope::Global)
        .map(|(path, _)| path.clone())
        .collect::<Vec<_>>();
    let mut unique: Vec<(PathBuf, SkillScope)> = Vec::new();
    for (resolved, scope) in existing {
        if unique.iter().any(|(seen, _)| *seen == resolved) {
            continue;
        }
        let scope = if scope == SkillScope::Project && global.contains(&resolved) {
            SkillScope::Global
        } else {
            scope
        };
        unique.push((resolved, scope));
    }
    unique
}

pub(crate) fn anchor(entry: &str, home: Option<&Path>, working_directory: &Path) -> PathBuf {
    let path = Path::new(entry);
    let expanded =
        crate::platform::expand_home_against(path, home).unwrap_or_else(|| path.to_path_buf());
    if expanded.is_absolute() {
        expanded
    } else {
        working_directory.join(expanded)
    }
}

pub fn apply_filters(skills: &mut BTreeMap<String, SkillDefinition>, discovery: &SkillDiscovery) {
    if !discovery.enabled.is_empty() {
        let filter = NameFilter::new(&discovery.enabled);
        skills.retain(|name, _| filter.matches(name));
        return;
    }
    if !discovery.disabled.is_empty() {
        let filter = NameFilter::new(&discovery.disabled);
        skills.retain(|name, _| !filter.matches(name));
    }
}

#[must_use]
pub fn installed_skills(
    discovery: &SkillDiscovery,
    builtin_names: &BTreeSet<String>,
) -> (Vec<SkillDefinition>, Vec<DiscoveryIssue>) {
    let mut issues = Vec::new();
    let walked = discovery
        .roots
        .iter()
        .map(|(directory, scope)| {
            let (skills, root_issues) =
                crate::extensions::skills_in_directory(directory, *scope, builtin_names);
            issues.extend(root_issues);
            skills
        })
        .collect::<Vec<_>>();
    let mut keys: BTreeSet<(String, SkillScope, SkillSource)> = BTreeSet::new();
    let mut rows = Vec::new();
    let mut winners = BTreeSet::new();
    for skills in &walked {
        for (name, skill) in skills {
            if winners.insert(name.clone()) {
                keys.insert((name.clone(), skill.scope, skill.source));
                rows.push(skill.clone());
            }
        }
    }
    for skills in &walked {
        for (name, skill) in skills {
            if keys.insert((name.clone(), skill.scope, skill.source)) {
                rows.push(skill.clone());
            }
        }
    }
    if let Some(sources) = &discovery.registry {
        let (pinned, pin_issues) = registry::loader::pinned_skills(sources);
        issues.extend(pin_issues);
        for skill in pinned {
            if keys.insert((skill.name.clone(), skill.scope, skill.source)) {
                rows.push(skill);
            }
        }
    }
    (rows, issues)
}

#[must_use]
pub fn skill_summary(skill: &SkillDefinition) -> Value {
    json!({
        "name": skill.name,
        "description": skill.description,
        "prompt": skill.body,
        "userInvocable": skill.user_invocable,
        "source": skill.source,
        "scope": skill.scope,
        "registry": skill.registry,
        "enabled": true,
        "locked": false,
    })
}

#[must_use]
pub fn installed_marks(
    name: &str,
    source: SkillSource,
    allowed: &[String],
    disabled: &[String],
    own: &[String],
) -> (bool, bool) {
    if source == SkillSource::Plugin {
        return (true, true);
    }
    if !allowed.is_empty() {
        return (NameFilter::new(allowed).matches(name), true);
    }
    if disabled.is_empty() {
        return (true, false);
    }
    let denied = NameFilter::new(disabled).matches(name);
    let others = disabled
        .iter()
        .filter(|pattern| pattern.as_str() != name)
        .cloned()
        .collect::<Vec<_>>();
    let locked = NameFilter::new(&others).matches(name)
        || (denied && !own.iter().any(|entry| entry == name));
    (!denied, locked)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedSkillCommand {
    pub name: String,
    pub content: String,
    pub extra_instructions: Option<String>,
}

#[must_use]
pub fn parse_skill_command(
    skills: &BTreeMap<String, SkillDefinition>,
    prompt: &str,
) -> Option<ParsedSkillCommand> {
    let rest = prompt.trim().strip_prefix('/')?.trim_start();
    let first = rest.split_whitespace().next()?;
    let name = first.to_lowercase();
    let skill = skills.get(&name)?;
    if !skill.user_invocable {
        return None;
    }
    let extra = rest[first.len()..].trim_start();
    Some(ParsedSkillCommand {
        name,
        content: skill.body.clone(),
        extra_instructions: (!extra.is_empty()).then(|| extra.to_owned()),
    })
}

#[must_use]
pub fn openai_allows_implicit_invocation(skill_path: &Path) -> bool {
    openai_invocation_policy(skill_path).unwrap_or(false)
}

#[must_use]
pub fn openai_metadata_path(skill_path: &Path) -> Option<PathBuf> {
    Some(skill_path.parent()?.join("agents").join("openai.yaml"))
}

pub fn openai_invocation_policy(skill_path: &Path) -> Result<bool, String> {
    let Some(metadata) = openai_metadata_path(skill_path) else {
        return Ok(true);
    };
    if !metadata.is_file() {
        return Ok(true);
    }
    let bytes = std::fs::read(&metadata)
        .map_err(|error| format!("cannot read agents/openai.yaml: {error}"))?;
    let document = parser::yaml_document(&String::from_utf8_lossy(&bytes))
        .map_err(|error| format!("agents/openai.yaml is not valid YAML: {error}"))?;
    let policy = match document {
        Value::Null => return Ok(true),
        Value::Object(mut mapping) => mapping.remove("policy"),
        _ => return Err("agents/openai.yaml must be a mapping".to_owned()),
    };
    let policy = match policy {
        None | Some(Value::Null) => return Ok(true),
        Some(Value::Object(policy)) => policy,
        Some(_) => return Err("agents/openai.yaml: `policy` must be a mapping".to_owned()),
    };
    if let Some(key) = policy
        .keys()
        .find(|key| *key != "allow_implicit_invocation" && *key != "products")
    {
        return Err(format!("agents/openai.yaml: unknown policy key `{key}`"));
    }
    let products_valid = match policy.get("products") {
        None => true,
        Some(Value::Array(products)) => products.iter().all(Value::is_string),
        Some(_) => false,
    };
    if !products_valid {
        return Err("agents/openai.yaml: `policy.products` must be a list of strings".to_owned());
    }
    match policy.get("allow_implicit_invocation") {
        None | Some(Value::Null) => Ok(true),
        Some(Value::Bool(allowed)) => Ok(*allowed),
        Some(_) => Err(
            "agents/openai.yaml: `policy.allow_implicit_invocation` must be a boolean".to_owned(),
        ),
    }
}

#[must_use]
pub fn skill_content_marker(name: &str) -> String {
    format!("{SKILL_CONTENT_MARKER_PREFIX}{name}\">")
}

pub const SKILL_CONTENT_MARKER_PREFIX: &str = "<skill_content name=\"";
pub const SKILL_CONTENT_CLOSING: &str = "</skill_content>";

const ALREADY_LOADED_PREFIX: &str = "The skill `";
const ALREADY_LOADED_SUFFIX: &str =
    "` is already loaded in this conversation; keep following the instructions it gave.";

#[must_use]
pub fn skill_already_loaded_message(name: &str) -> String {
    format!("{ALREADY_LOADED_PREFIX}{name}{ALREADY_LOADED_SUFFIX}")
}

#[must_use]
pub fn skill_already_loaded_name(text: &str) -> Option<&str> {
    text.strip_prefix(ALREADY_LOADED_PREFIX)?
        .strip_suffix(ALREADY_LOADED_SUFFIX)
        .filter(|name| !name.is_empty())
}

#[derive(Debug, Clone)]
pub struct InvokedSkill {
    pub name: String,
    pub loaded: ToolExecutionOutput,
    pub already_loaded: ToolExecutionOutput,
}

pub trait InvokedSkillResolver: Send + Sync {
    fn resolve(&self, prompt: &str) -> Option<InvokedSkill>;
}

#[must_use]
pub fn skill_already_loaded(messages: &[ModelMessage], name: &str) -> bool {
    let marker = skill_content_marker(name);
    let skill_calls = messages
        .iter()
        .filter_map(|message| match message {
            ModelMessage::Assistant { tool_calls, .. } => Some(tool_calls.iter()),
            _ => None,
        })
        .flatten()
        .filter(|call| call.name == "skill")
        .map(|call| call.id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    messages.iter().any(|message| {
        matches!(
            message,
            ModelMessage::Tool {
                call_id, content, ..
            } if skill_calls.contains(call_id.as_str()) && content.contains(&marker)
        )
    })
}

#[derive(Debug, Clone)]
pub struct AppendedSkillCall {
    pub call_id: String,
    pub arguments: String,
    pub output: ToolExecutionOutput,
}

pub fn append_invoked_skill(
    messages: &mut Vec<ModelMessage>,
    invoked: &InvokedSkill,
) -> AppendedSkillCall {
    let output = if skill_already_loaded(messages, &invoked.name) {
        invoked.already_loaded.clone()
    } else {
        invoked.loaded.clone()
    };
    let call_id = crate::session_id::generate_session_id(None);
    let arguments = json!({"name": invoked.name}).to_string();
    messages.push(ModelMessage::Assistant {
        message_id: None,
        reasoning_message_id: None,
        content: String::new(),
        reasoning: None,
        reasoning_payloads: Vec::new(),
        tool_calls: vec![ModelToolCall {
            id: call_id.clone(),
            name: "skill".to_owned(),
            arguments: arguments.clone(),
            presentation: None,
        }],
        keeps_empty_content: true,
    });
    messages.push(ModelMessage::Tool {
        call_id: call_id.clone(),
        content: output.model_text.clone(),
        is_error: false,
        name: "skill".to_owned(),
        result: None,
    });
    AppendedSkillCall {
        call_id,
        arguments,
        output,
    }
}
