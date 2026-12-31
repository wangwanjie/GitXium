//! Which rows of a list are selected, however they are selected: by mouse, by keyboard or all at once. The list says
//! which rows it shows; what is meant by a row is its ID, so that rows may move and appear twice.

use std::{collections::HashSet, hash::Hash};

use gpui_kit::{App, Modifiers};

/// A row where it is shown. Several rows may stand for the same thing.
pub trait Row: Clone + PartialEq {
    type Id: Clone + Eq + Hash;

    fn id(&self) -> &Self::Id;
}

pub struct Selection<R: Row> {
    chosen: HashSet<R::Id>,
    /// Where a range starts.
    anchor: Option<R>,
    /// Where the keyboard goes on from.
    cursor: Option<R>,
}

impl<R: Row> Default for Selection<R> {
    fn default() -> Self {
        Self {
            chosen: HashSet::new(),
            anchor: None,
            cursor: None,
        }
    }
}

impl<R: Row> Selection<R> {
    pub fn contains(&self, id: &R::Id) -> bool {
        self.chosen.contains(id)
    }

    pub fn is_empty(&self) -> bool {
        self.chosen.is_empty()
    }

    pub fn len(&self) -> usize {
        self.chosen.len()
    }

    pub fn ids(&self) -> impl Iterator<Item = &R::Id> {
        self.chosen.iter()
    }

    /// Where a range starts.
    pub fn anchor(&self) -> Option<&R> {
        self.anchor.as_ref()
    }

    pub fn cursor(&self) -> Option<&R> {
        self.cursor.as_ref()
    }

    /// Selects one row and nothing else.
    pub fn select(&mut self, row: R) {
        self.chosen = HashSet::from([row.id().clone()]);
        self.anchor = Some(row.clone());
        self.cursor = Some(row);
    }

    /// Adds a row, or takes it out again.
    pub fn toggle(&mut self, row: R) {
        if !self.chosen.remove(row.id()) {
            self.chosen.insert(row.id().clone());
        }
        self.anchor = Some(row.clone());
        self.cursor = Some(row);
    }

    /// Adds several rows at once, or takes them out again if all of them were selected.
    pub fn toggle_all(&mut self, rows: &[R]) {
        if rows.iter().all(|row| self.chosen.contains(row.id())) {
            for row in rows {
                self.chosen.remove(row.id());
            }
        } else {
            self.chosen.extend(rows.iter().map(|row| row.id().clone()));
        }
        self.anchor = rows.first().cloned();
        self.cursor = rows.last().cloned();
    }

    /// Selects everything from where the range starts to this row.
    pub fn extend(&mut self, row: R, shown: &[R]) {
        let place = |wanted: &R| shown.iter().position(|row| row == wanted);
        let start = self.anchor.as_ref().and_then(place);
        let (Some(start), Some(end)) = (start, place(&row)) else {
            self.select(row);
            return;
        };
        let range = &shown[start.min(end)..=start.max(end)];
        self.chosen = range.iter().map(|row| row.id().clone()).collect();
        self.cursor = Some(row);
    }

    /// What a click does: alone it selects, with the primary key it toggles, with Shift it selects a range.
    pub fn click(&mut self, row: R, modifiers: Modifiers, shown: impl FnOnce() -> Vec<R>, cx: &App) {
        if modifiers.shift {
            self.extend(row, &shown());
        } else if modifiers.secondary(cx) {
            self.toggle(row);
        } else {
            self.select(row);
        }
    }

    /// Goes to the neighbour of the current row, or begins at the near end of the list. With `extend` the range grows
    /// or shrinks by it.
    pub fn step(&mut self, forward: bool, extend: bool, shown: &[R]) {
        let current = self.cursor.as_ref();
        let current = current.and_then(|cursor| shown.iter().position(|row| row == cursor));
        let last = shown.len().saturating_sub(1);
        let next = match current {
            Some(ix) if forward => (ix + 1).min(last),
            Some(ix) => ix.saturating_sub(1),
            None if forward => 0,
            None => last,
        };
        self.go_to(next, extend, shown);
    }

    /// Goes to the first or last row.
    pub fn jump(&mut self, last: bool, extend: bool, shown: &[R]) {
        self.go_to(
            if last { shown.len().saturating_sub(1) } else { 0 },
            extend,
            shown,
        );
    }

    fn go_to(&mut self, ix: usize, extend: bool, shown: &[R]) {
        let Some(row) = shown.get(ix).cloned() else {
            return;
        };
        if extend {
            self.extend(row, shown);
        } else {
            self.select(row);
        }
    }

    pub fn select_all(&mut self, shown: &[R]) {
        self.chosen = shown.iter().map(|row| row.id().clone()).collect();
        self.anchor = shown.first().cloned();
    }

    pub fn invert(&mut self, shown: &[R]) {
        let rest = shown.iter().map(R::id).filter(|id| !self.chosen.contains(id));
        self.chosen = rest.cloned().collect();
        self.anchor = None;
    }

    /// Returns whether there was something to clear. The keyboard still goes on from the same row.
    pub fn clear(&mut self) -> bool {
        self.anchor = None;
        !std::mem::take(&mut self.chosen).is_empty()
    }

    /// Takes out what the condition does not hold for.
    pub fn retain(&mut self, keep: impl Fn(&R::Id) -> bool) {
        self.chosen.retain(keep);
    }

    /// Drops what is not shown any more: commands must not reach what cannot be seen. Returns whether the selection
    /// has changed.
    pub fn prune(&mut self, shown: &[R]) -> bool {
        let before = self.chosen.len();
        let ids: HashSet<&R::Id> = shown.iter().map(R::id).collect();
        self.chosen.retain(|id| ids.contains(id));
        // A row that has gone may still be shown in another place
        for row in [&mut self.anchor, &mut self.cursor] {
            if let Some(gone) = row.take_if(|row| !shown.contains(row)) {
                *row = shown.iter().find(|row| row.id() == gone.id()).cloned();
            }
        }
        self.chosen.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A place and what is shown there.
    #[derive(Debug, Clone, PartialEq)]
    struct Shown(u8, &'static str);

    impl Row for Shown {
        type Id = &'static str;

        fn id(&self) -> &&'static str {
            &self.1
        }
    }

    /// `a` is shown twice.
    const ROWS: [Shown; 5] = [
        Shown(0, "a"),
        Shown(1, "x"),
        Shown(1, "a"),
        Shown(1, "b"),
        Shown(2, "c"),
    ];

    fn chosen(selection: &Selection<Shown>) -> Vec<&'static str> {
        let mut all: Vec<_> = selection.chosen.iter().copied().collect();
        all.sort_unstable();
        all
    }

    #[test]
    fn a_range_starts_at_the_row_that_was_clicked_and_not_at_its_twin() {
        let mut selection = Selection::default();
        selection.select(ROWS[2].clone());
        selection.extend(ROWS[3].clone(), &ROWS);
        assert_eq!(chosen(&selection), ["a", "b"]);
        selection.extend(ROWS[0].clone(), &ROWS);
        assert_eq!(chosen(&selection), ["a", "x"]);
        // Nothing to start from
        selection.clear();
        selection.extend(ROWS[4].clone(), &ROWS);
        assert_eq!(chosen(&selection), ["c"]);
    }

    #[test]
    fn toggling_reaches_both_places_of_a_row() {
        let mut selection = Selection::default();
        selection.toggle(ROWS[0].clone());
        selection.toggle(ROWS[3].clone());
        assert_eq!(chosen(&selection), ["a", "b"]);
        selection.toggle(ROWS[2].clone());
        assert_eq!(chosen(&selection), ["b"]);
    }

    #[test]
    fn the_keyboard_stops_at_the_ends() {
        let mut selection = Selection::default();
        selection.step(false, false, &ROWS);
        assert_eq!(selection.cursor(), Some(&ROWS[4]));
        selection.step(true, false, &ROWS);
        assert_eq!(selection.cursor(), Some(&ROWS[4]));
        selection.step(false, true, &ROWS);
        selection.step(false, true, &ROWS);
        assert_eq!(chosen(&selection), ["a", "b", "c"]);
        selection.step(true, true, &ROWS);
        assert_eq!(chosen(&selection), ["b", "c"]);
        assert!(selection.clear());
        assert!(!selection.clear());
        selection.step(true, false, &ROWS);
        assert_eq!(chosen(&selection), ["c"]);
        selection.step(true, false, &[]);
        assert_eq!(chosen(&selection), ["c"]);
        Selection::<Shown>::default().step(true, true, &[]);
    }

    #[test]
    fn the_keyboard_reaches_both_ends_at_once() {
        let mut selection = Selection::default();
        selection.jump(true, false, &ROWS);
        assert_eq!(chosen(&selection), ["c"]);
        selection.jump(false, false, &ROWS);
        assert_eq!(selection.cursor(), Some(&ROWS[0]));
        selection.select(ROWS[3].clone());
        selection.jump(true, true, &ROWS);
        assert_eq!(chosen(&selection), ["b", "c"]);
        // The other way the range still starts at the same row
        selection.jump(false, true, &ROWS);
        assert_eq!(chosen(&selection), ["a", "b", "x"]);
        Selection::<Shown>::default().jump(true, true, &[]);
    }

    #[test]
    fn everything_and_the_opposite_only_mean_what_is_shown() {
        let mut selection = Selection::default();
        selection.select_all(&ROWS[..3]);
        assert_eq!(chosen(&selection), ["a", "x"]);
        selection.invert(&ROWS);
        assert_eq!(chosen(&selection), ["b", "c"]);
        selection.invert(&ROWS[..4]);
        assert_eq!(chosen(&selection), ["a", "x"]);
    }

    #[test]
    fn hidden_rows_are_not_selected() {
        let mut selection = Selection::default();
        selection.select(ROWS[0].clone());
        selection.toggle(ROWS[4].clone());
        selection.toggle(ROWS[2].clone());
        selection.toggle(ROWS[2].clone());
        assert!(selection.prune(&ROWS[..4]));
        assert_eq!(chosen(&selection), ["a"]);
        // Its other place takes over
        assert!(!selection.prune(&ROWS[..1]));
        assert_eq!(selection.cursor(), Some(&ROWS[0]));
        assert!(selection.prune(&[]));
        assert!(selection.is_empty() && selection.cursor().is_none());
    }
}
