//! Bounded undo/redo history for [`TreeDocument`] edits.
//!
//! The history stores whole-document snapshots. Documents are small
//! (a family tree rarely exceeds a few thousand people) and snapshots keep
//! every mutation — including compound ones such as "add child and link the
//! partner as the other parent" — trivially reversible without per-operation
//! inverse logic.
//!
//! Every distinct document state is tagged with a *generation*. Saving
//! remembers the current generation, so the unsaved-changes indicator is
//! simply "current generation != saved generation": undoing back to the
//! saved state clears it and redoing away from it sets it again.

use std::collections::{BTreeMap, VecDeque};

use crate::model::{PersonId, TreeDocument};

/// Default number of undo steps kept.
pub const DEFAULT_HISTORY_CAPACITY: usize = 100;

#[derive(Debug, Clone)]
struct Entry {
    doc: TreeDocument,
    selection: Option<PersonId>,
    generation: u64,
}

/// What the most recent [`History::record`] discarded, kept so that
/// [`History::drop_last_if_unchanged`] can put it back.
#[derive(Debug, Clone, Default)]
struct Discarded {
    redo: Vec<Entry>,
    evicted: Option<Entry>,
}

/// Result of an undo or redo: the document to show and the selection to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Restored {
    pub doc: TreeDocument,
    pub selection: Option<PersonId>,
}

/// Bounded undo/redo stacks plus saved-state tracking.
#[derive(Debug, Clone)]
pub struct History {
    undo: VecDeque<Entry>,
    redo: Vec<Entry>,
    capacity: usize,
    /// Generation of the document state currently shown.
    generation: u64,
    /// Source of fresh generation numbers; never reused.
    next_generation: u64,
    /// Generation that was last saved (or opened). `None` = never matches.
    saved_generation: Option<u64>,
    /// Set by `record` while its step is still the newest one; cleared by
    /// undo/redo. Lets a no-op step be withdrawn without losing anything.
    last_discarded: Option<Discarded>,
}

impl Default for History {
    fn default() -> Self {
        Self::new(DEFAULT_HISTORY_CAPACITY)
    }
}

impl History {
    /// Creates an empty history keeping at most `capacity` undo steps
    /// (minimum 1). The current state counts as saved.
    pub fn new(capacity: usize) -> Self {
        Self {
            undo: VecDeque::new(),
            redo: Vec::new(),
            capacity: capacity.max(1),
            generation: 0,
            next_generation: 1,
            saved_generation: Some(0),
            last_discarded: None,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Whether the current state differs from the last saved state.
    pub fn is_modified(&self) -> bool {
        self.saved_generation != Some(self.generation)
    }

    /// Marks the current state as saved.
    pub fn mark_saved(&mut self) {
        self.saved_generation = Some(self.generation);
    }

    /// Marks the current state as not saved anywhere, e.g. a tree imported
    /// from another format. It stays modified until the next save, even
    /// after undoing back to it.
    pub fn mark_unsaved(&mut self) {
        self.saved_generation = None;
    }

    /// Forgets all steps; the current state becomes the saved state.
    /// Used when a document is created or opened.
    pub fn reset(&mut self) {
        *self = Self::new(self.capacity);
    }

    /// Applies Save As reference changes without creating an edit or changing
    /// the meaning of a snapshot. Historical-only assets stay at their source.
    pub fn remap_portraits(&mut self, paths: &BTreeMap<String, String>) {
        let discarded = self.last_discarded.iter_mut();
        for entry in self
            .undo
            .iter_mut()
            .chain(&mut self.redo)
            .chain(discarded.flat_map(|d| d.redo.iter_mut().chain(&mut d.evicted)))
        {
            entry.doc.remap_portraits(paths);
        }
    }

    /// Finalizes a step that can no longer be withdrawn as a no-op.
    /// Returns whether history lost snapshots that could still own assets.
    pub fn finish_step(&mut self) -> bool {
        self.last_discarded
            .take()
            .is_some_and(|d| d.evicted.is_some() || !d.redo.is_empty())
    }

    pub(crate) fn snapshots(&self) -> impl Iterator<Item = &TreeDocument> {
        self.undo
            .iter()
            .chain(&self.redo)
            .chain(
                self.last_discarded
                    .iter()
                    .flat_map(|d| d.redo.iter().chain(&d.evicted)),
            )
            .map(|entry| &entry.doc)
    }

    fn fresh_generation(&mut self) -> u64 {
        let g = self.next_generation;
        self.next_generation += 1;
        g
    }

    /// Records that the document is about to change (or just changed) away
    /// from `before`, which was shown with `selection`. Clears redo and drops
    /// the oldest step when over capacity; both are remembered until the next
    /// history operation so [`Self::drop_last_if_unchanged`] can restore them.
    pub fn record(&mut self, before: TreeDocument, selection: Option<PersonId>) {
        let redo = std::mem::take(&mut self.redo);
        self.undo.push_back(Entry {
            doc: before,
            selection,
            generation: self.generation,
        });
        // Capacity is at least 1 and the bound holds before each push, so at
        // most one entry is evicted here.
        let evicted = if self.undo.len() > self.capacity {
            self.undo.pop_front()
        } else {
            None
        };
        self.last_discarded = Some(Discarded { redo, evicted });
        self.generation = self.fresh_generation();
    }

    /// Removes the most recent step if `current` is identical to the state
    /// it would restore — e.g. a text edit that was typed and then erased.
    /// Only applies while that step is the one most recently recorded (no
    /// undo/redo since). The generation reverts, and the redo steps and any
    /// oldest step that recording discarded are restored, so withdrawing the
    /// step leaves the history exactly as it was before it was recorded.
    /// Returns true if a step was dropped.
    pub fn drop_last_if_unchanged(&mut self, current: &TreeDocument) -> bool {
        if self.last_discarded.is_none() || self.undo.back().is_none_or(|e| e.doc != *current) {
            return false;
        }
        let discarded = self.last_discarded.take().expect("checked above");
        let e = self.undo.pop_back().expect("checked above");
        self.generation = e.generation;
        if let Some(old) = discarded.evicted {
            self.undo.push_front(old);
        }
        self.redo = discarded.redo;
        true
    }

    /// Steps back. `current`/`selection` describe the state being left so it
    /// can be redone. Returns `None` when there is nothing to undo.
    pub fn undo(&mut self, current: TreeDocument, selection: Option<PersonId>) -> Option<Restored> {
        let entry = self.undo.pop_back()?;
        self.last_discarded = None;
        self.redo.push(Entry {
            doc: current,
            selection,
            generation: self.generation,
        });
        Some(self.restore(entry, selection))
    }

    /// Steps forward again after an undo. Returns `None` when there is
    /// nothing to redo.
    pub fn redo(&mut self, current: TreeDocument, selection: Option<PersonId>) -> Option<Restored> {
        let entry = self.redo.pop()?;
        self.last_discarded = None;
        self.undo.push_back(Entry {
            doc: current,
            selection,
            generation: self.generation,
        });
        // Redo never grows past capacity in practice (it only re-pushes
        // what undo popped), but keep the bound strict anyway.
        while self.undo.len() > self.capacity {
            self.undo.pop_front();
        }
        Some(self.restore(entry, selection))
    }

    fn restore(&mut self, entry: Entry, current_selection: Option<PersonId>) -> Restored {
        self.generation = entry.generation;
        let selection = resolve_selection(&entry.doc, entry.selection, current_selection);
        Restored {
            doc: entry.doc,
            selection,
        }
    }
}

/// Chooses the selection after switching to `doc`: the selection recorded
/// with that state if the person exists, else the current selection if it
/// still exists, else nothing.
pub fn resolve_selection(
    doc: &TreeDocument,
    recorded: Option<PersonId>,
    current: Option<PersonId>,
) -> Option<PersonId> {
    recorded
        .filter(|id| doc.contains(*id))
        .or_else(|| current.filter(|id| doc.contains(*id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::PersonData;

    /// Applies `f` to `doc`, recording the previous state in `h`.
    fn edit<R>(
        h: &mut History,
        doc: &mut TreeDocument,
        sel: Option<PersonId>,
        f: impl FnOnce(&mut TreeDocument) -> R,
    ) -> R {
        let before = doc.clone();
        let r = f(doc);
        h.record(before, sel);
        r
    }

    fn undo(h: &mut History, doc: &mut TreeDocument, sel: &mut Option<PersonId>) -> bool {
        match h.undo(doc.clone(), *sel) {
            Some(r) => {
                *doc = r.doc;
                *sel = r.selection;
                true
            }
            None => false,
        }
    }

    fn redo(h: &mut History, doc: &mut TreeDocument, sel: &mut Option<PersonId>) -> bool {
        match h.redo(doc.clone(), *sel) {
            Some(r) => {
                *doc = r.doc;
                *sel = r.selection;
                true
            }
            None => false,
        }
    }

    #[test]
    fn fresh_history_is_clean_and_empty() {
        let h = History::default();
        assert_eq!(h.capacity(), DEFAULT_HISTORY_CAPACITY);
        assert!(!h.can_undo());
        assert!(!h.can_redo());
        assert!(!h.is_modified());
        assert_eq!(History::new(0).capacity(), 1);
    }

    #[test]
    fn undo_and_redo_round_trip_every_mutation_kind() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let mut sel = None;
        let mut states = vec![doc.clone()];

        let a = edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        states.push(doc.clone());
        sel = Some(a);
        let p = edit(&mut h, &mut doc, sel, |d| {
            d.add_parent(a, PersonData::named("P"))
        })
        .unwrap();
        states.push(doc.clone());
        let q = edit(&mut h, &mut doc, sel, |d| {
            d.add_partner(p, PersonData::named("Q"))
        })
        .unwrap();
        states.push(doc.clone());
        edit(&mut h, &mut doc, sel, |d| d.link_parent(q, a)).unwrap();
        states.push(doc.clone());
        let c = edit(&mut h, &mut doc, sel, |d| {
            d.add_child(a, PersonData::named("C"))
        })
        .unwrap();
        states.push(doc.clone());
        edit(&mut h, &mut doc, sel, |d| {
            d.update_person(c, PersonData::named("Renamed"))
        })
        .unwrap();
        states.push(doc.clone());
        assert!(edit(&mut h, &mut doc, sel, |d| d.unlink_parent(q, a)));
        states.push(doc.clone());
        assert!(edit(&mut h, &mut doc, sel, |d| d.unlink_partners(p, q)));
        states.push(doc.clone());
        edit(&mut h, &mut doc, sel, |d| d.link_partners(p, q)).unwrap();
        states.push(doc.clone());
        edit(&mut h, &mut doc, sel, |d| d.delete_person(p)).unwrap();
        states.push(doc.clone());

        let last = states.len() - 1;
        for i in (0..last).rev() {
            assert!(undo(&mut h, &mut doc, &mut sel));
            assert_eq!(doc, states[i], "undo to state {i}");
        }
        assert!(!undo(&mut h, &mut doc, &mut sel));
        for (i, state) in states.iter().enumerate().skip(1) {
            assert!(redo(&mut h, &mut doc, &mut sel));
            assert_eq!(doc, *state, "redo to state {i}");
        }
        assert!(!redo(&mut h, &mut doc, &mut sel));
    }

    #[test]
    fn new_edit_clears_redo() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let mut sel = None;
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("B"))
        })
        .unwrap();
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert!(h.can_redo());
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("C"))
        })
        .unwrap();
        assert!(!h.can_redo());
        assert!(!redo(&mut h, &mut doc, &mut sel));
        assert_eq!(h.undo_len(), 2);
    }

    #[test]
    fn capacity_drops_oldest_steps() {
        let mut h = History::new(3);
        let mut doc = TreeDocument::new();
        let mut sel = None;
        for i in 0..5 {
            edit(&mut h, &mut doc, sel, |d| {
                d.add_person(PersonData::named(format!("P{i}")))
            })
            .unwrap();
        }
        assert_eq!(h.undo_len(), 3);
        let mut undone = 0;
        while undo(&mut h, &mut doc, &mut sel) {
            undone += 1;
        }
        assert_eq!(undone, 3);
        // Oldest two additions are permanent.
        assert_eq!(doc.len(), 2);
        assert_eq!(h.redo_len(), 3);
        while redo(&mut h, &mut doc, &mut sel) {}
        assert_eq!(doc.len(), 5);
        assert_eq!(h.undo_len(), 3);
    }

    #[test]
    fn default_capacity_is_one_hundred_steps() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        for i in 0..150 {
            edit(&mut h, &mut doc, None, |d| {
                d.add_person(PersonData::named(format!("P{i}")))
            })
            .unwrap();
        }
        assert_eq!(h.undo_len(), 100);
    }

    #[test]
    fn modified_tracks_saved_generation_through_undo_redo() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let mut sel = None;
        assert!(!h.is_modified());
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        assert!(h.is_modified());
        h.mark_saved();
        assert!(!h.is_modified());

        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("B"))
        })
        .unwrap();
        assert!(h.is_modified());
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert!(
            !h.is_modified(),
            "undo back to the saved state clears modified"
        );
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert!(h.is_modified(), "undo past the saved state is a change");
        assert!(redo(&mut h, &mut doc, &mut sel));
        assert!(!h.is_modified());
        assert!(redo(&mut h, &mut doc, &mut sel));
        assert!(
            h.is_modified(),
            "redo away from the saved state returns modified"
        );
    }

    #[test]
    fn saved_state_lost_after_divergent_edit_stays_modified() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let mut sel = None;
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        h.mark_saved();
        assert!(undo(&mut h, &mut doc, &mut sel));
        // New edit discards the redo branch containing the saved state.
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("Z"))
        })
        .unwrap();
        assert!(h.is_modified());
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert!(h.is_modified(), "the empty doc was never saved");
    }

    #[test]
    fn saved_state_evicted_by_capacity_stays_modified() {
        let mut h = History::new(2);
        let mut doc = TreeDocument::new();
        let mut sel = None;
        for i in 0..4 {
            edit(&mut h, &mut doc, sel, |d| {
                d.add_person(PersonData::named(format!("P{i}")))
            })
            .unwrap();
        }
        while undo(&mut h, &mut doc, &mut sel) {}
        assert!(
            h.is_modified(),
            "initial saved state is no longer reachable"
        );
    }

    #[test]
    fn mark_unsaved_keeps_state_modified_until_saved() {
        let mut h = History::default();
        h.mark_unsaved();
        assert!(h.is_modified());
        let d = TreeDocument::new();
        h.record(d.clone(), None);
        let back = h.undo(d.clone(), None).unwrap();
        assert_eq!(back.doc, d);
        assert!(h.is_modified(), "undo back to the unsaved import");
        h.mark_saved();
        assert!(!h.is_modified());
    }

    #[test]
    fn reset_clears_steps_and_marks_saved() {
        let mut h = History::new(7);
        let mut doc = TreeDocument::new();
        edit(&mut h, &mut doc, None, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        h.reset();
        assert!(!h.can_undo());
        assert!(!h.can_redo());
        assert!(!h.is_modified());
        assert_eq!(h.capacity(), 7);
    }

    #[test]
    fn drop_last_if_unchanged_reverts_noop_step() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let a = edit(&mut h, &mut doc, None, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        h.mark_saved();
        // Begin a text edit, type, then erase back to the original.
        h.record(doc.clone(), Some(a));
        doc.person_data_mut(a).unwrap().name.push('x');
        assert!(h.is_modified());
        assert!(!h.drop_last_if_unchanged(&doc));
        doc.person_data_mut(a).unwrap().name.pop();
        assert!(h.drop_last_if_unchanged(&doc));
        assert!(!h.is_modified());
        assert_eq!(h.undo_len(), 1);
    }

    #[test]
    fn dropping_noop_step_restores_redo() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let mut sel = None;
        let a = edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("B"))
        })
        .unwrap();
        let with_b = doc.clone();
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert_eq!(h.redo_len(), 1);
        // Undo, then type a char and erase it before blurring.
        h.record(doc.clone(), Some(a));
        assert!(!h.can_redo());
        doc.person_data_mut(a).unwrap().name.push('x');
        doc.person_data_mut(a).unwrap().name.pop();
        assert!(h.drop_last_if_unchanged(&doc));
        assert_eq!(h.redo_len(), 1, "redo survives a no-op session");
        assert_eq!(h.undo_len(), 1);
        assert!(redo(&mut h, &mut doc, &mut sel));
        assert_eq!(doc, with_b);
    }

    #[test]
    fn dropping_noop_step_restores_evicted_oldest_step() {
        let mut h = History::new(2);
        let mut doc = TreeDocument::new();
        let mut sel = None;
        let start = doc.clone();
        let a = edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("B"))
        })
        .unwrap();
        assert_eq!(h.undo_len(), 2);
        h.record(doc.clone(), Some(a));
        assert_eq!(h.undo_len(), 2, "full: the oldest step was evicted");
        assert!(h.drop_last_if_unchanged(&doc));
        assert_eq!(h.undo_len(), 2);
        while undo(&mut h, &mut doc, &mut sel) {}
        assert_eq!(doc, start, "evicted step was restored");
        assert!(!h.is_modified());
    }

    #[test]
    fn drop_last_only_applies_to_the_newest_recorded_step() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let mut sel = None;
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("A"))
        })
        .unwrap();
        edit(&mut h, &mut doc, sel, |d| {
            d.add_person(PersonData::named("B"))
        })
        .unwrap();
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert!(redo(&mut h, &mut doc, &mut sel));
        // Top undo entry's doc differs from current anyway, but even after an
        // undo/redo the stash is gone, so nothing is ever dropped.
        let top = doc.clone();
        assert!(!h.drop_last_if_unchanged(&top));
        assert_eq!(h.undo_len(), 1);
        assert_eq!(h.redo_len(), 1);
    }

    #[test]
    fn undo_restores_recorded_selection_or_falls_back() {
        let mut h = History::default();
        let mut doc = TreeDocument::new();
        let a = doc.add_person(PersonData::named("A")).unwrap();
        let mut sel = Some(a);
        // Add a child of A; the new child becomes selected.
        let c = edit(&mut h, &mut doc, sel, |d| {
            d.add_child(a, PersonData::named("C"))
        })
        .unwrap();
        sel = Some(c);
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert!(!doc.contains(c));
        assert_eq!(sel, Some(a), "selected child vanished; back to A");
        assert!(redo(&mut h, &mut doc, &mut sel));
        assert_eq!(sel, Some(c), "redo reselects the re-created child");

        // Delete the selected person, then undo the delete.
        let before_sel = sel;
        edit(&mut h, &mut doc, before_sel, |d| d.delete_person(c)).unwrap();
        sel = None;
        assert!(undo(&mut h, &mut doc, &mut sel));
        assert_eq!(sel, Some(c), "undoing a delete reselects the person");
        assert!(redo(&mut h, &mut doc, &mut sel));
        assert_eq!(sel, None, "person deleted again; nothing to fall back to");
    }

    #[test]
    fn resolve_selection_prefers_recorded_then_current() {
        let mut doc = TreeDocument::new();
        let a = doc.add_person(PersonData::named("A")).unwrap();
        let b = doc.add_person(PersonData::named("B")).unwrap();
        let gone = PersonId(99);
        assert_eq!(resolve_selection(&doc, Some(a), Some(b)), Some(a));
        assert_eq!(resolve_selection(&doc, Some(gone), Some(b)), Some(b));
        assert_eq!(resolve_selection(&doc, None, Some(b)), Some(b));
        assert_eq!(resolve_selection(&doc, Some(gone), Some(gone)), None);
        assert_eq!(resolve_selection(&doc, None, None), None);
    }
}
