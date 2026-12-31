//! Preview of copying commits to the current branch, or of taking them back: which ones, in which order, and where.

use gitxium_core::{
    model::Oid,
    sequence::{ReplayAction, ReplayCommit, ReplayNote, ReplayPlan},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogId,
        h_flex,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{
    common,
    rebase_plan::{target_name, warning},
};
use crate::{
    commands, format,
    icons::IconName,
    state::{Op, RepoState},
};

/// Why the preview cannot be carried out as it is.
enum Problem {
    Ongoing,
    Staged,
    NoneChosen,
    MergeNotAlone,
    NoMainline,
    InTheWay(Vec<String>),
    OrderUnconfirmed,
}

pub struct ReplayView {
    repo: Entity<RepoState>,
    plan: ReplayPlan,
    /// Position in the plan and whether it is included, in the chosen order.
    rows: Vec<(usize, bool)>,
    order_confirmed: bool,
    /// Counted from 0; the parent whose side stays when a merge commit is replayed.
    mainline: Option<usize>,
    dialog: Option<DialogId>,
}

pub fn open(repo: &Entity<RepoState>, plan: ReplayPlan, window: &mut Window, cx: &mut App) {
    open_with(repo, plan, &[], window, cx);
}

/// `wanted` are commits the user picked although the branch seems to have them, for example after a revert.
pub fn open_with(
    repo: &Entity<RepoState>,
    plan: ReplayPlan,
    wanted: &[Oid],
    window: &mut Window,
    cx: &mut App,
) {
    let title = match plan.action {
        ReplayAction::CherryPick => t!("app.replay.copy_title"),
        ReplayAction::Revert => t!("app.replay.revert_title"),
    };
    let view = cx.new(|_| ReplayView {
        repo: repo.clone(),
        // What is there already is left out unless the user insists
        rows: plan
            .commits
            .iter()
            .enumerate()
            .map(|(ix, commit)| {
                let is_wanted = commit.note != Some(ReplayNote::Empty) && wanted.contains(&commit.title.id);
                (ix, commit.note.is_none() || is_wanted)
            })
            .collect(),
        plan,
        order_confirmed: false,
        mainline: None,
        dialog: None,
    });
    let shown = view.clone();
    let id = window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(44.).to_pixels(window.rem_size()))
            .title(title.clone())
            .on_ok(|_, _, _| false)
            .child(shown.clone())
    });
    view.update(cx, |view, _| view.dialog = Some(id));
}

impl ReplayView {
    fn chosen(&self) -> impl Iterator<Item = &ReplayCommit> {
        self.rows
            .iter()
            .filter(|(_, included)| *included)
            .filter_map(|(ix, _)| self.plan.commits.get(*ix))
    }

    fn problem(&self) -> Option<Problem> {
        if self.plan.ongoing {
            return Some(Problem::Ongoing);
        }
        if self.plan.staged {
            return Some(Problem::Staged);
        }
        let count = self.chosen().count();
        if count == 0 {
            return Some(Problem::NoneChosen);
        }
        if self.chosen().any(|commit| !commit.merge_parents.is_empty()) {
            if count > 1 {
                return Some(Problem::MergeNotAlone);
            }
            if self.mainline.is_none() {
                return Some(Problem::NoMainline);
            }
        }
        let mut files: Vec<String> = self
            .chosen()
            .flat_map(|commit| commit.in_the_way.clone())
            .collect();
        files.sort();
        files.dedup();
        if !files.is_empty() {
            return Some(Problem::InTheWay(files));
        }
        (self.plan.order_unclear && count > 1 && !self.order_confirmed).then_some(Problem::OrderUnconfirmed)
    }

    fn move_row(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        if from < self.rows.len() && to < self.rows.len() {
            self.rows.swap(from, to);
            cx.notify();
        }
    }

    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.problem().is_some() {
            return;
        }
        // A second click while the dialog fades out must not start it again
        let Some(id) = self.dialog.take() else {
            return;
        };
        window.close_dialog_by_id(id, cx);
        let commits: Vec<Oid> = self.chosen().map(|commit| commit.title.id.clone()).collect();
        let mainline = self.mainline.map(|ix| ix + 1);
        let plan = self.plan.clone();
        let name = match plan.action {
            ReplayAction::CherryPick => "cherry_pick",
            ReplayAction::Revert => "revert",
        };
        commands::run(&self.repo.clone(), Op::new(name), cx, move |repo| {
            repo.replay_planned(&plan, &commits, mainline)
        });
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (ix, included) = *self.rows.get(row)?;
        let commit = self.plan.commits.get(ix)?;
        let theme = cx.theme();
        let note = commit.note.map(|note| match note {
            ReplayNote::AlreadyIncluded => t!("app.replay.note_included"),
            ReplayNote::SameChange => t!("app.replay.note_same"),
            ReplayNote::Empty => t!("app.replay.note_empty"),
            ReplayNote::NotIncluded => t!("app.replay.note_foreign"),
        });
        let subject = match commit.title.subject.as_str() {
            "" => t!("app.history.no_subject"),
            subject => subject.to_owned(),
        };
        Some(
            h_flex()
                .id(SharedString::from(format!("replay:{row}")))
                .test_support()
                .role(gpui_kit::Role::ListItem)
                .aria_label(subject.clone())
                .px_2()
                .py_1()
                .gap_2()
                .text_sm()
                .child(
                    Checkbox::new("include")
                        .checked(included)
                        .accessibility_label(t!("app.replay.include", name = subject))
                        .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                            if let Some(row) = this.rows.get_mut(row) {
                                row.1 = *checked;
                            }
                            cx.notify();
                        })),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(format::short_id(&commit.title.id).to_owned()),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .when(!included, |this| this.text_color(theme.muted_foreground))
                                .child(subject.clone()),
                        )
                        .children(
                            note.map(|note| div().text_xs().text_color(theme.muted_foreground).child(note)),
                        ),
                )
                .when(self.rows.len() > 1, |this| {
                    this.child(
                        common::icon_button("earlier", IconName::ChevronUp, t!("app.replay.earlier"))
                            .xsmall()
                            .disabled(row == 0)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.move_row(row, row.saturating_sub(1), cx);
                            })),
                    )
                    .child(
                        common::icon_button("later", IconName::ChevronDown, t!("app.replay.later"))
                            .xsmall()
                            .disabled(row + 1 == self.rows.len())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.move_row(row, row + 1, cx);
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    /// A merge can be compared with either parent, and the right one depends on what the user wants.
    fn render_mainline(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut chosen = self.chosen();
        let commit = chosen.next().filter(|commit| !commit.merge_parents.is_empty())?;
        if chosen.next().is_some() {
            return None;
        }
        Some(
            v_flex()
                .gap_2()
                .text_sm()
                .child(t!("app.replay.mainline"))
                .child(
                    RadioGroup::vertical("mainline")
                        .selected_index(self.mainline)
                        .children(commit.merge_parents.iter().enumerate().map(|(ix, parent)| {
                            Radio::new(("mainline-parent", ix)).label(format!(
                                "{}  {} {}",
                                ix + 1,
                                format::short_id(&parent.id),
                                parent.subject
                            ))
                        }))
                        .on_click(cx.listener(|this, ix: &usize, _, cx| {
                            this.mainline = Some(*ix);
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

impl Render for ReplayView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let target = target_name(self.plan.branch.as_ref(), &self.plan.head);
        let count = self.chosen().count();
        let revert = self.plan.action == ReplayAction::Revert;
        let problem = self.problem();
        let text = problem.as_ref().map(|problem| match problem {
            Problem::Ongoing => t!("app.rewrite.blocked_ongoing"),
            Problem::Staged => t!("app.replay.staged"),
            Problem::NoneChosen => t!("app.replay.none_chosen"),
            Problem::MergeNotAlone => t!("app.replay.merge_alone"),
            Problem::NoMainline => t!("app.replay.no_mainline"),
            Problem::InTheWay(files) => {
                let shown: Vec<_> = files.iter().take(5).map(String::as_str).collect();
                t!(
                    "app.replay.in_the_way",
                    count = files.len(),
                    names = shown.join(", ")
                )
            }
            Problem::OrderUnconfirmed => t!("app.replay.order_unclear"),
        });
        let rows: Vec<_> = (0..self.rows.len())
            .filter_map(|row| self.render_row(row, cx))
            .collect();
        v_flex()
            .id("replay-view")
            .test_support()
            .gap_3()
            .child(div().text_sm().child(if revert {
                t!("app.replay.revert_intro", name = target)
            } else {
                t!("app.replay.copy_intro", name = target)
            }))
            .child(
                div()
                    .max_h(rems(20.))
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .id("replay-list")
                            .role(gpui_kit::Role::List)
                            .children(rows),
                    ),
            )
            .children(self.render_mainline(cx))
            .children(text.map(|text| warning(text, cx)))
            .when(self.plan.order_unclear && count > 1, |this| {
                this.child(
                    Checkbox::new("order-confirmed")
                        .label(t!("app.replay.order_confirm"))
                        .checked(self.order_confirmed)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.order_confirmed = *checked;
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("app.replay.undo")),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("replay-cancel")
                            .label(t!("app.common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("replay-apply")
                            .primary()
                            .label(if revert {
                                t!("app.replay.revert", count = count, name = target)
                            } else {
                                t!("app.replay.copy", count = count, name = target)
                            })
                            .disabled(problem.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.execute(window, cx))),
                    ),
            )
    }
}
