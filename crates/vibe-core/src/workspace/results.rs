use serde::{Deserialize, Serialize};

use super::EditOccurrence;
use crate::tools::document::Document;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileRead {
    pub path: String,
    pub content: String,
    pub numbered_content: String,
    pub start_line: usize,
    pub end_line: usize,
    pub content_bytes: usize,
    pub total_lines: usize,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadFileResult {
    pub file_path: String,
    pub content: String,
    pub num_lines: usize,
    pub start_line: usize,
    pub requested_offset: Option<usize>,
    pub requested_limit: usize,
    pub total_lines: Option<usize>,
    pub was_truncated: bool,
}

impl ReadFileResult {
    #[must_use]
    pub fn model_text(&self) -> String {
        Document::new()
            .field("file_path", self.file_path.as_str())
            .field("content", self.content.as_str())
            .field("num_lines", self.num_lines)
            .field("start_line", self.start_line)
            .field("requested_offset", self.requested_offset)
            .field("requested_limit", self.requested_limit)
            .field("total_lines", self.total_lines)
            .field("was_truncated", self.was_truncated)
            .model_text()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteFileResult {
    pub file_path: String,
    pub bytes_written: usize,
    pub content: String,
}

impl WriteFileResult {
    #[must_use]
    pub fn model_text(&self) -> String {
        Document::new()
            .field("file_path", self.file_path.as_str())
            .field("bytes_written", self.bytes_written)
            .field("content", self.content.as_str())
            .model_text()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditResult {
    pub file: String,
    pub message: String,
    pub old_string: String,
    pub new_string: String,
}

impl EditResult {
    #[must_use]
    pub fn model_text(&self) -> String {
        Document::new()
            .field("file", self.file.as_str())
            .field("message", self.message.as_str())
            .field("old_string", self.old_string.as_str())
            .field("new_string", self.new_string.as_str())
            .model_text()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedRead {
    pub lines: Vec<String>,
    pub total_lines: Option<usize>,
    pub was_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEntry {
    pub path: String,
    pub is_directory: bool,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MutationResult {
    pub path: String,
    pub bytes_written: usize,
    pub files_changed: usize,
    pub diff: String,
    #[serde(default)]
    pub occurrences: Vec<EditOccurrence>,
}
