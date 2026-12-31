//! Selecting several commits, by mouse and keyboard, and the commands for them.

use std::collections::BTreeMap;

use gitxium_core::sequence::MAX_SEQUENCE;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::PopupMenu,
    },
    div,
    prelude::FluentBuilder as _,
};

use super::HistoryView;
use crate::{
    actions::{
        item, perform,
        registry::{self, Command},
        scene::Scene,
        target::{Object, Target},
    },
    state::CommitList,
};

/// Selected commits by their position in the commit list. Empty while only the focused commit is selected.
#[derive(Default)]
pub(super) struct Marks {
    commits: BTreeMap<usize, String>,
    /// Where a range starts.
    anchor: Option<usize>,
}

impl Marks {
    pub fn contains(&self, ix: usize) -> bool {
        self.commits.contains_key(&ix)
    }

    pub fn len(&self) -> usize {
        self.commits.len()
    }

    /// The last marked position, which a refreshed list has to reach.
    pub fn last(&self) -> Option<usize> {
        self.commits.keys().next_back().copied()
    }

    /// Returns whether there was a selection to drop.
    pub fn clear(&mut self) -> bool {
        let had = !self.commits.is_empty();
        *self = Self::default();
        had
    }

    /// Follows the focused commit from its old to its new position after commits appeared above it. Whatever is not
    /// found there is no longer selected.
    pub fn shift(&mut self, before: Option<usize>, after: Option<usize>, list: &CommitList) {
        if self.commits.is_empty() {
            self.anchor = None;
            return;
        }
        let (Some(before), Some(after)) = (before, after) else {
            self.clear();
            return;
        };
        let moved = |ix: usize| (ix + after).checked_sub(before);
        self.commits = std::mem::take(&mut self.commits)
            .into_iter()
            .filter_map(|(ix, id)| Some((moved(ix)?, id)))
            .filter(|(ix, id)| list.id(*ix).as_ref() == Some(id))
            .collect();
        self.anchor = self.anchor.and_then(moved);
        self.settle();
    }

    /// Drops commits that a search has hidden: commands must not reach what cannot be seen.
    pub fn retain(&mut self, visible: impl Fn(usize) -> bool) {
        self.commits.retain(|ix, _| visible(*ix));
        self.settle();
    }

    /// A single marked commit is an ordinary selection.
    fn settle(&mut self) {
        if self.commits.len() < 2 {
            self.clear();
        }
    }
}

impl HistoryView {
    /// A click on a row: alone it selects the commit, with the primary key it adds or removes it, with Shift it
    /// extends the selection up to it.
    pub(super) fn click_row(&mut self, row: usize, modifiers: Modifiers, cx: &mut Context<Self>) {
        if modifiers.shift {
            self.extend_to(row, cx);
        } else if modifiers.secondary(cx) {
            self.toggle_row(row, cx);
        } else {
            self.marks.clear();
            self.select_row(row, cx);
        }
    }

    fn id_at(&self, ix: usize, cx: &Context<Self>) -> Option<String> {
        self.rows(cx)?.id(ix)
    }

    fn toggle_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let (Some(ix), previous) = (self.commit_ix(row), self.selected_ix) else {
            return;
        };
        if self.marks.commits.is_empty()
            && let Some(previous) = previous
            && let Some(id) = self.id_at(previous, cx)
        {
            self.marks.commits.insert(previous, id);
        }
        if self.marks.commits.remove(&ix).is_none() {
            if self.marks.len() >= MAX_SEQUENCE {
                return;
            }
            if let Some(id) = self.id_at(ix, cx) {
                self.marks.commits.insert(ix, id);
            }
            self.marks.anchor = Some(ix);
            self.select_row(row, cx);
        } else if let Some(next) = self.marks.last()
            && let Some(row) = self.row_of_commit(next)
        {
            // The focus stays on a commit that is still selected
            if self.selected_ix == Some(ix) {
                self.select_row(row, cx);
            }
            self.marks.anchor = Some(next);
        }
        self.marks.settle();
        cx.notify();
    }

    fn extend_to(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(anchor) = self.marks.anchor.or(self.selected_ix) else {
            self.select_row(row, cx);
            return;
        };
        let Some(start) = self.row_of_commit(anchor) else {
            self.select_row(row, cx);
            return;
        };
        // More could not be replayed anyway
        let row = row.clamp(start.saturating_sub(MAX_SEQUENCE - 1), start + MAX_SEQUENCE - 1);
        let commits = (start.min(row)..=start.max(row))
            .filter_map(|row| {
                let ix = self.commit_ix(row)?;
                Some((ix, self.id_at(ix, cx)?))
            })
            .collect();
        self.marks = Marks {
            commits,
            anchor: Some(anchor),
        };
        self.select_row(row, cx);
        self.marks.settle();
    }

    /// Extends or shrinks the selection from the keyboard.
    pub(super) fn extend(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.diff.read(cx).target().is_some() {
            return;
        }
        let Some(row) = self.selected_ix.and_then(|ix| self.row_of_commit(ix)) else {
            return;
        };
        let next = if forward { row + 1 } else { row.saturating_sub(1) };
        if next < self.row_count(cx) {
            self.extend_to(next, cx);
        }
    }

    /// Takes the selection to the first or last commit, as far as a selection may reach.
    pub(super) fn extend_to_end(&mut self, last: bool, cx: &mut Context<Self>) {
        let count = self.row_count(cx);
        if count > 0 && self.diff.read(cx).target().is_none() {
            self.extend_to(if last { count - 1 } else { 0 }, cx);
        }
    }

    pub(super) fn is_selected(&self, ix: usize) -> bool {
        if self.marks.commits.is_empty() {
            self.selected_ix == Some(ix)
        } else {
            self.marks.contains(ix)
        }
    }

    /// All selected commits, or the focused one.
    pub(super) fn selected_commits(&self) -> Option<Object> {
        if self.marks.commits.is_empty() {
            return self.selected.clone().map(Object::Commit);
        }
        Some(Object::Commits(self.marks.commits.values().cloned().collect()))
    }

    /// Commands for all selected commits; `None` when the clicked one is not part of a larger selection.
    pub(super) fn selection_menu(&self, ix: usize) -> Option<impl Fn(PopupMenu, &App) -> PopupMenu + use<>> {
        let object = self.selected_commits().filter(|_| self.marks.contains(ix))?;
        let target = Target::new(&self.repo, object);
        Some(move |menu: PopupMenu, cx: &App| {
            menu.label(target.object.name())
                .item(item(&registry::CHERRY_PICK, &target, cx))
                .item(item(&registry::REVERT, &target, cx))
                .separator()
                .item(item(&registry::SQUASH, &target, cx))
                .item(item(&registry::DROP_COMMIT, &target, cx))
                .item(item(&registry::MOVE_COMMITS, &target, cx))
                .item(item(&registry::CORRECT_AUTHOR, &target, cx))
                .separator()
                .item(item(&registry::COPY_COMMIT, &target, cx))
                .item(item(&registry::COPY_MESSAGE, &target, cx))
                .item(item(&registry::EXPORT_COMMIT, &target, cx))
        })
    }

    /// The same commands as buttons, so that they can be reached without a mouse.
    pub(super) fn render_selection(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.marks.commits.is_empty() {
            return None;
        }
        let target = Target::new(&self.repo, self.selected_commits()?);
        let scene = Scene::of(Some(self.repo.read(cx)), cx);
        let button = |id: &'static str, command: &'static Command| {
            let reason = command.check(&scene, Some(&target.object)).err();
            let target = target.clone();
            Button::new(id)
                .small()
                .label(command.label())
                .disabled(reason.is_some())
                .when_some(reason, |this, reason| this.tooltip(reason))
                .on_click(move |_, window, cx| perform(command, Some(target.clone()), window, cx))
        };
        let (copy, revert) = (
            button("selection-cherry-pick", &registry::CHERRY_PICK),
            button("selection-revert", &registry::REVERT),
        );
        Some(
            h_flex()
                .id("history-selection")
                .test_support()
                .role(gpui_kit::Role::Status)
                .h_10()
                .flex_none()
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .text_sm()
                .child(div().flex_1().min_w_0().truncate().child(target.object.name()))
                .child(copy)
                .child(revert)
                .child(
                    Button::new("selection-clear")
                        .small()
                        .ghost()
                        .label(t!("app.history.clear_selection"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.marks.clear();
                            this.focus.focus(window, cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::history::layout;
    use gitxium_core::{graph::GraphBuilder, history::Commit};

    /// A full ID for a short name.
    fn id(name: &str) -> String {
        let digits: String = name.bytes().map(|byte| format!("{byte:02x}")).collect();
        format!("{digits:0<40}")
    }

    fn list(ids: &[&str]) -> CommitList {
        let mut list = CommitList::default();
        let commits = ids
            .iter()
            .map(|name| Commit {
                id: id(name),
                parents: vec![],
                author: "a".into(),
                email: "a".into(),
                time: 0,
                subject: String::new(),
            })
            .collect();
        list.push(layout(&mut GraphBuilder::new(), None, commits));
        list
    }

    fn marks(entries: &[(usize, &str)]) -> Marks {
        Marks {
            commits: entries.iter().map(|(ix, name)| (*ix, id(name))).collect(),
            anchor: Some(entries[0].0),
        }
    }

    #[test]
    fn a_selection_follows_its_commits() {
        let mut moved = marks(&[(0, "a"), (2, "c")]);
        moved.shift(Some(2), Some(3), &list(&["new", "a", "b", "c"]));
        assert_eq!(moved.commits.keys().copied().collect::<Vec<_>>(), [1, 3]);
        assert_eq!(moved.anchor, Some(1));
        // One of the two was rewritten, so what is left is an ordinary selection
        moved.shift(Some(3), Some(3), &list(&["new", "A", "b", "c"]));
        assert_eq!(moved.len(), 0);
        let mut gone = marks(&[(0, "a"), (1, "b")]);
        gone.shift(Some(1), None, &list(&["x"]));
        assert_eq!(gone.len(), 0);
    }

    #[test]
    fn hidden_commits_are_not_selected() {
        let mut marks = marks(&[(0, "a"), (1, "b"), (2, "c")]);
        marks.retain(|ix| ix != 1);
        assert_eq!(marks.len(), 2);
        marks.retain(|ix| ix == 0);
        assert_eq!(marks.len(), 0);
    }
}
