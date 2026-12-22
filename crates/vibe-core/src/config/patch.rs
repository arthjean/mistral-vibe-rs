use std::fmt::Write as _;

use thiserror::Error;
use toml::{Table, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPointer {
    raw: String,
    tokens: Vec<String>,
}

impl JsonPointer {
    pub fn parse(raw: &str) -> Result<Self, PatchError> {
        if raw.is_empty() {
            return Ok(Self {
                raw: String::new(),
                tokens: Vec::new(),
            });
        }
        let Some(body) = raw.strip_prefix('/') else {
            return Err(PatchError::InvalidPointer {
                pointer: raw.to_owned(),
            });
        };
        Ok(Self {
            raw: raw.to_owned(),
            tokens: body.split('/').map(decode_token).collect(),
        })
    }

    #[must_use]
    pub fn from_segments(segments: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let tokens: Vec<String> = segments.into_iter().map(Into::into).collect();
        let mut raw = String::new();
        for token in &tokens {
            let _ = write!(raw, "/{}", escape_token(token));
        }
        Self { raw, tokens }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.raw
    }

    fn child(&self, token: &str) -> Self {
        let mut tokens = self.tokens.clone();
        tokens.push(token.to_owned());
        Self {
            raw: format!("{}/{}", self.raw, escape_token(token)),
            tokens,
        }
    }
}

#[must_use]
pub(super) fn escape_token(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn decode_token(token: &str) -> String {
    token.replace("~1", "/").replace("~0", "~")
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatchOperation {
    Set(Value),
    Replace(Value),
    Remove,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ConfigMutation {
    pub pointer: JsonPointer,
    pub operation: PatchOperation,
}

impl ConfigMutation {
    #[must_use]
    pub fn set(path: impl IntoIterator<Item = impl Into<String>>, value: Value) -> Self {
        Self {
            pointer: JsonPointer::from_segments(path),
            operation: PatchOperation::Set(value),
        }
    }

    #[must_use]
    pub fn remove(path: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            pointer: JsonPointer::from_segments(path),
            operation: PatchOperation::Remove,
        }
    }

    #[must_use]
    pub const fn new(pointer: JsonPointer, operation: PatchOperation) -> Self {
        Self { pointer, operation }
    }
}

pub fn apply_all(document: &Table, mutations: &[ConfigMutation]) -> Result<Table, PatchError> {
    let mut draft = document.clone();
    ensure_parent_paths(&mut draft, mutations);
    for mutation in mutations {
        apply(&mut draft, mutation)?;
    }
    Ok(draft)
}

fn ensure_parent_paths(document: &mut Table, mutations: &[ConfigMutation]) {
    for mutation in mutations {
        if !matches!(mutation.operation, PatchOperation::Set(_)) {
            continue;
        }
        let Some((_, parents)) = mutation.pointer.tokens.split_last() else {
            continue;
        };
        let mut cursor = &mut *document;
        for token in parents {
            if token == "-" || token.parse::<usize>().is_ok() {
                break;
            }
            let entry = cursor
                .entry(token.clone())
                .or_insert_with(|| Value::Table(Table::new()));
            let Some(table) = entry.as_table_mut() else {
                break;
            };
            cursor = table;
        }
    }
}

fn apply(document: &mut Table, mutation: &ConfigMutation) -> Result<(), PatchError> {
    let pointer = &mutation.pointer;
    let Some((leaf, parents)) = pointer.tokens.split_last() else {
        return Err(PatchError::WholeDocument);
    };
    let mut cursor = Cursor::Table(document);
    for token in parents {
        cursor = cursor.descend(token, pointer)?;
    }
    match cursor {
        Cursor::Table(table) => apply_to_table(table, leaf, mutation),
        Cursor::Array(entries) => apply_to_array(entries, leaf, mutation),
    }
}

fn apply_to_table(
    table: &mut Table,
    leaf: &str,
    mutation: &ConfigMutation,
) -> Result<(), PatchError> {
    let missing = || PatchError::MissingPath {
        pointer: mutation.pointer.as_str().to_owned(),
    };
    match &mutation.operation {
        PatchOperation::Set(value) => {
            table.insert(leaf.to_owned(), value.clone());
        }
        PatchOperation::Replace(value) => {
            if !table.contains_key(leaf) {
                return Err(missing());
            }
            table.insert(leaf.to_owned(), value.clone());
        }
        PatchOperation::Remove => {
            table.remove(leaf).ok_or_else(missing)?;
        }
    }
    Ok(())
}

fn apply_to_array(
    entries: &mut Vec<Value>,
    leaf: &str,
    mutation: &ConfigMutation,
) -> Result<(), PatchError> {
    let pointer = || mutation.pointer.as_str().to_owned();
    if leaf == "-" {
        return match &mutation.operation {
            PatchOperation::Set(value) => {
                entries.push(value.clone());
                Ok(())
            }
            PatchOperation::Replace(_) | PatchOperation::Remove => {
                Err(PatchError::MissingPath { pointer: pointer() })
            }
        };
    }
    let index = leaf
        .parse::<usize>()
        .map_err(|_| PatchError::ArrayIndex { pointer: pointer() })?;
    match &mutation.operation {
        PatchOperation::Set(value) => {
            if index > entries.len() {
                return Err(PatchError::IndexOutOfRange { pointer: pointer() });
            }
            entries.insert(index, value.clone());
        }
        PatchOperation::Replace(value) => {
            let entry = entries
                .get_mut(index)
                .ok_or_else(|| PatchError::IndexOutOfRange { pointer: pointer() })?;
            *entry = value.clone();
        }
        PatchOperation::Remove => {
            if index >= entries.len() {
                return Err(PatchError::IndexOutOfRange { pointer: pointer() });
            }
            entries.remove(index);
        }
    }
    Ok(())
}

enum Cursor<'a> {
    Table(&'a mut Table),
    Array(&'a mut Vec<Value>),
}

impl<'a> Cursor<'a> {
    fn descend(self, token: &str, pointer: &JsonPointer) -> Result<Self, PatchError> {
        let value = match self {
            Self::Table(table) => table
                .get_mut(token)
                .ok_or_else(|| PatchError::MissingPath {
                    pointer: pointer.as_str().to_owned(),
                })?,
            Self::Array(entries) => {
                let index = token.parse::<usize>().map_err(|_| PatchError::ArrayIndex {
                    pointer: pointer.as_str().to_owned(),
                })?;
                entries
                    .get_mut(index)
                    .ok_or_else(|| PatchError::IndexOutOfRange {
                        pointer: pointer.as_str().to_owned(),
                    })?
            }
        };
        match value {
            Value::Table(table) => Ok(Self::Table(table)),
            Value::Array(entries) => Ok(Self::Array(entries)),
            _ => Err(PatchError::NonTableParent {
                pointer: pointer.as_str().to_owned(),
            }),
        }
    }
}

#[must_use]
pub fn resolve_upsert(
    existing: Option<&Value>,
    pointer: &JsonPointer,
    key_field: &str,
    entry: Table,
) -> ConfigMutation {
    let identity = entry.get(key_field);
    let entries = existing
        .and_then(Value::as_array)
        .filter(|entries| !entries.is_empty());
    let Some(entries) = entries else {
        return ConfigMutation::new(
            pointer.clone(),
            PatchOperation::Set(Value::Array(vec![Value::Table(entry)])),
        );
    };
    let position = entries.iter().position(|candidate| {
        candidate
            .as_table()
            .is_some_and(|candidate| candidate.get(key_field) == identity)
    });
    position.map_or_else(
        || {
            ConfigMutation::new(
                pointer.child("-"),
                PatchOperation::Set(Value::Table(entry.clone())),
            )
        },
        |index| {
            ConfigMutation::new(
                pointer.child(&index.to_string()),
                PatchOperation::Replace(Value::Table(entry.clone())),
            )
        },
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PatchError {
    #[error("`{pointer}` is not a JSON Pointer; it must be empty or start with `/`")]
    InvalidPointer { pointer: String },
    #[error("a configuration operation must address a field, not the whole document")]
    WholeDocument,
    #[error("configuration path `{pointer}` does not exist")]
    MissingPath { pointer: String },
    #[error("configuration path `{pointer}` traverses a value that holds no fields")]
    NonTableParent { pointer: String },
    #[error("configuration path `{pointer}` addresses a list entry by a non-numeric key")]
    ArrayIndex { pointer: String },
    #[error("configuration path `{pointer}` is past the end of its list")]
    IndexOutOfRange { pointer: String },
}
