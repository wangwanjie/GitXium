//! Searches for the commit that broke something: the version to test, the verdicts and the answer.

use std::{path::PathBuf, sync::Arc};

use gitxium_core::{
    bisect::{BisectOutcome, BisectSession, BisectVerdict},
    rescue::CommitSummary,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{RescueEvent, load, pending};
use crate::{
    commands, format,
    icons::IconName,
    state::{Load, RepoState},
    views::common,
};

pub struct BisectView {
    repo: Entity<RepoState>,
    sessions: Load<Arc<Vec<BisectSession>>>,
}

impl EventEmitter<RescueEvent> for BisectView {}

impl BisectView {
    pub fn new(repo: Entity<RepoState>, cx: &mut Context<Self>) -> Self {
        // The buttons wait for running operations
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        Self {
            repo,
            sessions: Load::default(),
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.read(cx).repo.clone();
        load(
            self,
            |this| &mut this.sessions,
            repo,
            |repo| repo.bisects().map(Arc::new),
            |_, _| {},
            cx,
        );
    }

    fn start_button(&self, cx: &App) -> Button {
        let repo = self.repo.clone();
        Button::new("bisect-start")
            .small()
            .label(t!("app.bisect.start_prompt"))
            .disabled(commands::is_bisecting(self.repo.read(cx)))
            .on_click(move |_, window, cx| commands::start_bisect(&repo, None, window, cx))
    }

    fn render_session(&self, session: &BisectSession, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let busy = commands::is_bisecting(self.repo.read(cx));
        let muted = theme.muted_foreground;
        let path: SharedString = session.path.display().to_string().into();
        v_flex()
            .id(SharedString::from(format!("bisect:{path}")))
            .test_support()
            .w_full()
            .p_4()
            .gap_3()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(muted)
                    .child(Icon::new(IconName::FolderTree).xsmall())
                    .child(div().flex_1().min_w_0().truncate().child(path))
                    .when(!session.own, |this| {
                        this.child(div().flex_none().child(t!("app.bisect.started_elsewhere")))
                    }),
            )
            .child(match &session.outcome {
                _ if !session.available => div()
                    .text_sm()
                    .child(t!("app.bisect.folder_missing"))
                    .into_any_element(),
                Some(outcome) => self.render_outcome(outcome, cx),
                None => self.render_test(session, busy, cx),
            })
            .when(!session.marks.is_empty(), |this| {
                this.child(render_marks(&session.marks, cx))
            })
            .child(self.render_actions(session, busy, cx))
            .into_any_element()
    }

    /// The version to try out now, and the three possible answers.
    fn render_test(&self, session: &BisectSession, busy: bool, cx: &App) -> AnyElement {
        let progress = match session.remaining {
            None => t!("app.bisect.waiting"),
            Some(0) => t!("app.bisect.last_step"),
            Some(count) => t!("app.bisect.progress", count = count, steps = session.steps),
        };
        let verdict = |id: &'static str, label: String, verdict: BisectVerdict| {
            let (repo, path) = (self.repo.clone(), session.path.clone());
            let commit = session.current.as_ref().map(|commit| commit.id.clone());
            Button::new(id)
                .small()
                .label(label)
                .disabled(busy || commit.is_none())
                .on_click(move |_, _, cx| {
                    if let Some(commit) = commit.clone() {
                        commands::mark_bisect(&repo, &path, commit, verdict, cx);
                    }
                })
        };
        v_flex()
            .gap_3()
            .child(div().text_sm().child(t!("app.bisect.instructions")))
            .children(session.current.as_ref().map(|commit| render_commit(commit, cx)))
            .child(
                h_flex()
                    .gap_2()
                    .child(verdict("bisect-good", t!("app.bisect.good"), BisectVerdict::Good))
                    .child(verdict("bisect-bad", t!("app.bisect.bad"), BisectVerdict::Bad))
                    .child(verdict("bisect-skip", t!("app.bisect.skip"), BisectVerdict::Skip).ghost()),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(progress),
            )
            .into_any_element()
    }

    fn render_outcome(&self, outcome: &BisectOutcome, cx: &mut Context<Self>) -> AnyElement {
        let (title, commits, hidden) = match outcome {
            BisectOutcome::Found { commit } => (t!("app.bisect.found"), std::slice::from_ref(commit), 0),
            BisectOutcome::Undecided { commits, count } => (
                t!("app.bisect.undecided", count = count),
                commits.as_slice(),
                count.saturating_sub(commits.len()),
            ),
        };
        let rows: Vec<_> = commits
            .iter()
            .map(|commit| {
                let id = commit.id.clone();
                h_flex()
                    .id(SharedString::from(format!("bisect-result:{id}")))
                    .test_support()
                    .gap_2()
                    .child(render_commit(commit, cx))
                    .child(
                        Button::new("bisect-reveal-commit")
                            .small()
                            .label(t!("app.bisect.show_commit"))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(RescueEvent::Reveal(id.clone()));
                            })),
                    )
            })
            .collect();
        v_flex()
            .id("bisect-outcome")
            .test_support()
            .gap_2()
            .child(div().text_sm().font_medium().child(title))
            .children(rows)
            .when(hidden > 0, |this| {
                this.child(div().text_xs().child(t!("app.publish.more", count = hidden)))
            })
            .into_any_element()
    }

    fn render_actions(&self, session: &BisectSession, busy: bool, cx: &mut Context<Self>) -> AnyElement {
        // A worktree cannot remove the folder it is opened from
        let stuck = session.own && session.here;
        let (open, reveal) = (session.path.clone(), session.path.clone());
        let (undo_repo, undo_path) = (self.repo.clone(), session.path.clone());
        let (end_repo, ended) = (self.repo.clone(), session.clone());
        h_flex()
            .gap_2()
            .when(session.available && !session.here, |this| {
                this.child(folder_button("bisect-open", t!("app.worktree.open")).on_click(
                    cx.listener(move |_, _, _, cx| cx.emit(RescueEvent::OpenPath(PathBuf::clone(&open)))),
                ))
            })
            .when(session.available, |this| {
                this.child(
                    folder_button("bisect-reveal", t!("app.file.reveal"))
                        .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                )
            })
            .when(session.can_undo, |this| {
                this.child(
                    folder_button("bisect-undo", t!("app.bisect.undo_mark"))
                        .icon(IconName::Undo2)
                        .disabled(busy)
                        .on_click(move |_, _, cx| commands::undo_bisect_mark(&undo_repo, &undo_path, cx)),
                )
            })
            .child(div().flex_1())
            .when(stuck, |this| {
                this.child(div().text_xs().child(t!("app.bisect.end_from_main")))
            })
            .child(
                Button::new("bisect-end")
                    .small()
                    .label(t!("app.bisect.end"))
                    .disabled(busy || stuck)
                    .on_click(move |_, window, cx| commands::end_bisect(&end_repo, &ended, window, cx)),
            )
            .into_any_element()
    }
}

fn folder_button(id: &'static str, label: String) -> Button {
    Button::new(id).small().ghost().label(label)
}

fn render_commit(commit: &CommitSummary, cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .truncate()
                .font_medium()
                .child(if commit.subject.is_empty() {
                    t!("app.history.no_subject")
                } else {
                    commit.subject.clone()
                }),
        )
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(
                    div()
                        .font_family(theme.mono_font_family.clone())
                        .child(format::short_id(&commit.id).to_owned()),
                )
                .child("·")
                .child(commit.author.clone())
                .child("·")
                .child(format::relative(commit.time)),
        )
        .into_any_element()
}

fn render_marks(marks: &[(BisectVerdict, CommitSummary)], cx: &App) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .gap_1()
        .text_xs()
        .text_color(theme.muted_foreground)
        .children(marks.iter().map(|(verdict, commit)| {
            let (label, color) = match verdict {
                BisectVerdict::Good => (t!("app.bisect.good"), theme.success),
                BisectVerdict::Bad => (t!("app.bisect.bad"), theme.danger),
                BisectVerdict::Skip => (t!("app.bisect.skipped"), theme.muted_foreground),
            };
            h_flex()
                .gap_2()
                .child(div().w(rems(6.)).flex_none().text_color(color).child(label))
                .child(
                    div()
                        .flex_none()
                        .font_family(theme.mono_font_family.clone())
                        .child(format::short_id(&commit.id).to_owned()),
                )
                .child(div().min_w_0().truncate().child(commit.subject.clone()))
        }))
        .into_any_element()
}

impl Render for BisectView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(sessions) = self.sessions.value.clone() else {
            let view = cx.entity();
            return pending(
                "bisect-error",
                &self.sessions,
                move |_, cx| view.update(cx, |this, cx| this.reload(cx)),
                window,
                cx,
            );
        };
        if sessions.is_empty() {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap_2()
                .child(div().w_full().h(rems(14.)).child(common::empty(
                    IconName::Search,
                    t!("app.bisect.empty_title"),
                    t!("app.bisect.empty_hint"),
                    cx,
                )))
                .child(self.start_button(cx).primary())
                .child(div().h(rems(6.)))
                .into_any_element();
        }
        let cards: Vec<_> = sessions
            .iter()
            .map(|session| self.render_session(session, cx))
            .collect();
        v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(
                v_flex()
                    .p_4()
                    .gap_4()
                    .children(cards)
                    .child(h_flex().child(self.start_button(cx))),
            )
            .into_any_element()
    }
}
