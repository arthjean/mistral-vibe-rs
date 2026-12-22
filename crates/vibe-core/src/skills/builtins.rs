use std::collections::BTreeMap;

use crate::extensions::SkillDefinition;
use crate::skills::{SkillScope, SkillSource};

const VIBE_BODY: &str = include_str!("assets/vibe.md");
const SKILL_CREATOR_BODY: &str = include_str!("assets/skill_creator.md");

pub const BUILTIN_SKILL_ORDER: [&str; 2] = ["vibe", "skill-creator"];

#[must_use]
pub fn builtin_skills() -> BTreeMap<String, SkillDefinition> {
    [vibe(), skill_creator()]
        .into_iter()
        .map(|skill| (skill.name.clone(), skill))
        .collect()
}

fn vibe() -> SkillDefinition {
    SkillDefinition {
        name: "vibe".to_owned(),
        description: "The definitive self-reference for Mistral Vibe, the CLI agent currently \
                      running. Load it whenever the user asks about the tool itself, under any \
                      name (this CLI, this assistant, you), wants to inspect or change their \
                      setup, or asks why the agent behaved the way it did. It covers the Vibe \
                      home and `VIBE_HOME`, configuration files and their precedence, `VIBE_*` \
                      and `LOG_*` environment variables, providers with their models, agents \
                      with their subagents, skills, the tools and how permissions gate them, \
                      all slash commands and command-line flags, hooks, connectors, MCP \
                      servers, trusted folders, `@` file mentions, logs, themes and voice. \
                      When unsure whether a command, flag or \
                      setting exists, load this skill instead of guessing."
            .to_owned(),
        license: None,
        compatibility: None,
        metadata: BTreeMap::new(),
        allowed_tools: Vec::new(),
        user_invocable: false,
        model_invocable: true,
        body: VIBE_BODY
            .replace("__REPOSITORY__", env!("CARGO_PKG_REPOSITORY"))
            .replace("__VERSION__", env!("CARGO_PKG_VERSION")),
        source: SkillSource::Builtin,
        scope: SkillScope::Global,
        path: None,
        registry: None,
    }
}

fn skill_creator() -> SkillDefinition {
    SkillDefinition {
        name: "skill-creator".to_owned(),
        description: "Load before creating, editing or removing a Vibe skill, or before \
                      touching any `SKILL.md` under a skills directory. It documents the \
                      frontmatter schema, the five discovery locations and their precedence, \
                      the reserved builtin names, support files, and how permission prompts \
                      apply to skill writes."
            .to_owned(),
        license: None,
        compatibility: None,
        metadata: BTreeMap::new(),
        allowed_tools: Vec::new(),
        user_invocable: true,
        model_invocable: true,
        body: SKILL_CREATOR_BODY.to_owned(),
        source: SkillSource::Builtin,
        scope: SkillScope::Global,
        path: None,
        registry: None,
    }
}
