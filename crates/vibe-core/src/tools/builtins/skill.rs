use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{MAX_LISTED_SKILL_FILES, MAX_LISTED_SKILLS, declared_document};
use crate::extensions::{DiscoveryRoots, SkillDefinition, discover_extensions};
use crate::schema::{ObjectSchema, Property};
use crate::sync;
use crate::tools::document::Document;
use crate::tools::{
    ToolAvailability, ToolError, ToolExecutionOutput, ToolPresentationKind, ToolSource, ToolSpec,
};

pub(super) fn skill_spec() -> ToolSpec {
    ToolSpec {
        name: "skill".to_owned(),
        description: "Load a skill named in available_skills, which loads its instructions into \
                      this conversation. Follow them for the rest of the task."
            .to_owned(),
        input_schema: ObjectSchema::new()
            .required(
                "name",
                Property::string()
                    .described("The name of the skill, as advertised in available_skills"),
            )
            .build(),
        output_schema: None,
        config: declared_document("skill"),
        state: Value::Null,
        availability: ToolAvailability::Available,
        presentation: ToolPresentationKind::Generic,
        source: ToolSource::BuiltIn,
        selection_priority: 100,
    }
}

pub(super) fn run_skill(
    roots: &DiscoveryRoots,
    builtins: &BTreeMap<String, SkillDefinition>,
    loaded: &Mutex<BTreeMap<String, BTreeSet<String>>>,
    session_id: &str,
    name: &str,
) -> Result<ToolExecutionOutput, ToolError> {
    let catalog = discover_extensions(roots, BTreeMap::new(), builtins.clone(), BTreeMap::new());
    let Some(skill) = catalog
        .skills
        .get(name)
        .filter(|skill| skill.model_invocable)
    else {
        let available = catalog
            .skills
            .values()
            .filter(|skill| skill.model_invocable)
            .map(|skill| &skill.name)
            .take(MAX_LISTED_SKILLS)
            .cloned()
            .collect::<Vec<_>>();
        let listed = if available.is_empty() {
            "none".to_owned()
        } else {
            available.join(", ")
        };
        let unloadable = catalog
            .issues
            .iter()
            .filter(|issue| issue.mechanism == "skills")
            .take(MAX_LISTED_SKILLS)
            .map(|issue| format!("{}: {}", issue.path.display(), issue.message))
            .collect::<Vec<_>>();
        let unloadable = if unloadable.is_empty() {
            String::new()
        } else {
            format!(
                "; {} skill file(s) could not be loaded: {}",
                unloadable.len(),
                unloadable.join("; ")
            )
        };
        return Err(ToolError::Execution(format!(
            "skill `{name}` was not found; available skills: {listed}{unloadable}"
        )));
    };
    let directory = skill_directory(skill);
    let already_loaded = !sync::lock(loaded)
        .entry(session_id.to_owned())
        .or_default()
        .insert(skill.name.clone());
    Ok(skill_output(skill, directory.as_deref(), already_loaded))
}

pub(super) fn skill_output(
    skill: &SkillDefinition,
    directory: Option<&Path>,
    already_loaded: bool,
) -> ToolExecutionOutput {
    let content = if already_loaded {
        crate::skills::skill_already_loaded_message(&skill.name)
    } else {
        render_skill(skill, directory)
    };
    let directory_field = directory.map(|path| path.to_string_lossy().replace('\\', "/"));
    Document::new()
        .field("name", skill.name.clone())
        .field("content", content)
        .field("skill_dir", directory_field)
        .into_output(json!({"kind": "skill", "name": skill.name}))
}

pub(super) struct SkillInvocationResolver {
    pub(super) roots: DiscoveryRoots,
    pub(super) builtins: Arc<BTreeMap<String, SkillDefinition>>,
    pub(super) loaded: Arc<Mutex<BTreeMap<String, BTreeSet<String>>>>,
    pub(super) session_id: String,
}

impl crate::skills::InvokedSkillResolver for SkillInvocationResolver {
    fn resolve(&self, prompt: &str) -> Option<crate::skills::InvokedSkill> {
        if !prompt.trim_start().starts_with('/') {
            return None;
        }
        let catalog = discover_extensions(
            &self.roots,
            BTreeMap::new(),
            (*self.builtins).clone(),
            BTreeMap::new(),
        );
        let parsed = crate::skills::parse_skill_command(&catalog.skills, prompt)?;
        let skill = catalog.skills.get(&parsed.name)?;
        sync::lock(&self.loaded)
            .entry(self.session_id.clone())
            .or_default()
            .insert(skill.name.clone());
        let directory = skill_directory(skill);
        Some(crate::skills::InvokedSkill {
            name: skill.name.clone(),
            loaded: skill_output(skill, directory.as_deref(), false),
            already_loaded: skill_output(skill, directory.as_deref(), true),
        })
    }
}

#[must_use]
pub fn skill_payload(skill: &SkillDefinition, name: &str) -> String {
    let named = SkillDefinition {
        name: name.to_owned(),
        ..skill.clone()
    };
    render_skill(&named, skill_directory(skill).as_deref())
}

pub(super) fn skill_directory(skill: &SkillDefinition) -> Option<PathBuf> {
    let base = skill.path.as_deref()?.parent()?;
    base.is_dir().then(|| base.to_path_buf())
}

pub(super) fn render_skill(skill: &SkillDefinition, base: Option<&Path>) -> String {
    let file_lines = base
        .map(skill_files)
        .unwrap_or_default()
        .iter()
        .map(|file| format!("<file>{file}</file>"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut lines = vec![
        crate::skills::skill_content_marker(&skill.name),
        format!("# Skill: {}", skill.name),
        String::new(),
        skill.body.trim().to_owned(),
        String::new(),
    ];
    if let Some(base) = base {
        lines.push(format!("Base directory for this skill: {}", base.display()));
        lines.push("Relative paths in this skill resolve against that base directory.".to_owned());
    }
    lines.extend([
        "Note: the file list below is a sample.".to_owned(),
        String::new(),
        "<skill_files>".to_owned(),
        file_lines,
        "</skill_files>".to_owned(),
        crate::skills::SKILL_CONTENT_CLOSING.to_owned(),
    ]);
    lines.join("\n")
}

const SKIPPED_DIRECTORIES: [&str; 10] = [
    ".git",
    "node_modules",
    "__pycache__",
    ".venv",
    "venv",
    ".mypy_cache",
    ".ruff_cache",
    ".pytest_cache",
    "dist",
    "build",
];

const MAX_WALKED_FILES: usize = 200;

pub(super) fn skill_files(base: &Path) -> Vec<String> {
    if !base.join("SKILL.md").is_file() {
        return Vec::new();
    }
    let mut names = Vec::new();
    walk_skill_directory(base, base, &mut names);
    names.sort();
    names.truncate(MAX_LISTED_SKILL_FILES);
    names
}

fn walk_skill_directory(base: &Path, directory: &Path, names: &mut Vec<String>) -> bool {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return true;
    };
    let mut subdirectories = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        if path.is_dir() {
            let linked = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            let skipped = entry
                .file_name()
                .to_str()
                .is_some_and(|name| SKIPPED_DIRECTORIES.contains(&name));
            if !linked && !skipped {
                subdirectories.push(path);
            }
        } else if entry.file_name() != "SKILL.md"
            && let Ok(relative) = path.strip_prefix(base)
        {
            names.push(relative.to_string_lossy().replace('\\', "/"));
        }
    }
    if names.len() >= MAX_WALKED_FILES {
        return false;
    }
    subdirectories
        .iter()
        .all(|subdirectory| walk_skill_directory(base, subdirectory, names))
}
