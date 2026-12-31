//! Dialogs that put mistakes in local commits right: the wrong branch, the wrong author, or a file too many.
//!
//! All of them work alike. What would happen is worked out in the background whenever something is chosen, the button
//! only works while that is up to date, and it does exactly what is on screen.

mod author;
mod file;
mod moving;

use std::{cell::Cell, time::Duration};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    fixes::{FixBlocker, MAX_REWRITTEN},
    rewrite::CommitTitle,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogId,
        h_flex, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{
    rebase_plan::{subject_of, warning},
    split::describe_obstacle,
};
use crate::{
    format,
    state::{Op, RepoEvent, RepoState},
};

pub use self::{author::open as open_author, file::open as open_file, moving::open as open_move};

/// Names listed before the rest is only counted.
const MAX_LISTED: usize = 6;
/// Nobody wants an answer for every letter of a name.
const TYPING: Duration = Duration::from_millis(250);

/// What the dialogs have in common.
struct Preview<P> {
    repo: Entity<RepoState>,
    plan: Option<Result<P>>,
    /// Works out the plan for what is chosen now. A newer choice replaces it.
    planning: Option<Task<()>>,
    /// Something else has been chosen since the plan was made. A plan that is only looked at again, because the
    /// repository was refreshed, stays usable: carrying it out compares it with the repository anyway.
    outdated: bool,
    running: bool,
    dialog: Option<DialogId>,
    _subscription: Subscription,
}

trait Fix: Render + Sized + 'static {
    type Request: Send + 'static;
    type Plan: Send + 'static;

    fn preview(&mut self) -> &mut Preview<Self::Plan>;

    /// What is chosen; `None` while something is missing.
    fn request(&self, cx: &App) -> Option<Self::Request>;

    fn look(repo: &Repository, request: &Self::Request) -> Result<Self::Plan>;

    /// Runs after a new plan has arrived.
    fn planned(&mut self, _: &mut Context<Self>) {}
}

impl<P: Send + 'static> Preview<P> {
    fn new<F: Fix<Plan = P>>(repo: &Entity<RepoState>, cx: &mut Context<F>) -> Self {
        let subscription = cx.subscribe(repo, |this: &mut F, _, event: &RepoEvent, cx| {
            // The last word is spoken under the lock, but the text should not be wrong until then
            if matches!(event, RepoEvent::Status | RepoEvent::Refs) && !this.preview().running {
                refresh(this, Duration::ZERO, cx);
            }
        });
        Self {
            repo: repo.clone(),
            plan: None,
            planning: None,
            outdated: false,
            running: false,
            dialog: None,
            _subscription: subscription,
        }
    }

    /// The plan, unless something else has been chosen since.
    fn current(&self) -> Option<&P> {
        self.plan
            .as_ref()
            .filter(|_| !self.outdated)
            .and_then(|plan| plan.as_ref().ok())
    }

    fn known(&self) -> Option<&P> {
        self.plan.as_ref().and_then(|plan| plan.as_ref().ok())
    }
}

/// Works out the plan for another choice, after a pause while somebody types.
fn replan<F: Fix>(view: &mut F, pause: Duration, cx: &mut Context<F>) {
    view.preview().outdated = true;
    refresh(view, pause, cx);
}

fn refresh<F: Fix>(view: &mut F, pause: Duration, cx: &mut Context<F>) {
    let request = view.request(cx);
    let preview = view.preview();
    let Some(request) = request else {
        preview.plan = None;
        preview.planning = None;
        cx.notify();
        return;
    };
    let repo = preview.repo.read(cx).repo.clone();
    let task = cx.spawn(async move |this, cx| {
        if !pause.is_zero() {
            cx.background_executor().timer(pause).await;
        }
        let plan = cx.background_spawn(async move { F::look(&repo, &request) }).await;
        let _ = this.update(cx, |this, cx| {
            let preview = this.preview();
            preview.plan = Some(plan);
            preview.planning = None;
            preview.outdated = false;
            this.planned(cx);
            cx.notify();
        });
    });
    view.preview().planning = Some(task);
    cx.notify();
}

/// Carries out what is on screen, and closes the dialog once it worked. Errors are reported like any other.
fn carry_out<F: Fix>(
    view: &mut F,
    action: &'static str,
    work: impl FnOnce(&Repository) -> Result<()> + Send + 'static,
    window: &mut Window,
    cx: &mut Context<F>,
) {
    let preview = view.preview();
    if preview.running {
        return;
    }
    preview.running = true;
    let repo = preview.repo.clone();
    cx.notify();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::new(action), cx, move |repo, _, _| work(repo))
    });
    cx.spawn_in(window, async move |this, cx| {
        let done = work.await.is_some();
        let _ = this.update_in(cx, |this, window, cx| {
            this.preview().running = false;
            if done {
                close(this, window, cx);
            } else {
                replan(this, Duration::ZERO, cx);
            }
        });
    })
    .detach();
}

fn close<F: Fix>(view: &mut F, window: &mut Window, cx: &mut Context<F>) {
    if let Some(id) = view.preview().dialog.take() {
        window.close_dialog_by_id(id, cx);
    }
}

fn show<F: Fix>(
    view: Entity<F>,
    title: String,
    focus: Option<FocusHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    let shown = view.clone();
    let title: SharedString = title.into();
    let focus_once = Cell::new(true);
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false)
            && let Some(focus) = &focus
        {
            focus.focus(window, cx);
        }
        let closing = shown.clone();
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(44.).to_pixels(window.rem_size()))
            .title(title.clone())
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, _, cx| closing.update(cx, |view, _| !view.preview().running))
            .child(shown.clone())
    });
    view.update(cx, |view, cx| {
        view.preview().dialog = Some(id);
        replan(view, Duration::ZERO, cx);
    });
}

fn describe_blocker(blocker: &FixBlocker) -> String {
    match blocker {
        FixBlocker::Ongoing => t!("app.rewrite.blocked_ongoing"),
        FixBlocker::OtherWorktree(path) => t!("app.rewrite.blocked_worktree", path = path.display()),
        FixBlocker::Detached => t!("fixes.blocked.detached"),
        FixBlocker::NotIncluded => t!("fixes.blocked.not_included"),
        FixBlocker::First => t!("fixes.blocked.first"),
        FixBlocker::TooManyCommits => t!("fixes.blocked.many", count = MAX_REWRITTEN),
        FixBlocker::Published(count) => t!("fixes.blocked.published", count = count),
        FixBlocker::NothingUnpushed => t!("fixes.blocked.nothing_unpushed"),
        FixBlocker::NothingToChange => t!("fixes.blocked.nothing_to_change"),
        FixBlocker::SameBranch => t!("fixes.blocked.same_branch"),
        FixBlocker::TargetElsewhere(path) => t!("fixes.blocked.target_elsewhere", path = path.display()),
        FixBlocker::InTheWay(files) => t!("fixes.blocked.in_the_way", files = listed(files)),
        FixBlocker::NotInUnpushed => t!("fixes.blocked.not_in_unpushed"),
        FixBlocker::NothingLeft => t!("fixes.blocked.nothing_left"),
        FixBlocker::Obstacle(obstacle) => describe_obstacle(obstacle),
    }
}

/// Why there is no plan at all.
fn describe_error(error: &GitError) -> String {
    match error.code {
        ErrorCode::AlreadyExists => t!("fixes.move.exists"),
        ErrorCode::NotFound => t!("fixes.move.missing"),
        ErrorCode::InvalidArgument => t!("fixes.invalid"),
        _ => format!("{}\n{}", format::error_title(error), format::error_hint(error)),
    }
}

fn listed(names: &[String]) -> String {
    super::split::listed(names).join(", ")
}

fn subjects(titles: &[CommitTitle]) -> String {
    let names: Vec<String> = titles.iter().map(|title| subject_of(&title.subject)).collect();
    listed(&names)
}

/// New IDs, lost signatures and what keeps the old commits.
fn describe_rewriting(rewritten: String, signed: usize, kept_by: &[String]) -> Vec<String> {
    let mut lines = vec![rewritten];
    if signed > 0 {
        lines.push(t!("app.split.effect_signed", count = signed));
    }
    if !kept_by.is_empty() {
        lines.push(t!("app.split.effect_kept", names = listed(kept_by)));
    }
    lines
}

/// What would happen, or what is in the way.
struct Told {
    warnings: Vec<String>,
    effects: Vec<String>,
}

fn render_told(told: Told, cx: &App) -> AnyElement {
    let text = told.effects.join("\n");
    v_flex()
        .gap_2()
        .children(told.warnings.into_iter().map(|text| {
            div()
                .id(SharedString::from(text.clone()))
                .child(warning(text, cx))
        }))
        .when(!text.is_empty(), |this| {
            this.child(
                v_flex()
                    .id("fix-effect")
                    .test_support()
                    .aria_label(text.clone())
                    .gap_1()
                    .children(told.effects.into_iter().map(|line| div().child(line))),
            )
        })
        .into_any_element()
}

/// The reasons against it, or `None` when it can be done.
fn blocked(blockers: &[FixBlocker], cx: &App) -> Option<AnyElement> {
    if blockers.is_empty() {
        return None;
    }
    let reasons: Vec<String> = blockers.iter().map(describe_blocker).collect();
    Some(
        v_flex()
            .id("fix-blocked")
            .test_support()
            .aria_label(reasons.join("\n"))
            .gap_2()
            .children(reasons.into_iter().map(|reason| warning(reason, cx)))
            .into_any_element(),
    )
}

/// The last line of each dialog.
fn render_buttons<F: Fix>(
    label: String,
    ready: bool,
    running: bool,
    back: Option<AnyElement>,
    cx: &mut Context<F>,
    apply: fn(&mut F, &mut Window, &mut Context<F>),
) -> AnyElement {
    h_flex()
        .gap_2()
        .children(back)
        .child(div().flex_1())
        .child(
            Button::new("fix-cancel")
                .label(t!("app.common.cancel"))
                .disabled(running)
                .on_click(cx.listener(|this, _, window, cx| close(this, window, cx))),
        )
        .child(
            Button::new("fix-apply")
                .primary()
                .label(label)
                .loading(running)
                .disabled(!ready || running)
                .on_click(cx.listener(move |this, _, window, cx| apply(this, window, cx))),
        )
        .into_any_element()
}
