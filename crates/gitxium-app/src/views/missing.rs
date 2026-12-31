//! The commits one branch has and another one lacks, to pick some of them and copy them over.

use std::sync::Arc;

use gitxium_core::{
    compare::CompareSide,
    missing::{MissingCommit, MissingCommits, MissingState},
    model::Oid,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    Modifiers, ParentElement as _, Render, ScrollStrategy, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogId,
        h_flex,
        scroll::Scrollbar,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{common, selection::Selection};
use crate::{
    actions::{
        ExtendNext, ExtendPrevious, LIST_CONTEXT, SelectAllRows, SelectFirst, SelectLast, SelectNext,
        SelectPrevious,
    },
    commands::{self, CompareEnd},
    format,
    icons::IconName,
    state::{Load, RepoState, repo::SLOW_AFTER},
};

const ROW_HEIGHT: f32 = 1.87;

pub struct MissingView {
    repo: Entity<RepoState>,
    source: CompareEnd,
    target: CompareEnd,
    content: Load<Arc<MissingCommits>>,
    /// Also those that are in the target, or cancel each other out.
    all: bool,
    selected: Selection<Oid>,
    /// Stops the work when nobody waits for it any more.
    cancel: Cancel,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    dialog: Option<DialogId>,
}

impl Drop for MissingView {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Both ends have to be commits, branches, tags or the last commit.
pub fn open(
    repo: &Entity<RepoState>,
    source: CompareEnd,
    target: CompareEnd,
    window: &mut Window,
    cx: &mut App,
) {
    let view = cx.new(|cx| MissingView {
        repo: repo.clone(),
        source,
        target,
        content: Load::default(),
        all: false,
        selected: Selection::default(),
        cancel: Cancel::new(),
        focus: cx.focus_handle().tab_stop(true),
        scroll: UniformListScrollHandle::new(),
        dialog: None,
    });
    view.update(cx, |view, cx| view.load(cx));
    let shown = view.clone();
    let id = window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(54.).to_pixels(window.rem_size()))
            .title(t!("merge_traps.missing.title"))
            .on_ok(|_, _, _| false)
            .child(shown.clone())
    });
    view.update(cx, |view, _| view.dialog = Some(id));
}

/// The name Git knows an end by. `None` for uncommitted work, which has no commits.
fn revision(end: &CompareEnd) -> Option<&str> {
    match &end.side {
        CompareSide::Revision { name } => Some(name),
        CompareSide::Head => Some("HEAD"),
        CompareSide::Index | CompareSide::Worktree => None,
    }
}

pub fn can_compare(from: &CompareEnd, to: &CompareEnd) -> bool {
    revision(from).is_some() && revision(to).is_some()
}

fn describe(state: &MissingState) -> String {
    let name = |id: &str| format::short_id(id).to_owned();
    match state {
        MissingState::Missing => t!("merge_traps.missing.state_missing"),
        MissingState::SameChange => t!("merge_traps.missing.state_same"),
        MissingState::TakenBack { by } => {
            t!("merge_traps.missing.state_taken_back", name = name(&by.id))
        }
        MissingState::Reverted { by } => t!("merge_traps.missing.state_reverted", name = name(&by.id)),
        MissingState::Reverts { what } => t!("merge_traps.missing.state_reverts", name = name(&what.id)),
    }
}

impl MissingView {
    fn load(&mut self, cx: &mut Context<Self>) {
        let (Some(source), Some(target)) = (revision(&self.source), revision(&self.target)) else {
            return;
        };
        let (source, target) = (source.to_owned(), target.to_owned());
        self.cancel.cancel();
        self.cancel = Cancel::new();
        let (repo, cancel) = (self.repo.read(cx).repo.clone(), self.cancel.clone());
        let generation = self.content.begin();
        let work = cx.background_spawn(async move { repo.missing_commits(&source, &target, &cancel) });
        cx.spawn(async move |this, cx| {
            let found = work.await.map(Arc::new);
            let _ = this.update(cx, |this, cx| {
                if this.content.finish(generation, found) {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.content.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn swap(&mut self, cx: &mut Context<Self>) {
        std::mem::swap(&mut self.source, &mut self.target);
        self.content.clear();
        self.selected = Selection::default();
        self.load(cx);
        cx.notify();
    }

    /// Positions of the commits that are shown.
    fn rows(&self) -> Vec<usize> {
        let commits = self.content.value.iter().flat_map(|found| found.commits.iter());
        commits
            .enumerate()
            .filter(|(_, commit)| self.all || commit.state.is_missing())
            .map(|(ix, _)| ix)
            .collect()
    }

    fn shown(&self) -> Vec<Oid> {
        let Some(found) = &self.content.value else {
            return vec![];
        };
        let rows = self.rows().into_iter();
        rows.map(|ix| found.commits[ix].title.id.clone()).collect()
    }

    /// The commits to copy, in the order of the list.
    fn chosen(&self) -> Vec<Oid> {
        let shown = self.shown().into_iter();
        shown.filter(|id| self.selected.contains(id)).collect()
    }

    fn change(&mut self, change: impl FnOnce(&mut Selection<Oid>, &[Oid]), cx: &mut Context<Self>) {
        let shown = self.shown();
        change(&mut self.selected, &shown);
        let cursor = self.selected.cursor();
        if let Some(row) = cursor.and_then(|id| shown.iter().position(|shown| shown == id)) {
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    fn select_missing(&mut self, cx: &mut Context<Self>) {
        let commits = self.content.value.iter().flat_map(|found| found.commits.iter());
        let missing: Vec<Oid> = commits
            .filter(|commit| commit.state.is_missing())
            .map(|commit| commit.title.id.clone())
            .collect();
        self.selected.select_all(&missing);
        cx.notify();
    }

    fn click(&mut self, id: Oid, modifiers: Modifiers, cx: &mut Context<Self>) {
        let shown = self.shown();
        self.selected.click(id, modifiers, || shown, cx);
        cx.notify();
    }

    /// Commits can only be copied to what is checked out.
    fn is_target_current(&self, cx: &App) -> bool {
        match &self.target.side {
            CompareSide::Head => true,
            CompareSide::Revision { name } => {
                let status = self.repo.read(cx).status();
                let branch = status.and_then(|status| status.branch.as_ref());
                branch.is_some_and(|branch| name.strip_prefix("refs/heads/") == Some(branch))
            }
            _ => false,
        }
    }

    fn copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let commits = self.chosen();
        if commits.is_empty() || !self.is_target_current(cx) {
            return;
        }
        // A second click while the dialog fades out must not start it again
        let Some(id) = self.dialog.take() else {
            return;
        };
        window.close_dialog_by_id(id, cx);
        let repo = self.repo.clone();
        window.defer(cx, move |window, cx| {
            commands::copy_missing(&repo, commits, window, cx);
        });
    }

    fn render_row(&self, commit: &MissingCommit, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let id = commit.title.id.clone();
        let (active, state) = (self.selected.contains(&id), describe(&commit.state));
        let subject = match commit.title.subject.as_str() {
            "" => t!("app.history.no_subject"),
            subject => subject.to_owned(),
        };
        let color = match commit.state {
            MissingState::Missing => theme.warning,
            MissingState::TakenBack { .. } => theme.danger,
            _ => theme.muted_foreground,
        };
        let hover = theme.list_hover;
        let quiet = || div().flex_none().text_xs().text_color(theme.muted_foreground);
        h_flex()
            .id(SharedString::from(format!("missing:{id}")))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(format!("{subject}, {state}"))
            .aria_selected(active)
            .h(rems(ROW_HEIGHT))
            .w_full()
            .px_3()
            .gap_2()
            .text_sm()
            .when(active, |this| this.bg(common::selection(cx)))
            .when(!active, |this| this.hover(|this| this.bg(hover)))
            .child(
                quiet()
                    .font_family(theme.mono_font_family.clone())
                    .child(format::short_id(&id).to_owned()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(!commit.state.is_missing(), |this| {
                        this.text_color(theme.muted_foreground)
                    })
                    .child(subject),
            )
            .child(div().flex_none().text_xs().text_color(color).child(state))
            .child(quiet().max_w(rems(9.)).truncate().child(commit.author.clone()))
            .child(quiet().child(format::day(commit.time)))
            .on_click(
                cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                    this.focus.focus(window, cx);
                    this.click(id.clone(), event.modifiers(), cx);
                }),
            )
            .into_any_element()
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if let Some(error) = &self.content.error {
            let owner = cx.entity().downgrade();
            return common::error(
                "missing-error",
                error,
                move |_, cx: &mut App| {
                    let _ = owner.update(cx, |this, cx| this.load(cx));
                },
                window,
                cx,
            );
        }
        let Some(found) = self.content.value.clone() else {
            return if self.content.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        let rows = self.rows();
        if rows.is_empty() {
            return div()
                .id("missing-none")
                .test_support()
                .size_full()
                .child(common::empty(
                    IconName::Check,
                    t!("merge_traps.missing.none_title"),
                    t!(
                        "merge_traps.missing.none_hint",
                        source = self.source.label,
                        target = self.target.label
                    ),
                    cx,
                ))
                .into_any_element();
        }
        div()
            .relative()
            .size_full()
            .child(
                uniform_list(
                    "missing-commits",
                    rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        range
                            .filter_map(|row| found.commits.get(*rows.get(row)?))
                            .map(|commit| this.render_row(commit, cx))
                            .collect::<Vec<_>>()
                    }),
                )
                .size_full()
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::vertical(&self.scroll))
            .into_any_element()
    }

    /// What the list does not say by itself.
    fn notes(&self) -> Vec<String> {
        let Some(found) = &self.content.value else {
            return vec![];
        };
        let mut notes = vec![];
        let listed = gitxium_core::missing::MAX_LISTED;
        if found.total > listed {
            notes.push(t!(
                "merge_traps.missing.more",
                shown = listed,
                count = found.total
            ));
        }
        if found.merges > 0 {
            notes.push(t!("merge_traps.missing.merges", count = found.merges));
        }
        if found.uncompared {
            notes.push(t!("merge_traps.missing.uncompared"));
        }
        if found.incomplete {
            notes.push(t!("merge_traps.taken.incomplete"));
        }
        notes
    }
}

impl Render for MissingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        let (missing, other) = self.content.value.as_ref().map_or((0, 0), |found| {
            let missing = found.missing_count();
            (missing, found.commits.len() - missing)
        });
        let intro = t!(
            "merge_traps.missing.intro",
            source = self.source.label,
            target = self.target.label
        );
        let (chosen, is_current) = (self.chosen().len(), self.is_target_current(cx));
        let hint = if !is_current {
            Some(t!("merge_traps.missing.switch_first", target = self.target.label))
        } else if chosen == 0 && missing > 0 {
            Some(t!("merge_traps.missing.select_hint"))
        } else {
            None
        };
        let target = self
            .repo
            .read(cx)
            .status()
            .and_then(|status| status.branch.clone())
            .unwrap_or_else(|| self.target.label.clone());
        let notes = self.notes();
        let list = self.render_list(window, cx);
        v_flex()
            .id("missing-view")
            .test_support()
            .gap_3()
            .text_sm()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(intro))
                    .when(missing > 0, |this| {
                        this.child(
                            div()
                                .id("missing-count")
                                .test_support()
                                .aria_label(t!("merge_traps.missing.count", count = missing))
                                .flex_none()
                                .font_medium()
                                .child(t!("merge_traps.missing.count", count = missing)),
                        )
                    })
                    .child(
                        Button::new("missing-swap")
                            .small()
                            .icon(IconName::Replace)
                            .label(t!("merge_traps.missing.swap"))
                            .on_click(cx.listener(|this, _, _, cx| this.swap(cx))),
                    ),
            )
            .child(
                div()
                    .h(rems(20.))
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_hidden()
                    .track_focus(&self.focus)
                    .key_context(LIST_CONTEXT)
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                        this.change(|selected, shown| selected.step(true, false, shown), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| {
                        this.change(|selected, shown| selected.step(false, false, shown), cx);
                    }))
                    .on_action(cx.listener(|this, _: &ExtendNext, _, cx| {
                        this.change(|selected, shown| selected.step(true, true, shown), cx);
                    }))
                    .on_action(cx.listener(|this, _: &ExtendPrevious, _, cx| {
                        this.change(|selected, shown| selected.step(false, true, shown), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| {
                        this.change(|selected, shown| selected.jump(false, false, shown), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                        this.change(|selected, shown| selected.jump(true, false, shown), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectAllRows, _, cx| {
                        this.change(|selected, shown| selected.select_all(shown), cx);
                    }))
                    .child(list),
            )
            .when(other > 0, |this| {
                this.child(
                    Checkbox::new("missing-all")
                        .label(t!("merge_traps.missing.show_all", count = other))
                        .checked(self.all)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.all = *checked;
                            cx.notify();
                        })),
                )
            })
            .when(!notes.is_empty(), |this| {
                this.child(div().text_xs().text_color(muted).child(notes.join(" ")))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .children(hint),
                    )
                    .child(
                        Button::new("missing-select-all")
                            .label(t!("merge_traps.missing.select_all"))
                            .disabled(missing == 0)
                            .on_click(cx.listener(|this, _, _, cx| this.select_missing(cx))),
                    )
                    .child(
                        Button::new("missing-copy")
                            .primary()
                            .label(t!("merge_traps.missing.copy", count = chosen, name = target))
                            .disabled(chosen == 0 || !is_current)
                            .on_click(cx.listener(|this, _, window, cx| this.copy(window, cx))),
                    ),
            )
    }
}
