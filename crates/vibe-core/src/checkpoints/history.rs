use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use super::events::{Edit, Event};
use super::lines::{FileState, decode_lines};
use super::matcher::{SequenceMatcher, Tag};
use super::models::{
    Change, Decision, OpaqueChange, OpaqueReason, Owner, Region, RegionId, TurnRegion,
};
use crate::workspace::text_file::{decode, encode};

mod views;

type Changes = Arc<Vec<(usize, Change)>>;
type Effective = Arc<BTreeMap<RegionId, Decision>>;

fn lines_of(state: &FileState) -> Vec<String> {
    decode_lines(state).unwrap_or_default()
}

fn reencode(text: &str, reference: &FileState) -> FileState {
    let Some(bytes) = reference.data() else {
        return FileState::from_text(text);
    };
    let decoded = decode(bytes);
    FileState::from_bytes(encode(text, decoded.encoding, decoded.newline))
}

fn regions_between(base_lines: &[String], cur_lines: &[String]) -> Vec<Region> {
    SequenceMatcher::new(base_lines, cur_lines)
        .opcodes()
        .into_iter()
        .filter(|opcode| opcode.tag != Tag::Equal)
        .map(|opcode| Region {
            baseline_start: opcode.i1,
            baseline_lines: base_lines[opcode.i1..opcode.i2].to_vec(),
            current_start: opcode.j1,
            current_lines: cur_lines[opcode.j1..opcode.j2].to_vec(),
        })
        .collect()
}

fn base_to_result(base: &[String], result: &[String]) -> Vec<usize> {
    let mut mapping = vec![0_usize; base.len() + 1];
    for opcode in SequenceMatcher::new(base, result).opcodes() {
        if opcode.tag == Tag::Equal {
            for offset in 0..=(opcode.i2 - opcode.i1) {
                mapping[opcode.i1 + offset] = opcode.j1 + offset;
            }
        } else {
            mapping[opcode.i1] = opcode.j1;
            mapping[opcode.i2] = opcode.j2;
        }
    }
    mapping
}

fn rebased(start: usize, end: usize, length: usize) -> std::ops::Range<usize> {
    let start = start.min(length);
    start..end.clamp(start, length)
}

fn splice(result: &mut Vec<String>, base: &[String], hunks: &[&Region]) {
    let mapping = base_to_result(base, result);
    let mut edits: Vec<(usize, usize, &[String])> = hunks
        .iter()
        .map(|hunk| {
            (
                mapping[hunk.baseline_start],
                mapping[hunk.baseline_end()],
                hunk.current_lines.as_slice(),
            )
        })
        .collect();
    edits.sort_unstable();
    for (start, end, lines) in edits.into_iter().rev() {
        let span = rebased(start, end, result.len());
        result.splice(span, lines.iter().cloned());
    }
}

fn splice_with_prov(
    result: &mut Vec<String>,
    prov: &mut Vec<Option<RegionId>>,
    base: &[String],
    hunks: &[(RegionId, &Region)],
) {
    let mapping = base_to_result(base, result);
    let mut items: Vec<(usize, usize, &[String], RegionId)> = hunks
        .iter()
        .map(|(region_id, hunk)| {
            (
                mapping[hunk.baseline_start],
                mapping[hunk.baseline_end()],
                hunk.current_lines.as_slice(),
                *region_id,
            )
        })
        .collect();
    items.sort_unstable();
    for (start, end, lines, region_id) in items.into_iter().rev() {
        let span = rebased(start, end, result.len());
        result.splice(span.clone(), lines.iter().cloned());
        prov.splice(span, std::iter::repeat_n(Some(region_id), lines.len()));
    }
}

fn opaque_reason(before: &FileState, after: &FileState) -> OpaqueReason {
    if before.exists() && after.exists() {
        OpaqueReason::BinaryOrUndecodable
    } else {
        OpaqueReason::Missing
    }
}

fn is_opaque_change(before: &FileState, after: &FileState) -> bool {
    let (Some(before_lines), Some(after_lines)) = (decode_lines(before), decode_lines(after))
    else {
        return true;
    };
    if !after.exists() {
        return true;
    }
    before.exists() != after.exists() && before_lines == after_lines
}

fn compute_changes(edit: &Edit) -> Vec<(usize, Change)> {
    if is_opaque_change(&edit.before, &edit.after) {
        return vec![(
            0,
            Change::Opaque(OpaqueChange {
                reason: opaque_reason(&edit.before, &edit.after),
                baseline: edit.before.clone(),
                current: edit.after.clone(),
            }),
        )];
    }
    regions_between(&lines_of(&edit.before), &lines_of(&edit.after))
        .into_iter()
        .map(Change::Text)
        .enumerate()
        .collect()
}

fn reference_state(edits: &[&Edit]) -> FileState {
    edits
        .iter()
        .find(|edit| edit.before.exists())
        .map(|edit| edit.before.clone())
        .or_else(|| {
            edits
                .iter()
                .find(|edit| edit.after.exists())
                .map(|edit| edit.after.clone())
        })
        .unwrap_or_else(FileState::absent)
}

#[derive(Debug)]
pub struct History<'a> {
    events: &'a [Event],
    edits: RefCell<HashMap<String, Arc<Vec<&'a Edit>>>>,
    changes: RefCell<HashMap<u64, Changes>>,
    effective: RefCell<HashMap<String, Effective>>,
}

impl<'a> History<'a> {
    pub(super) fn new(events: &'a [Event]) -> Self {
        Self {
            events,
            edits: RefCell::new(HashMap::new()),
            changes: RefCell::new(HashMap::new()),
            effective: RefCell::new(HashMap::new()),
        }
    }

    #[cfg(test)]
    pub(super) fn memoized_edits(&self) -> usize {
        self.changes.borrow().len()
    }

    #[must_use]
    pub fn has_edits(&self, path: &str) -> bool {
        !self.edits_for(path).is_empty()
    }

    #[must_use]
    pub fn project(&self, path: &str, only_kept: bool) -> FileState {
        self.reconstruct(path, &self.applied(path, only_kept))
    }

    #[must_use]
    pub fn content(&self, path: &str) -> FileState {
        self.project(path, false)
    }

    #[must_use]
    pub fn accepted_baseline(&self, path: &str) -> FileState {
        self.project(path, true)
    }

    #[must_use]
    pub fn is_fully_reviewed(&self, path: &str) -> bool {
        self.effective(path)
            .values()
            .all(|decision| *decision != Decision::Pending)
    }

    #[must_use]
    pub fn original(&self, path: &str) -> FileState {
        for event in self.events {
            match event {
                Event::Edit(edit) if edit.path == path => return edit.before.clone(),
                Event::TurnMark(mark) => {
                    if let Some(state) = mark.pre.get(path) {
                        return state.clone();
                    }
                }
                _ => {}
            }
        }
        FileState::absent()
    }

    #[must_use]
    pub fn regions(&self, path: &str) -> Vec<TurnRegion> {
        let effective = self.effective(path);
        let mut out = Vec::new();
        for edit in self.edits_for(path).iter() {
            for (ordinal, change) in self.changes_of(edit).iter() {
                let region_id = RegionId::new(edit.seq, *ordinal);
                out.push(TurnRegion {
                    region_id,
                    owner: edit.owner,
                    change: change.clone(),
                    decision: effective
                        .get(&region_id)
                        .copied()
                        .unwrap_or(Decision::Pending),
                    depends_on: edit.deps_of(*ordinal).to_vec(),
                });
            }
        }
        out
    }

    #[must_use]
    pub fn effective(&self, path: &str) -> Effective {
        let cached = self.effective.borrow().get(path).cloned();
        if let Some(cached) = cached {
            return cached;
        }
        let explicit = self.explicit_decisions(path);
        let order = self.hunk_order(path);
        let mut reverted: BTreeSet<RegionId> = BTreeSet::new();
        for (region_id, deps) in &order {
            if explicit.get(region_id) == Some(&Decision::Revert)
                || deps.iter().any(|dep| reverted.contains(dep))
            {
                reverted.insert(*region_id);
            }
        }
        let mut resolved = BTreeMap::new();
        for (region_id, _deps) in &order {
            let decision = if reverted.contains(region_id) {
                Decision::Revert
            } else if explicit.get(region_id) == Some(&Decision::Keep) {
                Decision::Keep
            } else {
                Decision::Pending
            };
            resolved.insert(*region_id, decision);
        }
        let resolved = Arc::new(resolved);
        self.effective
            .borrow_mut()
            .insert(path.to_owned(), Arc::clone(&resolved));
        resolved
    }

    #[must_use]
    pub fn hunk_order(&self, path: &str) -> Vec<(RegionId, Vec<RegionId>)> {
        let mut out = Vec::new();
        for edit in self.edits_for(path).iter() {
            for (ordinal, _change) in self.changes_of(edit).iter() {
                out.push((
                    RegionId::new(edit.seq, *ordinal),
                    edit.deps_of(*ordinal).to_vec(),
                ));
            }
        }
        out
    }

    #[must_use]
    pub fn owned_hunks(&self, path: &str) -> Vec<(RegionId, Owner)> {
        let mut out = Vec::new();
        for edit in self.edits_for(path).iter() {
            for (ordinal, _change) in self.changes_of(edit).iter() {
                out.push((RegionId::new(edit.seq, *ordinal), edit.owner));
            }
        }
        out
    }

    #[must_use]
    pub fn compute_deps(
        &self,
        path: &str,
        before: &FileState,
        after: &FileState,
    ) -> BTreeMap<usize, Vec<RegionId>> {
        let applied = self.applied(path, false);
        if is_opaque_change(before, after) {
            return BTreeMap::from([(0, applied.into_iter().collect())]);
        }
        let before_lines = lines_of(before);
        let after_lines = lines_of(after);

        let prov = if self.has_edits(path) {
            self.reconstruct_with_prov(path, &applied).1
        } else {
            vec![None; before_lines.len()]
        };
        let barriers = self.applied_barriers(path, &applied);

        let mut deps = BTreeMap::new();
        for (ordinal, region) in regions_between(&before_lines, &after_lines)
            .into_iter()
            .enumerate()
        {
            let start = region.baseline_start;
            let end = region.baseline_end();
            let mut ids: BTreeSet<RegionId> = if end > start {
                (start..end)
                    .filter_map(|line| prov.get(line).copied().flatten())
                    .collect()
            } else {
                let anchor = start.saturating_sub(1);
                prov.get(anchor).copied().flatten().into_iter().collect()
            };
            ids.extend(barriers.iter().copied());
            deps.insert(ordinal, ids.into_iter().collect());
        }
        deps
    }

    #[must_use]
    pub fn tracked_paths(&self) -> Vec<String> {
        let mut seen: Vec<String> = Vec::new();
        let mut push = |path: &str| {
            if !seen.iter().any(|known| known == path) {
                seen.push(path.to_owned());
            }
        };
        for event in self.events {
            match event {
                Event::Edit(edit) => push(&edit.path),
                Event::TurnMark(mark) => {
                    for (path, _state) in mark.pre.iter() {
                        push(path);
                    }
                }
                Event::Decide(_) => {}
            }
        }
        seen
    }

    #[must_use]
    pub fn last_turn_paths(&self) -> Vec<String> {
        self.events
            .iter()
            .filter_map(Event::as_mark)
            .next_back()
            .map(|mark| {
                mark.pre
                    .iter()
                    .map(|(path, _state)| path.to_owned())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[must_use]
    pub fn scopes(&self) -> Vec<Owner> {
        let mut seen: Vec<Owner> = Vec::new();
        for edit in self.events.iter().filter_map(Event::as_edit) {
            if !seen.contains(&edit.owner) {
                seen.push(edit.owner);
            }
        }
        seen
    }

    #[must_use]
    pub fn turn_ids(&self) -> Vec<u64> {
        self.events
            .iter()
            .filter_map(Event::as_mark)
            .map(|mark| mark.turn_id)
            .collect()
    }

    #[must_use]
    pub fn accepted_turn_frontier(&self) -> usize {
        self.turn_ids()
            .into_iter()
            .take_while(|turn_id| self.turn_fully_kept(*turn_id))
            .count()
    }

    fn turn_fully_kept(&self, turn_id: u64) -> bool {
        let target = Owner::Agent { turn_id };
        self.tracked_paths().into_iter().all(|path| {
            let effective = self.effective(&path);
            self.owned_hunks(&path)
                .into_iter()
                .filter(|(_region_id, owner)| *owner == target)
                .all(|(region_id, _owner)| effective.get(&region_id) == Some(&Decision::Keep))
        })
    }

    #[must_use]
    pub fn has_turn(&self, turn_id: u64) -> bool {
        self.events
            .iter()
            .filter_map(Event::as_mark)
            .any(|mark| mark.turn_id == turn_id)
    }

    #[must_use]
    pub fn event_index_of_turn(&self, turn_id: u64) -> Option<usize> {
        let mut exact = None;
        let mut later = None;
        for (index, event) in self.events.iter().enumerate() {
            let Some(mark) = event.as_mark() else {
                continue;
            };
            if mark.turn_id == turn_id {
                exact = Some(index);
            } else if mark.turn_id > turn_id && later.is_none() {
                later = Some(index);
            }
        }
        exact.or(later)
    }

    #[must_use]
    pub fn restore_plan(&self, index: usize) -> Vec<(String, FileState)> {
        let index = index.min(self.events.len());
        let kept = Self::new(&self.events[..index]);
        let dropped = &self.events[index..];
        let mut plan: Vec<(String, FileState)> = Vec::new();
        for mark in dropped.iter().filter_map(Event::as_mark) {
            for (path, pre) in mark.pre.iter() {
                if !plan.iter().any(|(known, _state)| known == path) {
                    plan.push((path.to_owned(), pre.clone()));
                }
            }
        }
        for edit in dropped.iter().filter_map(Event::as_edit) {
            if !plan.iter().any(|(known, _state)| *known == edit.path) {
                plan.push((edit.path.clone(), kept.project(&edit.path, false)));
            }
        }
        plan
    }

    #[must_use]
    pub fn restore_plan_to_turn(&self, turn_id: u64) -> Vec<(String, FileState)> {
        if !self.has_turn(turn_id) {
            return Vec::new();
        }
        self.event_index_of_turn(turn_id)
            .map(|index| self.restore_plan(index))
            .unwrap_or_default()
    }

    fn edits_for(&self, path: &str) -> Arc<Vec<&'a Edit>> {
        let cached = self.edits.borrow().get(path).cloned();
        if let Some(cached) = cached {
            return cached;
        }
        let computed: Arc<Vec<&'a Edit>> = Arc::new(
            self.events
                .iter()
                .filter_map(Event::as_edit)
                .filter(|edit| edit.path == path)
                .collect(),
        );
        self.edits
            .borrow_mut()
            .insert(path.to_owned(), Arc::clone(&computed));
        computed
    }

    fn changes_of(&self, edit: &Edit) -> Changes {
        let cached = self.changes.borrow().get(&edit.seq).cloned();
        if let Some(cached) = cached {
            return cached;
        }
        let computed = Arc::new(compute_changes(edit));
        self.changes
            .borrow_mut()
            .insert(edit.seq, Arc::clone(&computed));
        computed
    }

    fn is_opaque(&self, edit: &Edit) -> bool {
        self.changes_of(edit)
            .first()
            .is_some_and(|(_ordinal, change)| change.is_opaque())
    }

    fn explicit_decisions(&self, path: &str) -> BTreeMap<RegionId, Decision> {
        let mut decisions: BTreeMap<RegionId, Decision> = BTreeMap::new();
        for event in self.events {
            let Event::Decide(decided) = event else {
                continue;
            };
            if decided.path != path || decisions.get(&decided.hunk) == Some(&Decision::Revert) {
                continue;
            }
            decisions.insert(
                decided.hunk,
                if decided.keep {
                    Decision::Keep
                } else {
                    Decision::Revert
                },
            );
        }
        decisions
    }

    fn applied(&self, path: &str, only_kept: bool) -> BTreeSet<RegionId> {
        let effective = self.effective(path);
        let mut applied = BTreeSet::new();
        for (region_id, deps) in self.hunk_order(path) {
            let decision = effective
                .get(&region_id)
                .copied()
                .unwrap_or(Decision::Pending);
            if decision == Decision::Revert || (only_kept && decision != Decision::Keep) {
                continue;
            }
            if deps.iter().all(|dep| applied.contains(dep)) {
                applied.insert(region_id);
            }
        }
        applied
    }

    fn applied_before(&self, path: &str, position: usize) -> BTreeSet<RegionId> {
        let effective = self.effective(path);
        let mut applied = BTreeSet::new();
        for edit in self.edits_for(path).iter().take(position) {
            for (ordinal, _change) in self.changes_of(edit).iter() {
                let region_id = RegionId::new(edit.seq, *ordinal);
                if effective.get(&region_id) == Some(&Decision::Revert) {
                    continue;
                }
                if edit
                    .deps_of(*ordinal)
                    .iter()
                    .all(|dep| applied.contains(dep))
                {
                    applied.insert(region_id);
                }
            }
        }
        applied
    }

    fn applied_barriers(&self, path: &str, applied: &BTreeSet<RegionId>) -> BTreeSet<RegionId> {
        self.edits_for(path)
            .iter()
            .filter(|edit| self.is_opaque(edit))
            .map(|edit| RegionId::new(edit.seq, 0))
            .filter(|region_id| applied.contains(region_id))
            .collect()
    }

    fn reconstruct(&self, path: &str, applied: &BTreeSet<RegionId>) -> FileState {
        let edits = self.edits_for(path);
        let Some(first) = edits.first() else {
            return self.original(path);
        };
        let reference = reference_state(&edits);
        let mut result = first.before.clone();
        for edit in edits.iter() {
            let changes = self.changes_of(edit);
            let here: Vec<&(usize, Change)> = changes
                .iter()
                .filter(|(ordinal, _change)| applied.contains(&RegionId::new(edit.seq, *ordinal)))
                .collect();
            if here.is_empty() {
                continue;
            }
            if self.is_opaque(edit) {
                result = edit.after.clone();
                continue;
            }
            let mut lines = lines_of(&result);
            let hunks: Vec<&Region> = here
                .iter()
                .filter_map(|(_ordinal, change)| change.as_text())
                .collect();
            splice(&mut lines, &lines_of(&edit.before), &hunks);
            result = reencode(&lines.concat(), &reference);
        }
        result
    }

    fn reconstruct_with_prov(
        &self,
        path: &str,
        applied: &BTreeSet<RegionId>,
    ) -> (Vec<String>, Vec<Option<RegionId>>) {
        let edits = self.edits_for(path);
        let mut result = edits
            .first()
            .map(|edit| lines_of(&edit.before))
            .unwrap_or_default();
        let mut prov: Vec<Option<RegionId>> = vec![None; result.len()];
        for edit in edits.iter() {
            let changes = self.changes_of(edit);
            let here: Vec<(RegionId, &Change)> = changes
                .iter()
                .map(|(ordinal, change)| (RegionId::new(edit.seq, *ordinal), change))
                .filter(|(region_id, _change)| applied.contains(region_id))
                .collect();
            if here.is_empty() {
                continue;
            }
            if self.is_opaque(edit) {
                result = lines_of(&edit.after);
                prov = vec![Some(RegionId::new(edit.seq, 0)); result.len()];
                continue;
            }
            let hunks: Vec<(RegionId, &Region)> = here
                .iter()
                .filter_map(|(region_id, change)| {
                    change.as_text().map(|region| (*region_id, region))
                })
                .collect();
            splice_with_prov(&mut result, &mut prov, &lines_of(&edit.before), &hunks);
        }
        (result, prov)
    }
}
