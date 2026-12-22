use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::extensions::SkillDefinition;
use crate::pycompat::{self, Dumps};

pub const BUILTIN_PLUGINS_DIRECTORY: &str = "builtin-plugins";

const MANIFEST: &str = include_str!("builtin/vibe/plugin.json");
const CREATE_PLUGIN: &str = include_str!("builtin/vibe/skills/create-plugin/SKILL.md");
const WORKTREE: &str = include_str!("builtin/vibe/skills/worktree/SKILL.md");

pub fn materialize_builtin_plugins(vibe_home: &Path) -> io::Result<PathBuf> {
    let root = vibe_home.join(BUILTIN_PLUGINS_DIRECTORY);
    let plugin = root.join("vibe");
    let legacy = crate::skills::builtins::builtin_skills();
    let mut files = vec![
        (PathBuf::from("plugin.json"), MANIFEST.to_owned()),
        (skill_file("create-plugin"), CREATE_PLUGIN.to_owned()),
        (skill_file("worktree"), WORKTREE.to_owned()),
    ];
    for name in ["skill-creator", "vibe"] {
        if let Some(skill) = legacy.get(name) {
            files.push((skill_file(name), render_skill(skill)));
        }
    }
    for (relative, content) in files {
        write_if_changed(&plugin.join(relative), &content)?;
    }
    Ok(root)
}

fn skill_file(name: &str) -> PathBuf {
    Path::new("skills").join(name).join("SKILL.md")
}

fn render_skill(skill: &SkillDefinition) -> String {
    let quoted = |text: &str| pycompat::dumps(&Value::String(text.to_owned()), Dumps::DEFAULT);
    let mut lines = vec![
        "---".to_owned(),
        format!("name: {}", quoted(&skill.name)),
        format!("description: {}", quoted(&skill.description)),
    ];
    if !skill.user_invocable {
        lines.push("user-invocable: false".to_owned());
    }
    lines.extend(["---".to_owned(), String::new(), skill.body.clone()]);
    let mut text = lines.join("\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

fn write_if_changed(path: &Path, content: &str) -> io::Result<()> {
    if fs::read_to_string(path).is_ok_and(|current| current == content) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, content)
}

#[cfg(test)]
mod builtin_tests;
