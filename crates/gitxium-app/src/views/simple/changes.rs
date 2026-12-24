//! "My changes": one list with check marks, a preview and one button to save a version.

use std::{collections::HashSet, sync::Arc};

use gitxium_core::{
    candidate::CommitScope,
    model::{ChangeKind, DiffSource, FileChange, Status},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        menu::{ContextMenuExt as _, PopupMenu, ShowContextMenu},
        resizable::{h_resizable, resizable_panel},
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems, uniform_list,
};

use crate::{
    actions::{
        Activate, LIST_CONTEXT, SelectNext, SelectPrevious, StageSelected, ToggleStage, item, items,
        keymap::is_repeat,
        registry,
        target::{FileSource, Files, Object, Target},
    },
    commands, format,
    icons::IconName,
    settings::{settings, update_settings},
    state::{RepoEvent, RepoState},
    views::{
        commit_box::CommitBox,
        common,
        conflict::ConflictView,
        diff_pane::{DiffPane, DiffTarget},
        find::{self, FindBar, FindEvent, Finder},
        list::{self, RowAnchor},
    },
};

/// Whether a file goes into the next version.
#[derive(Debug, Clone, Copy)]
pub enum Include {
    Yes,
    No,
    /// This one and nothing else.
    Only,
}

pub struct SimpleChanges {
    repo: Entity<RepoState>,
    files: Arc<Vec<FileChange>>,
    /// Files the user unticked; new files are therefore ticked by default.
    excluded: HashSet<String>,
    current: Option<String>,
    diff: Entity<DiffPane>,
    conflict: Entity<ConflictView>,
    pub commit_box: Entity<CommitBox>,
    anchor: RowAnchor,
    find: Finder,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl SimpleChanges {
    pub fn new(repo: Entity<RepoState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).readonly());
        let conflict = cx.new(|cx| ConflictView::new(repo.clone(), window, cx));
        let commit_box = cx.new(|cx| CommitBox::new(repo.clone(), window, cx));
        let subscriptions = vec![
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.subscribe(&repo, |this, _, event: &RepoEvent, cx| {
                if matches!(event, RepoEvent::Status) {
                    this.on_status(cx);
                }
            }),
        ];
        let mut this = Self {
            repo,
            files: Arc::default(),
            excluded: HashSet::new(),
            current: None,
            diff,
            conflict,
            commit_box,
            anchor: RowAnchor::default(),
            find: None,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        this.on_status(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    fn on_status(&mut self, cx: &mut Context<Self>) {
        let Some(status) = self.repo.read(cx).status() else {
            return;
        };
        let before = self.current_ix().unwrap_or(0);
        self.files = Arc::new(merge_changes(status));
        let paths: HashSet<&str> = self.files.iter().map(|file| file.path.as_str()).collect();
        self.excluded.retain(|path| paths.contains(path.as_str()));
        if self.current_ix().is_none() {
            let next = before.min(self.files.len().saturating_sub(1));
            self.current = self.files.get(next).map(|file| file.path.clone());
        }
        self.show_current(true, cx);
        self.update_scope(cx);
        if let Some((bar, _)) = &self.find {
            bar.update(cx, |bar, cx| bar.refresh(cx));
        }
        cx.notify();
    }

    /// Finds in the diff while that has the keyboard, otherwise among the files.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.diff.read(cx).has_focus(window, cx) {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        } else {
            find::show(|this: &mut Self| &mut this.find, self, Self::on_find, window, cx);
        }
    }

    fn on_find(
        &mut self,
        bar: Entity<FindBar>,
        event: &FindEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FindEvent::Query(query) => {
                let (files, query) = (self.files.clone(), query.clone());
                let from = self.current_ix().unwrap_or(0);
                let work = move || {
                    let hits = files.iter().enumerate();
                    hits.filter(|(_, file)| find::contains(&file.path, &query))
                        .map(|(ix, _)| ix)
                        .collect()
                };
                bar.update(cx, |bar, cx| bar.search(from, work, cx));
            }
            FindEvent::Go(ix) => self.select(*ix, cx),
            FindEvent::Close => self.focus.focus(window, cx),
        }
    }

    fn current_ix(&self) -> Option<usize> {
        let current = self.current.as_ref()?;
        self.files.iter().position(|file| file.path == *current)
    }

    fn show_current(&mut self, reload: bool, cx: &mut Context<Self>) {
        let file = self.current_ix().and_then(|ix| self.files.get(ix)).cloned();
        let is_conflict = file
            .as_ref()
            .is_some_and(|file| file.kind == ChangeKind::Conflicted);
        let path = file.map(|file| file.path);
        let (conflict, target) = if is_conflict {
            (path, None)
        } else {
            let source = DiffSource::Worktree;
            (None, path.map(|path| DiffTarget { source, path }))
        };
        self.conflict.update(cx, |view, cx| view.show(conflict, cx));
        self.diff.update(cx, |diff, cx| {
            if diff.target() != target.as_ref() {
                diff.show(target, cx);
            } else if reload {
                diff.reload(cx);
            }
        });
    }

    fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(ix) else {
            return;
        };
        self.current = Some(file.path.clone());
        self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
        self.show_current(false, cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let ix = match (self.current_ix(), forward) {
            (Some(ix), true) => ix + 1,
            (Some(ix), false) => ix.saturating_sub(1),
            (None, _) => 0,
        };
        self.select(ix, cx);
    }

    fn set_included(&mut self, path: &str, included: bool, cx: &mut Context<Self>) {
        if included {
            self.excluded.remove(path);
        } else {
            self.excluded.insert(path.to_owned());
        }
        self.update_scope(cx);
        cx.notify();
    }

    pub fn include(&mut self, files: &Files, include: Include, cx: &mut Context<Self>) {
        let Some(file) = files.single() else {
            return;
        };
        match include {
            Include::Yes => self.set_included(&file.path, true, cx),
            Include::No => self.set_included(&file.path, false, cx),
            Include::Only => {
                self.toggle_all(false, cx);
                self.set_included(&file.path, true, cx);
            }
        }
    }

    /// The highlighted file, whatever is ticked.
    pub fn selection(&self) -> Option<Object> {
        let file = self.files.get(self.current_ix()?)?.clone();
        Some(Object::Files(Files::new(FileSource::Worktree, vec![file])))
    }

    fn file_menu(&self, menu: PopupMenu, path: &str, cx: &App) -> PopupMenu {
        let Some(file) = self.files.iter().find(|file| file.path == path) else {
            return menu;
        };
        let files = Files::new(FileSource::Worktree, vec![file.clone()]);
        let menu = menu.label(files.title());
        let target = Target::new(&self.repo, Object::Files(files));
        let toggle = if self.excluded.contains(path) {
            &registry::INCLUDE
        } else {
            &registry::LEAVE_OUT
        };
        [
            &[toggle, &registry::INCLUDE_ONLY][..],
            &[&registry::OPEN_FILE, &registry::REVEAL_FILE],
            &[&registry::COPY_PATH, &registry::COPY_FULL_PATH],
        ]
        .into_iter()
        .fold(menu, |menu, group| items(menu, group, &target, cx).separator())
        .item(item(&registry::DISCARD_CHANGES, &target, cx))
    }

    fn toggle_current(&mut self, cx: &mut Context<Self>) {
        if let Some(path) = self.current.clone() {
            let included = self.excluded.contains(&path);
            self.set_included(&path, included, cx);
        }
    }

    fn toggle_all(&mut self, included: bool, cx: &mut Context<Self>) {
        self.excluded = if included {
            HashSet::new()
        } else {
            self.files.iter().map(|file| file.path.clone()).collect()
        };
        self.update_scope(cx);
        cx.notify();
    }

    fn included(&self) -> impl Iterator<Item = &FileChange> {
        self.files
            .iter()
            .filter(|file| !self.excluded.contains(&file.path))
    }

    fn update_scope(&self, cx: &mut Context<Self>) {
        let paths = self.included().map(|file| file.path.clone()).collect();
        self.commit_box.update(cx, |commit_box, cx| {
            commit_box.set_scope(CommitScope::Paths(paths), cx)
        });
    }

    /// Conflicts have to be resolved first, so they never count as something to discard.
    fn discardable(&self) -> usize {
        self.included()
            .filter(|file| file.kind != ChangeKind::Conflicted)
            .count()
    }

    /// Discards the ticked files. Conflicted ones go along, so that the question can name them as left alone.
    fn discard_included(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = self.included().map(|file| file.path.clone()).collect();
        commands::discard(&self.repo, paths, true, window, cx);
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.included().count();
        let all = count == self.files.len();
        let discardable = self.discardable();
        h_flex()
            .h_10()
            .flex_none()
            .px_3()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div().flex_1().min_w_0().child(
                    Checkbox::new("include-all")
                        .label(t!("app.simple.selected", count = count, total = self.files.len()))
                        .checked(all)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| this.toggle_all(*checked, cx))),
                ),
            )
            .child(
                Button::new("discard")
                    .small()
                    .ghost()
                    .icon(IconName::Undo2)
                    .label(t!("app.simple.discard_selected", count = discardable))
                    .disabled(discardable == 0)
                    .on_click(cx.listener(|this, _, window, cx| this.discard_included(window, cx))),
            )
            .into_any_element()
    }

    fn render_file(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(file) = self.files.get(ix) else {
            return div().into_any_element();
        };
        let selected = self.current.as_ref() == Some(&file.path);
        let theme = cx.theme();
        let (hover, active) = (theme.list_hover, common::selection(cx));
        let conflicted = file.kind == ChangeKind::Conflicted;
        let path = file.path.clone();
        let (owner, menu_path) = (cx.entity().downgrade(), path.clone());
        h_flex()
            .id(SharedString::from(format!("change:{path}")))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(path.clone())
            .aria_selected(selected)
            .h(rems(2.4))
            .w_full()
            .px_3()
            .gap_2()
            .text_sm()
            .when(selected, |this| this.bg(active))
            .when(!selected, |this| this.hover(|this| this.bg(hover)))
            .child(
                Checkbox::new("include")
                    .checked(!self.excluded.contains(&path))
                    .accessibility_label(t!("app.simple.include", name = path))
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        cx.stop_propagation();
                        this.set_included(&path, *checked, cx);
                    })),
            )
            .child(common::path_label(&file.path, cx))
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(common::change_color(file.kind, cx))
                    .child(if conflicted {
                        t!("app.simple.conflicted")
                    } else {
                        format::change_name(file.kind)
                    }),
            )
            // Only for the highlighted file, whatever is ticked
            .when(selected && !conflicted, |this| {
                let (repo, path) = (self.repo.clone(), file.path.clone());
                this.child(
                    common::icon_button(
                        "discard-file",
                        IconName::Undo2,
                        t!("app.simple.discard_file", name = path),
                    )
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        commands::discard(&repo, vec![path.clone()], true, window, cx);
                    }),
                )
            })
            .when(selected, |this| this.child(self.anchor.mark()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.select(ix, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    // Only the highlight moves; the ticks stay as they are
                    this.focus.focus(window, cx);
                    this.select(ix, cx);
                }),
            )
            .context_menu(move |menu, _, cx| match owner.upgrade() {
                Some(owner) => owner.read(cx).file_menu(menu, &menu_path, cx),
                None => menu,
            })
            .into_any_element()
    }

    fn render_files(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let load = &self.repo.read(cx).status;
        if load.value.is_none() {
            if let Some(error) = load.error.clone() {
                let repo = self.repo.clone();
                return common::error(
                    "simple-status-error",
                    &error,
                    move |_, cx| repo.update(cx, |repo, cx| repo.refresh_all(cx)),
                    window,
                    cx,
                );
            }
            return if load.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        }
        if self.files.is_empty() {
            return common::empty(
                IconName::Check,
                t!("app.simple.clean_title"),
                t!("app.simple.clean_hint"),
                cx,
            );
        }
        let view = cx.entity();
        uniform_list("simple-changes", self.files.len(), move |range, _, cx| {
            view.update(cx, |this, cx| {
                range.map(|ix| this.render_file(ix, cx)).collect::<Vec<_>>()
            })
        })
        .size_full()
        .track_scroll(&self.scroll)
        .into_any_element()
    }
}

/// One entry per path: simple mode does not tell staged from unstaged changes.
fn merge_changes(status: &Status) -> Vec<FileChange> {
    let mut files = status.conflicts.clone();
    let mut known: HashSet<String> = files.iter().map(|file| file.path.clone()).collect();
    for file in &status.staged {
        if known.insert(file.path.clone()) {
            files.push(file.clone());
        }
    }
    for file in &status.unstaged {
        if known.insert(file.path.clone()) {
            files.push(file.clone());
        }
    }
    let conflicts = status.conflicts.len();
    files[conflicts..].sort_by(|a, b| a.path.cmp(&b.path));
    files
}

impl Render for SimpleChanges {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.anchor.clear();
        let is_conflict = self
            .current_ix()
            .is_some_and(|ix| self.files[ix].kind == ChangeKind::Conflicted);
        let right = if is_conflict {
            self.conflict.clone().into_any_element()
        } else {
            self.diff.clone().into_any_element()
        };
        h_resizable("simple-split")
            .on_resize(|state, _, cx| {
                if let Some(width) = state.read(cx).sizes().first().copied() {
                    update_settings(cx, |settings| settings.files_width = width.into());
                }
            })
            .child(
                resizable_panel()
                    .size(px(settings(cx).files_width.max(300.)))
                    .size_range(px(300.)..px(640.))
                    .child(
                        v_flex()
                            .size_full()
                            .when(!self.files.is_empty(), |this| this.child(self.render_header(cx)))
                            .children(self.find.as_ref().map(|(bar, _)| bar.clone()))
                            .child(
                                div()
                                    .id("simple-list")
                                    .test_support()
                                    .relative()
                                    .flex_1()
                                    .min_h_0()
                                    .track_focus(&self.focus)
                                    .key_context(LIST_CONTEXT)
                                    .role(gpui_kit::Role::List)
                                    .aria_label(t!("app.simple.changes"))
                                    .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                                        // Away from a button in some row, which would keep Space and Enter
                                        this.focus.focus(window, cx);
                                        this.step(true, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                                        // Away from a button in some row, which would keep Space and Enter
                                        this.focus.focus(window, cx);
                                        this.step(false, cx);
                                    }))
                                    .on_action(cx.listener(|this, _: &ToggleStage, window, cx| {
                                        if list::flips(&registry::LIST_TOGGLE, &this.focus, window, cx) {
                                            this.toggle_current(cx);
                                        }
                                    }))
                                    .on_action(cx.listener(|this, _: &StageSelected, _, cx| {
                                        if !is_repeat(&registry::LIST_STAGE, cx) {
                                            this.toggle_current(cx);
                                        }
                                    }))
                                    .on_action(cx.listener(|this, _: &Activate, window, cx| {
                                        if list::owns_key(&this.focus, window, cx) {
                                            this.diff.update(cx, |diff, cx| diff.focus(window, cx));
                                        }
                                    }))
                                    .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                                        if let Some(ix) = this.current_ix() {
                                            this.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
                                            this.anchor.open_menu(window, cx);
                                        }
                                    }))
                                    .child(self.render_files(window, cx))
                                    .child(Scrollbar::vertical(&self.scroll)),
                            )
                            .child(self.commit_box.clone()),
                    ),
            )
            .child(resizable_panel().size_range(px(300.)..px(10_000.)).child(right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, kind: ChangeKind) -> FileChange {
        FileChange {
            path: path.into(),
            old_path: None,
            kind,
            additions: None,
            deletions: None,
            is_submodule: false,
        }
    }

    #[test]
    fn a_file_staged_and_edited_again_appears_once() {
        let status = Status {
            staged: vec![file("b", ChangeKind::Added), file("a", ChangeKind::Modified)],
            unstaged: vec![file("b", ChangeKind::Modified), file("c", ChangeKind::Untracked)],
            conflicts: vec![file("z", ChangeKind::Conflicted)],
            ..Status::default()
        };
        let paths: Vec<_> = merge_changes(&status).into_iter().map(|file| file.path).collect();
        assert_eq!(paths, ["z", "a", "b", "c"]);
    }
}
