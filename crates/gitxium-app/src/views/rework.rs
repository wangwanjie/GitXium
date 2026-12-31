//! Changing a commit straight from the history: another message, combining or leaving out. Says first how
//! many commits get a new ID and how many of those others may have.

use std::cell::Cell;

use gitxium_core::{
    ErrorCode,
    prediction::Prediction,
    rework::{Rework, ReworkBlocker, ReworkKind, ReworkPlan},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogId,
        h_flex,
        input::{InputEvent, Textarea, TextareaState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{
    prediction,
    rebase_plan::{target_name, warning},
};
use crate::{
    format,
    state::{Op, RepoState},
};

/// Commits listed before the rest is only counted.
const MAX_LISTED: usize = 8;

/// What was chosen in the menu. `Squash` and `Fixup` only differ in the message they begin with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wish {
    Reword,
    Squash,
    Fixup,
    Drop,
}

impl Wish {
    pub fn kind(self) -> ReworkKind {
        match self {
            Self::Reword => ReworkKind::Reword,
            Self::Squash | Self::Fixup => ReworkKind::Combine,
            Self::Drop => ReworkKind::Drop,
        }
    }

    /// The journal action.
    fn action(self) -> &'static str {
        match self {
            Self::Reword => "commit.reword",
            Self::Squash | Self::Fixup => "commit.combine",
            Self::Drop => "rebase.interactive",
        }
    }

    fn title(self) -> String {
        match self {
            Self::Reword => t!("rework.reword_title"),
            Self::Squash | Self::Fixup => t!("rework.combine_title"),
            Self::Drop => t!("rework.drop_title"),
        }
    }
}

pub struct ReworkView {
    repo: Entity<RepoState>,
    wish: Wish,
    plan: ReworkPlan,
    /// None for leaving out.
    messages: Vec<Entity<TextareaState>>,
    autostash: bool,
    /// Something changed since the dialog was opened, and `plan` is the new state.
    refreshed: bool,
    running: bool,
    dialog: Option<DialogId>,
    subscriptions: Vec<Subscription>,
}

pub fn open(repo: &Entity<RepoState>, wish: Wish, plan: ReworkPlan, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| ReworkView::new(repo.clone(), wish, plan, window, cx));
    let (shown, title) = (view.clone(), wish.title());
    let first = view.read(cx).messages.first().cloned();
    let focus_once = Cell::new(true);
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false)
            && let Some(message) = &first
        {
            message.update(cx, |message, cx| message.focus(window, cx));
        }
        let closing = shown.clone();
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(44.).to_pixels(window.rem_size()))
            .title(title.clone())
            // A click beside the dialog must not throw a written message away
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| !closing.read(cx).running)
            .child(shown.clone())
    });
    view.update(cx, |view, _| view.dialog = Some(id));
}

fn explain(blocker: ReworkBlocker, plan: &ReworkPlan) -> String {
    match blocker {
        ReworkBlocker::OtherWorktree => t!(
            "app.rewrite.blocked_worktree",
            path = plan.elsewhere.clone().unwrap_or_default().display()
        ),
        ReworkBlocker::NotIncluded => t!("app.rewrite.blocked_ancestor"),
        ReworkBlocker::Ongoing => t!("app.rewrite.blocked_ongoing"),
        ReworkBlocker::Dirty => t!("app.rewrite.blocked_dirty"),
        ReworkBlocker::Merge => t!("rework.blocked_merge"),
        ReworkBlocker::First => t!("rework.blocked_first"),
        ReworkBlocker::Branches => t!("rework.blocked_branches"),
        ReworkBlocker::NotNeighbours => t!("rework.blocked_neighbours"),
        ReworkBlocker::TooManyCommits => {
            t!("rework.blocked_many", count = gitxium_core::rework::MAX_COPIED)
        }
    }
}

impl ReworkView {
    fn new(
        repo: Entity<RepoState>,
        wish: Wish,
        plan: ReworkPlan,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = |ix: usize| {
            plan.commits
                .get(ix)
                .map_or_else(String::new, |commit| commit.message.clone())
        };
        let messages = match wish {
            Wish::Reword | Wish::Fixup => vec![text(0)],
            Wish::Squash => {
                let all: Vec<_> = plan
                    .commits
                    .iter()
                    .map(|commit| commit.message.as_str())
                    .collect();
                vec![all.join("\n\n")]
            }
            Wish::Drop => vec![],
        };
        let mut this = Self {
            repo,
            wish,
            plan,
            messages: vec![],
            autostash: false,
            refreshed: false,
            running: false,
            dialog: None,
            subscriptions: vec![],
        };
        for message in messages {
            this.add_message(message, window, cx);
        }
        this
    }

    fn add_message(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 12)
                .default_value(text)
        });
        self.subscriptions
            .push(cx.subscribe(&message, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }));
        self.messages.push(message);
    }

    fn blockers(&self) -> Vec<ReworkBlocker> {
        let blockers = self.plan.blockers.iter().copied();
        blockers
            .filter(|blocker| {
                *blocker != ReworkBlocker::Dirty || !self.autostash || !self.plan.can_autostash()
            })
            .collect()
    }

    fn change(&self, cx: &App) -> Option<Rework> {
        let texts: Vec<String> = self
            .messages
            .iter()
            .map(|message| message.read(cx).value().trim().to_owned())
            .collect();
        if texts.iter().any(String::is_empty) {
            return None;
        }
        let first = || texts[0].clone();
        match self.wish {
            Wish::Reword if self.plan.commits.first()?.message.trim() == texts[0] => None,
            Wish::Reword => Some(Rework::Reword(first())),
            Wish::Squash | Wish::Fixup => Some(Rework::Combine(Some(first()))),
            Wish::Drop => Some(Rework::Drop),
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(change) = self
            .change(cx)
            .filter(|_| !self.running && self.blockers().is_empty())
        else {
            return;
        };
        self.running = true;
        cx.notify();
        let (plan, autostash) = (self.plan.clone(), self.autostash);
        let work = self.repo.update(cx, |state, cx| {
            state.run(Op::new(self.wish.action()), cx, move |repo, _, _| {
                match repo.rework(&plan, &change, autostash) {
                    Ok(_) => Ok(true),
                    // Goes on in the changes view, with the banner above it
                    Err(error) if error.code == ErrorCode::Conflict => {
                        let stopped = repo.status()?.ongoing.is_some();
                        if stopped { Ok(false) } else { Err(error) }
                    }
                    Err(error) => Err(error),
                }
            })
        });
        let repo = self.repo.read(cx).repo.clone();
        let commits: Vec<String> = self.plan.commits.iter().map(|commit| commit.id.clone()).collect();
        let kind = self.wish.kind();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(finished) = work.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.running = false;
                    this.close(window, cx);
                    if !finished {
                        let text = t!("rework.stopped");
                        window.push_notification(
                            gpui_kit::component::notification::Notification::warning(text),
                            cx,
                        );
                    }
                });
                return;
            }
            // The error has been reported. What was written stays, on top of the state as it is now
            let now = cx
                .background_spawn(async move { repo.rework_plan(kind, &commits) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                if let Ok(now) = now
                    && now != this.plan
                {
                    this.plan = now;
                    this.refreshed = true;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// What it costs: new IDs, and trouble with what others already have.
    fn consequences(&self) -> (String, Option<String>) {
        let plan = &self.plan;
        let text = t!(
            "rework.rewritten",
            count = plan.rewritten,
            name = target_name(plan.branch.as_ref(), &plan.head)
        );
        let published = (plan.published > 0).then(|| t!("rework.published", count = plan.published));
        (text, published)
    }

    fn render_commits(&self, cx: &App) -> AnyElement {
        let more = self.plan.commits.len().saturating_sub(MAX_LISTED);
        v_flex()
            .text_color(cx.theme().muted_foreground)
            .children(self.plan.commits.iter().take(MAX_LISTED).map(|commit| {
                div()
                    .truncate()
                    .child(format!("{} {}", format::short_id(&commit.id), commit.subject()))
            }))
            .when(more > 0, |this| this.child(t!("app.publish.more", count = more)))
            .into_any_element()
    }

    fn confirm_label(&self) -> String {
        match self.wish {
            Wish::Reword => t!("rework.reword_confirm"),
            Wish::Squash | Wish::Fixup => t!("rework.combine_confirm", count = self.plan.commits.len()),
            Wish::Drop if matches!(self.plan.prediction, Some(Prediction::Conflicts { .. })) => {
                t!("rework.drop_confirm_conflicts")
            }
            Wish::Drop => t!("rework.drop_confirm", count = self.plan.commits.len()),
        }
    }
}

impl Render for ReworkView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let blockers = self.blockers();
        let is_dirty = self.plan.blockers.contains(&ReworkBlocker::Dirty);
        let (rewritten, published) = self.consequences();
        // Only what can be lifted here leaves the form open
        let usable = blockers
            .iter()
            .all(|blocker| *blocker == ReworkBlocker::Dirty && self.plan.can_autostash());
        let ready = blockers.is_empty() && self.change(cx).is_some() && !self.running;
        v_flex()
            .id("rework-view")
            .test_support()
            .gap_3()
            .text_sm()
            .when(self.wish != Wish::Reword, |this| {
                this.child(self.render_commits(cx))
            })
            .when(self.refreshed, |this| {
                this.child(warning(t!("rework.refreshed"), cx))
            })
            .children(
                blockers
                    .iter()
                    .filter(|blocker| **blocker != ReworkBlocker::Dirty || !usable)
                    .map(|blocker| warning(explain(*blocker, &self.plan), cx)),
            )
            .when(usable, |this| {
                this.when(
                    matches!(self.wish, Wish::Reword | Wish::Squash | Wish::Fixup),
                    |this| this.child(Textarea::new(&self.messages[0]).aria_label(t!("app.rewrite.message"))),
                )
                .children(
                    self.plan
                        .prediction
                        .as_ref()
                        .map(|prediction| prediction::render(Some(prediction), cx)),
                )
                .when(self.wish == Wish::Drop && self.plan.merges > 0, |this| {
                    this.child(t!("rework.merges_kept", count = self.plan.merges))
                })
                .when(is_dirty, |this| {
                    this.child(
                        Checkbox::new("rework-autostash")
                            .label(t!("merge.autostash"))
                            .checked(self.autostash)
                            .on_click(cx.listener(|this, checked: &bool, _, cx| {
                                this.autostash = *checked;
                                cx.notify();
                            })),
                    )
                })
                .child(
                    div()
                        .id("rework-effect")
                        .test_support()
                        .aria_label(rewritten.clone())
                        .child(rewritten),
                )
                .children(published.map(|text| warning(text, cx)))
                .child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .child(if self.wish == Wish::Drop {
                            t!("rework.drop_undo")
                        } else {
                            t!("rework.files_stay")
                        }),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("rework-cancel")
                            .label(if usable {
                                t!("app.common.cancel")
                            } else {
                                t!("app.common.close")
                            })
                            .disabled(self.running)
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .when(usable, |this| {
                        this.child(
                            Button::new("rework-apply")
                                .primary()
                                .label(self.confirm_label())
                                .loading(self.running)
                                .disabled(!ready)
                                .on_click(cx.listener(|this, _, window, cx| this.execute(window, cx))),
                        )
                    }),
            )
    }
}
