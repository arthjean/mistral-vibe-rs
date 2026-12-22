use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UtilityPrompt {
    AgentsDoc,
    Compact,
    CompactSystem,
    CompactSummaryPrefix,
    DangerousDirectory,
    ProjectContext,
    WorktreeName,
    SessionTitle,
    TurnSummary,
    VisionDescribe,
}

impl UtilityPrompt {
    pub const ALL: [Self; 10] = [
        Self::AgentsDoc,
        Self::Compact,
        Self::CompactSummaryPrefix,
        Self::CompactSystem,
        Self::DangerousDirectory,
        Self::ProjectContext,
        Self::SessionTitle,
        Self::TurnSummary,
        Self::VisionDescribe,
        Self::WorktreeName,
    ];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::AgentsDoc => "agents_doc",
            Self::Compact => "compact",
            Self::CompactSystem => "compact_system",
            Self::CompactSummaryPrefix => "compact_summary_prefix",
            Self::DangerousDirectory => "dangerous_directory",
            Self::ProjectContext => "project_context",
            Self::WorktreeName => "worktree_name",
            Self::SessionTitle => "session_title",
            Self::TurnSummary => "turn_summary",
            Self::VisionDescribe => "vision_describe",
        }
    }

    #[must_use]
    pub fn text(self) -> &'static str {
        match self {
            Self::AgentsDoc => include_str!("assets/agents_doc.md").trim_ascii(),
            Self::Compact => include_str!("assets/compact.md").trim_ascii(),
            Self::CompactSystem => include_str!("assets/compact_system.md").trim_ascii(),
            Self::CompactSummaryPrefix => {
                include_str!("assets/compact_summary_prefix.md").trim_ascii()
            }
            Self::WorktreeName => include_str!("assets/worktree_name.md").trim_ascii(),
            Self::SessionTitle => include_str!("assets/session_title.md").trim_ascii(),
            Self::DangerousDirectory => include_str!("assets/dangerous_directory.md").trim_ascii(),
            Self::ProjectContext => include_str!("assets/project_context.md").trim_ascii(),
            Self::TurnSummary => include_str!("assets/turn_summary.md").trim_ascii(),
            Self::VisionDescribe => include_str!("assets/vision_describe.md").trim_ascii(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptFileError {
    InvalidId {
        setting_name: String,
        prompt_id: String,
    },
    Missing {
        setting_name: String,
        prompt_id: String,
        builtins: Vec<String>,
        directories: Vec<PathBuf>,
        available: Vec<String>,
    },
}

impl std::fmt::Display for PromptFileError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidId {
                setting_name,
                prompt_id,
            } => write!(
                formatter,
                "invalid {setting_name} value: '{prompt_id}' is not a plain file name (it holds a \
                 path separator)"
            ),
            Self::Missing {
                setting_name,
                prompt_id,
                builtins,
                directories,
                available,
            } => {
                let builtin_hint = quoted(builtins);
                let dirs_hint = if directories.is_empty() {
                    "<no prompt dirs>".to_owned()
                } else {
                    directories
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(" or ")
                };
                let available_hint = if available.is_empty() {
                    "<none>".to_owned()
                } else {
                    quoted(available)
                };
                write!(
                    formatter,
                    "invalid {setting_name} value: '{prompt_id}'. Use a built-in prompt \
                     ({builtin_hint}) or the name of a .md file under {dirs_hint} \
                     (available: {available_hint})"
                )
            }
        }
    }
}

impl std::error::Error for PromptFileError {}

fn quoted(values: &[String]) -> String {
    values
        .iter()
        .map(|value| format!("\"{value}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn load_prompt(
    prompt_id: &str,
    setting_name: &str,
    directories: &[PathBuf],
    builtins: &[UtilityPrompt],
) -> Result<String, PromptFileError> {
    let builtins = builtins
        .iter()
        .map(|builtin| (builtin.id(), builtin.text()))
        .collect::<Vec<_>>();
    resolve_prompt(prompt_id, setting_name, directories, &builtins)
}

pub(crate) fn resolve_prompt(
    prompt_id: &str,
    setting_name: &str,
    directories: &[PathBuf],
    builtins: &[(&str, &str)],
) -> Result<String, PromptFileError> {
    validate_prompt_id(prompt_id, setting_name)?;
    let file_name = with_md_suffix(prompt_id);
    for directory in directories {
        let candidate = directory.join(&file_name);
        if candidate.is_file()
            && let Some(text) = read_prompt_file(&candidate)
        {
            return Ok(text);
        }
    }
    let lowered = prompt_id.to_lowercase();
    if let Some((_, text)) = builtins.iter().find(|(id, _)| *id == lowered) {
        return Ok((*text).to_owned());
    }
    Err(PromptFileError::Missing {
        setting_name: setting_name.to_owned(),
        prompt_id: prompt_id.to_owned(),
        builtins: builtins.iter().map(|(id, _)| (*id).to_owned()).collect(),
        directories: directories.to_vec(),
        available: available_ids(directories),
    })
}

fn read_prompt_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let decoded = crate::workspace::text_file::decode(&bytes);
    Some(crate::pycompat::strip(&decoded.text).to_owned())
}

fn validate_prompt_id(prompt_id: &str, setting_name: &str) -> Result<(), PromptFileError> {
    if prompt_id.is_empty()
        || prompt_id == "."
        || prompt_id == ".."
        || prompt_id.contains('/')
        || prompt_id.contains('\\')
    {
        return Err(PromptFileError::InvalidId {
            setting_name: setting_name.to_owned(),
            prompt_id: prompt_id.to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn with_md_suffix(prompt_id: &str) -> String {
    let suffix = python_suffix(prompt_id);
    format!("{}.md", &prompt_id[..prompt_id.len() - suffix.len()])
}

fn python_suffix(name: &str) -> &str {
    match name.rfind('.') {
        Some(index) if index > 0 && index + 1 < name.len() => &name[index..],
        _ => "",
    }
}

fn python_stem(name: &str) -> &str {
    &name[..name.len() - python_suffix(name).len()]
}

fn available_ids(directories: &[PathBuf]) -> Vec<String> {
    let mut found: Vec<String> = directories
        .iter()
        .filter_map(|directory| fs::read_dir(directory).ok())
        .flat_map(|entries| entries.flatten().collect::<Vec<_>>())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.ends_with(".md"))
        .map(|name| python_stem(&name).to_owned())
        .collect();
    found.sort_unstable();
    found.dedup();
    found
}
