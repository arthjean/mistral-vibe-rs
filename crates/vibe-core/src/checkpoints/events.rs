use super::lines::FileState;
use super::models::{Owner, RegionId};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TurnMark {
    pub(super) seq: u64,
    pub(super) turn_id: u64,
    pub(super) pre: StateMap,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Edit {
    pub(super) seq: u64,
    pub(super) owner: Owner,
    pub(super) path: String,
    pub(super) before: FileState,
    pub(super) after: FileState,
    pub(super) deps: BTreeMap<usize, Vec<RegionId>>,
}

impl Edit {
    pub(super) fn deps_of(&self, ordinal: usize) -> &[RegionId] {
        self.deps.get(&ordinal).map_or(&[], Vec::as_slice)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Decide {
    pub(super) seq: u64,
    pub(super) path: String,
    pub(super) hunk: RegionId,
    pub(super) keep: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Event {
    TurnMark(TurnMark),
    Edit(Edit),
    Decide(Decide),
}

impl Event {
    pub(super) const fn as_edit(&self) -> Option<&Edit> {
        match self {
            Self::Edit(edit) => Some(edit),
            _ => None,
        }
    }

    pub(super) const fn as_mark(&self) -> Option<&TurnMark> {
        match self {
            Self::TurnMark(mark) => Some(mark),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct StateMap {
    entries: Vec<(String, FileState)>,
}

impl StateMap {
    pub(super) fn insert_if_absent(&mut self, path: &str, state: FileState) -> bool {
        if self.contains(path) {
            return false;
        }
        self.entries.push((path.to_owned(), state));
        true
    }

    pub(super) fn set(&mut self, path: &str, state: FileState) {
        match self.entries.iter_mut().find(|(known, _)| known == path) {
            Some((_, held)) => *held = state,
            None => self.entries.push((path.to_owned(), state)),
        }
    }

    pub(super) fn get(&self, path: &str) -> Option<&FileState> {
        self.entries
            .iter()
            .find(|(known, _)| known == path)
            .map(|(_, state)| state)
    }

    pub(super) fn contains(&self, path: &str) -> bool {
        self.entries.iter().any(|(known, _)| known == path)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&str, &FileState)> {
        self.entries
            .iter()
            .map(|(path, state)| (path.as_str(), state))
    }
}
