use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};

use super::events::{Decide, Edit, Event, StateMap, TurnMark};
use super::history::History;
use super::lines::FileState;
use super::models::{CheckpointError, Decision, Owner, RegionId};

#[derive(Debug, Clone)]
struct OpenTurn {
    mark_seq: u64,
    turn_id: u64,
    post: StateMap,
}

#[derive(Debug)]
pub struct LogView<'a> {
    events: Cow<'a, [Event]>,
}

impl LogView<'_> {
    #[must_use]
    pub fn history(&self) -> History<'_> {
        History::new(&self.events)
    }
}

pub const RETAINED_BYTES_LIMIT: usize = 512 * 1_048_576;

#[derive(Debug, Clone)]
pub struct Checkpointer {
    events: Vec<Event>,
    seq: u64,
    manual_index: usize,
    open: Option<OpenTurn>,
    retention_limit: usize,
}

impl Default for Checkpointer {
    fn default() -> Self {
        Self::with_retention_limit(RETAINED_BYTES_LIMIT)
    }
}

impl Checkpointer {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_retention_limit(limit: usize) -> Self {
        Self {
            events: Vec::new(),
            seq: 0,
            manual_index: 0,
            open: None,
            retention_limit: limit,
        }
    }

    #[must_use]
    pub const fn has_open_turn(&self) -> bool {
        self.open.is_some()
    }

    #[must_use]
    pub fn history(&self) -> History<'_> {
        History::new(&self.events)
    }

    #[must_use]
    pub fn view(&self, current: &[(String, FileState)]) -> LogView<'_> {
        let borrowed = LogView {
            events: Cow::Borrowed(&self.events),
        };
        let Some(open) = self.open.as_ref() else {
            return borrowed;
        };
        let Some(mark) = self.mark(open.mark_seq) else {
            return borrowed;
        };
        let history = self.history();
        let mut provisional = Vec::new();
        for (position, (path, state)) in current.iter().enumerate() {
            let Some(pre) = mark.pre.get(path) else {
                continue;
            };
            if pre == state {
                continue;
            }
            let offset = u64::try_from(position).unwrap_or(u64::MAX);
            provisional.push(Event::Edit(Edit {
                seq: self.seq.saturating_add(1).saturating_add(offset),
                owner: Owner::Agent {
                    turn_id: open.turn_id,
                },
                path: path.clone(),
                before: pre.clone(),
                after: state.clone(),
                deps: history.compute_deps(path, pre, state),
            }));
        }
        if provisional.is_empty() {
            return borrowed;
        }
        let mut events = self.events.clone();
        events.extend(provisional);
        LogView {
            events: Cow::Owned(events),
        }
    }

    #[must_use]
    pub fn retained_bytes(&self) -> usize {
        let events = self.events.iter().map(|event| match event {
            Event::TurnMark(mark) => mark.pre.iter().map(|(_, state)| state_bytes(state)).sum(),
            Event::Edit(edit) => state_bytes(&edit.before).saturating_add(state_bytes(&edit.after)),
            Event::Decide(_) => 0,
        });
        let open = self
            .open
            .iter()
            .flat_map(|open| open.post.iter().map(|(_, state)| state_bytes(state)));
        events.chain(open).fold(0, usize::saturating_add)
    }

    fn admits(&self, state: &FileState) -> Result<(), CheckpointError> {
        if self.retained_bytes().saturating_add(state_bytes(state)) > self.retention_limit {
            return Err(CheckpointError::RetentionExhausted {
                limit: self.retention_limit,
            });
        }
        Ok(())
    }

    pub fn begin_turn(&mut self, turn_id: u64) -> Result<(), CheckpointError> {
        if self.open.is_some() {
            return Err(CheckpointError::TurnAlreadyOpen);
        }
        let seq = self.bump();
        self.events.push(Event::TurnMark(TurnMark {
            seq,
            turn_id,
            pre: StateMap::default(),
        }));
        self.open = Some(OpenTurn {
            mark_seq: seq,
            turn_id,
            post: StateMap::default(),
        });
        Ok(())
    }

    pub fn record_pre_edit(&mut self, path: &str, pre: FileState) -> Result<(), CheckpointError> {
        let Some(mark_seq) = self.open.as_ref().map(|open| open.mark_seq) else {
            return Err(CheckpointError::NoOpenTurn {
                operation: "a pre-edit state",
            });
        };
        if self
            .mark(mark_seq)
            .is_some_and(|mark| mark.pre.contains(path))
        {
            return Ok(());
        }
        self.admits(&pre)?;
        let drifted = {
            let history = self.history();
            history
                .tracked_paths()
                .iter()
                .any(|tracked| tracked == path)
                .then(|| history.project(path, false))
                .filter(|projection| *projection != pre)
        };
        if let Some(projection) = drifted {
            self.insert_manual_before(mark_seq, path, projection, pre.clone());
        }
        if let Some(mark) = self.open_mark_mut() {
            mark.pre.insert_if_absent(path, pre);
        }
        Ok(())
    }

    pub fn record_post_edit(&mut self, path: &str, post: FileState) -> Result<(), CheckpointError> {
        let Some(open) = self.open.as_mut() else {
            return Err(CheckpointError::NoOpenTurn {
                operation: "a post-edit state",
            });
        };
        open.post.set(path, post);
        Ok(())
    }

    pub fn seal_turn(&mut self) {
        let Some(turn) = self.open.take() else {
            return;
        };
        let pre: Vec<(String, FileState)> = self
            .mark(turn.mark_seq)
            .map(|mark| {
                mark.pre
                    .iter()
                    .map(|(path, state)| (path.to_owned(), state.clone()))
                    .collect()
            })
            .unwrap_or_default();
        for (path, before) in pre {
            let after = turn
                .post
                .get(&path)
                .cloned()
                .unwrap_or_else(|| before.clone());
            self.append_edit(
                Owner::Agent {
                    turn_id: turn.turn_id,
                },
                &path,
                before,
                after,
            );
        }
    }

    pub fn clear(&mut self) {
        self.events.clear();
        self.seq = 0;
        self.manual_index = 0;
        self.open = None;
    }

    pub fn atomic<T, E>(&mut self, body: impl FnOnce(&mut Self) -> Result<T, E>) -> Result<T, E> {
        let events = self.events.clone();
        let seq = self.seq;
        let manual_index = self.manual_index;
        let open = self.open.clone();
        match body(self) {
            Ok(value) => Ok(value),
            Err(error) => {
                self.events = events;
                self.seq = seq;
                self.manual_index = manual_index;
                self.open = open;
                Err(error)
            }
        }
    }

    pub fn reconcile(&mut self, path: &str, current: FileState) -> Result<(), CheckpointError> {
        if self.open.is_some() {
            return Ok(());
        }
        let projection = self.history().project(path, false);
        if projection == current {
            return Ok(());
        }
        self.admits(&current)?;
        let index = self.next_manual_index();
        self.append_edit(Owner::Manual { index }, path, projection, current);
        Ok(())
    }

    pub fn drop_turns_from(&mut self, turn_id: u64) {
        let Some(index) = self.history().event_index_of_turn(turn_id) else {
            return;
        };
        self.events.truncate(index);
        self.open = None;
    }

    pub fn decide_region(
        &mut self,
        path: &str,
        region_id: RegionId,
        decision: Decision,
    ) -> Result<(), CheckpointError> {
        self.ensure_reviewable()?;
        self.decide(path, &[region_id], decision.as_keep()?)
    }

    pub fn decide_scope(
        &mut self,
        path: &str,
        owner: Owner,
        decision: Decision,
    ) -> Result<(), CheckpointError> {
        self.ensure_reviewable()?;
        let keep = decision.as_keep()?;
        let targets: Vec<RegionId> = {
            let history = self.history();
            let effective = history.effective(path);
            history
                .owned_hunks(path)
                .into_iter()
                .filter(|(region_id, produced_by)| {
                    *produced_by == owner && effective.get(region_id) == Some(&Decision::Pending)
                })
                .map(|(region_id, _owner)| region_id)
                .collect()
        };
        self.decide(path, &targets, keep)
    }

    pub fn decide_file(&mut self, path: &str, decision: Decision) -> Result<(), CheckpointError> {
        self.ensure_reviewable()?;
        let keep = decision.as_keep()?;
        let targets: Vec<RegionId> = {
            let history = self.history();
            let effective = history.effective(path);
            history
                .hunk_order(path)
                .into_iter()
                .filter(|(region_id, _deps)| effective.get(region_id) == Some(&Decision::Pending))
                .map(|(region_id, _deps)| region_id)
                .collect()
        };
        self.decide(path, &targets, keep)
    }

    fn bump(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn next_manual_index(&mut self) -> usize {
        self.manual_index += 1;
        self.manual_index
    }

    fn insert_manual_before(
        &mut self,
        mark_seq: u64,
        path: &str,
        before: FileState,
        after: FileState,
    ) {
        let deps = self.history().compute_deps(path, &before, &after);
        let seq = self.bump();
        let index = self.next_manual_index();
        let edit = Event::Edit(Edit {
            seq,
            owner: Owner::Manual { index },
            path: path.to_owned(),
            before,
            after,
            deps,
        });
        match self
            .events
            .iter()
            .position(|event| event.as_mark().is_some_and(|mark| mark.seq == mark_seq))
        {
            Some(position) => self.events.insert(position, edit),
            None => self.events.push(edit),
        }
    }

    fn mark(&self, seq: u64) -> Option<&TurnMark> {
        self.events
            .iter()
            .rev()
            .filter_map(Event::as_mark)
            .find(|mark| mark.seq == seq)
    }

    fn open_mark_mut(&mut self) -> Option<&mut TurnMark> {
        let seq = self.open.as_ref()?.mark_seq;
        self.events.iter_mut().rev().find_map(|event| match event {
            Event::TurnMark(mark) if mark.seq == seq => Some(mark),
            _ => None,
        })
    }

    fn append_edit(&mut self, owner: Owner, path: &str, before: FileState, after: FileState) {
        if before == after {
            return;
        }
        let deps = self.history().compute_deps(path, &before, &after);
        let seq = self.bump();
        self.events.push(Event::Edit(Edit {
            seq,
            owner,
            path: path.to_owned(),
            before,
            after,
            deps,
        }));
    }

    fn ensure_reviewable(&self) -> Result<(), CheckpointError> {
        if self.open.is_some() {
            return Err(CheckpointError::DecisionDuringTurn);
        }
        Ok(())
    }

    fn decide(
        &mut self,
        path: &str,
        region_ids: &[RegionId],
        keep: bool,
    ) -> Result<(), CheckpointError> {
        let to_append: Vec<RegionId> = {
            let history = self.history();
            let order = history.hunk_order(path);
            let valid: BTreeSet<RegionId> =
                order.iter().map(|(region_id, _deps)| *region_id).collect();
            if let Some(unknown) = region_ids
                .iter()
                .find(|region_id| !valid.contains(region_id))
            {
                return Err(CheckpointError::UnknownRegion {
                    path: path.to_owned(),
                    region: *unknown,
                });
            }
            let effective = history.effective(path);
            if keep {
                let deps_of: HashMap<RegionId, Vec<RegionId>> = order.into_iter().collect();
                let mut to_keep: BTreeSet<RegionId> = BTreeSet::new();
                let mut stack: Vec<RegionId> = region_ids.to_vec();
                while let Some(region_id) = stack.pop() {
                    if to_keep.contains(&region_id)
                        || effective.get(&region_id) != Some(&Decision::Pending)
                    {
                        continue;
                    }
                    to_keep.insert(region_id);
                    stack.extend(deps_of.get(&region_id).into_iter().flatten().copied());
                }
                to_keep.into_iter().collect()
            } else {
                region_ids
                    .iter()
                    .copied()
                    .filter(|region_id| effective.get(region_id) != Some(&Decision::Revert))
                    .collect()
            }
        };
        for region_id in to_append {
            let seq = self.bump();
            self.events.push(Event::Decide(Decide {
                seq,
                path: path.to_owned(),
                hunk: region_id,
                keep,
            }));
        }
        Ok(())
    }
}

fn state_bytes(state: &FileState) -> usize {
    state.data().map_or(0, <[u8]>::len)
}
