use std::path::Path;

use serde::{Deserialize, Serialize};

use super::WorkspaceError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditOperation {
    pub old_text: String,
    pub new_text: String,
    #[serde(default)]
    pub replace_all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditOccurrence {
    pub start_line: usize,
    pub old_text: String,
    pub new_text: String,
}

pub(crate) fn apply_edit_operations(
    path: &Path,
    original: &str,
    operations: &[EditOperation],
) -> Result<Edited, WorkspaceError> {
    let mut updated = original.to_owned();
    let mut occurrences = Vec::new();
    for operation in operations {
        let matches = updated.matches(&operation.old_text).count();
        if matches == 0 {
            return Err(WorkspaceError::StaleEdit {
                path: path.to_path_buf(),
                needle: operation.old_text.clone(),
            });
        }
        if matches > 1 && !operation.replace_all {
            return Err(WorkspaceError::AmbiguousEdit {
                path: path.to_path_buf(),
                matches,
            });
        }
        let contexts = line_contexts(&updated, &operation.old_text);
        let kept = if operation.replace_all {
            contexts.as_slice()
        } else {
            &contexts[..contexts.len().min(1)]
        };
        occurrences.extend(
            kept.iter()
                .map(|(start_line, prefix, suffix)| EditOccurrence {
                    start_line: *start_line,
                    old_text: format!("{prefix}{}{suffix}", operation.old_text),
                    new_text: format!("{prefix}{}{suffix}", operation.new_text),
                }),
        );
        updated = if operation.replace_all {
            updated.replace(&operation.old_text, &operation.new_text)
        } else {
            updated.replacen(&operation.old_text, &operation.new_text, 1)
        };
    }
    Ok(Edited {
        text: updated,
        occurrences,
    })
}

pub(crate) struct Edited {
    pub(crate) text: String,
    pub(crate) occurrences: Vec<EditOccurrence>,
}

fn line_contexts(content: &str, snippet: &str) -> Vec<(usize, String, String)> {
    if snippet.trim_matches('\n').is_empty() {
        return Vec::new();
    }
    let mut contexts = Vec::new();
    let mut from = 0;
    while let Some(offset) = content[from..].find(snippet) {
        let start = from + offset;
        let end = start + snippet.len();
        let line_start = content[..start].rfind('\n').map_or(0, |index| index + 1);
        let suffix = if content[..end].ends_with('\n') {
            ""
        } else {
            let line_end = content[end..]
                .find('\n')
                .map_or(content.len(), |index| end + index);
            &content[end..line_end]
        };
        contexts.push((
            content[..start].matches('\n').count() + 1,
            content[line_start..start].to_owned(),
            suffix.to_owned(),
        ));
        from = end;
    }
    contexts
}
