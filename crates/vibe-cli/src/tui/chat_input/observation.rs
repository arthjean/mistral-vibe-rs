use serde::{Deserialize, Serialize};

use super::{ChatInputState, InputMode, candidate_kind, char_offset};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionItemObservation {
    pub label: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompletionObservation {
    pub open: bool,
    pub kind: Option<String>,
    pub selected: usize,
    pub items: Vec<CompletionItemObservation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryObservation {
    pub navigating: bool,
    pub loaded_entry: bool,
    pub cursor_moved_since_load: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateObservation {
    pub text: String,
    pub mode: InputMode,
    pub cursor: usize,
    pub selection: Option<[usize; 2]>,
    pub completion: CompletionObservation,
    pub history: HistoryObservation,
    pub feedback_active: bool,
    pub switching: bool,
}

impl ChatInputState {
    #[must_use]
    pub fn observe(&self) -> StateObservation {
        let completion = self.completion.view().map_or_else(
            || CompletionObservation {
                open: false,
                kind: None,
                selected: 0,
                items: Vec::new(),
            },
            |view| CompletionObservation {
                open: true,
                kind: Some(candidate_kind(view.candidates)),
                selected: view.selected,
                items: view
                    .candidates
                    .iter()
                    .map(|candidate| CompletionItemObservation {
                        label: candidate.label.clone(),
                        description: candidate.description.clone(),
                    })
                    .collect(),
            },
        );
        StateObservation {
            text: self.editor.text().to_owned(),
            mode: self.mode,
            cursor: char_offset(self.editor.text(), self.editor.cursor()),
            selection: self.editor.selection().map(|range| {
                [
                    char_offset(self.editor.text(), range.start),
                    char_offset(self.editor.text(), range.end),
                ]
            }),
            completion,
            history: HistoryObservation {
                navigating: self.history_navigating,
                loaded_entry: self.editor.history_loaded(),
                cursor_moved_since_load: self.editor.cursor_moved_since_history_load(),
            },
            feedback_active: self.feedback_active,
            switching: self.switching,
        }
    }
}
