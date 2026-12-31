//! Choosing how another branch gets into the current one, in words that say which branch moves where.

use std::collections::HashMap;

use gitxium_core::{
    integration::{IntegrationPlan, RebaseOptions, Strategy, StrategyBlocker},
    prediction::Prediction,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogId,
        h_flex,
        radio::{Radio, RadioGroup},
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
    commands, format,
    settings::settings,
    state::{Op, RepoState},
};

/// Incoming commits listed before the rest is only counted.
const MAX_LISTED: usize = 5;

pub struct IntegrationView {
    repo: Entity<RepoState>,
    plan: IntegrationPlan,
    strategy: Strategy,
    options: RebaseOptions,
    /// What was found out about conflicts so far. `None` stands for a question that is being worked on.
    predictions: HashMap<Question, Option<Prediction>>,
    /// Stops the work when nobody waits for it any more.
    cancel: Cancel,
    dialog: Option<DialogId>,
    /// Another branch moves, and is checked out for it. Only a rebase makes sense then.
    elsewhere: bool,
}

/// Merges of any kind conflict in the same files; a rebase does so depending on what it does with merges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Question {
    Merge,
    Rebase { keep_merges: bool },
}

impl Drop for IntegrationView {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub fn open(repo: &Entity<RepoState>, plan: IntegrationPlan, window: &mut Window, cx: &mut App) {
    show(repo, plan, Strategy::Merge, false, window, cx);
}

/// The same with a rebase chosen already.
pub fn open_rebase(repo: &Entity<RepoState>, plan: IntegrationPlan, window: &mut Window, cx: &mut App) {
    show(repo, plan, Strategy::Rebase, false, window, cx);
}

/// For a plan of `switch_rebase_plan`.
pub fn open_switch_rebase(
    repo: &Entity<RepoState>,
    plan: IntegrationPlan,
    window: &mut Window,
    cx: &mut App,
) {
    show(repo, plan, Strategy::Rebase, true, window, cx);
}

fn show(
    repo: &Entity<RepoState>,
    plan: IntegrationPlan,
    strategy: Strategy,
    elsewhere: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (source, name) = (source_name(&plan), target_name(plan.branch.as_ref(), &plan.head));
    let title = if elsewhere {
        t!("app.integrate.title_elsewhere", source = source, name = name)
    } else if strategy == Strategy::Rebase {
        t!("app.integrate.title_rebase", source = source, name = name)
    } else {
        t!("app.integrate.title", source = source, name = name)
    };
    let view = cx.new(|_| IntegrationView {
        repo: repo.clone(),
        plan,
        strategy,
        options: RebaseOptions::default(),
        predictions: HashMap::new(),
        cancel: Cancel::new(),
        dialog: None,
        elsewhere,
    });
    view.update(cx, |view, cx| view.predict(cx));
    let shown = view.clone();
    let id = window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(42.).to_pixels(window.rem_size()))
            .title(title.clone())
            .on_ok(|_, _, _| false)
            .child(shown.clone())
    });
    view.update(cx, |view, _| view.dialog = Some(id));
}

/// Commits chosen in the history have no name, so their ID is shortened.
fn source_name(plan: &IntegrationPlan) -> String {
    if plan.source == plan.source_head {
        format::short_id(&plan.source).to_owned()
    } else {
        plan.source_name().to_owned()
    }
}

impl IntegrationView {
    fn blocker(&self, strategy: Strategy) -> Option<StrategyBlocker> {
        self.plan.blocker_with(strategy, self.options)
    }

    fn question(&self) -> Option<Question> {
        match self.strategy {
            Strategy::FastForward => None,
            Strategy::Merge | Strategy::MergeCommit | Strategy::Squash => Some(Question::Merge),
            Strategy::Rebase => Some(Question::Rebase {
                keep_merges: self.options.keep_merges,
            }),
        }
    }

    /// Finds out in the background which files would conflict with the present choice.
    fn predict(&mut self, cx: &mut Context<Self>) {
        let Some(question) = self.question().filter(|_| self.blocker(self.strategy).is_none()) else {
            return;
        };
        if self.predictions.contains_key(&question) {
            return;
        }
        self.predictions.insert(question, None);
        let (repo, plan) = (self.repo.read(cx).repo.clone(), self.plan.clone());
        let (strategy, keep_merges, cancel) = (self.strategy, self.options.keep_merges, self.cancel.clone());
        let work = cx.background_spawn(async move { repo.predict(&plan, strategy, keep_merges, &cancel) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(prediction) => {
                        this.predictions.insert(question, Some(prediction));
                    }
                    // Only a forecast: without it the operation is as possible as before
                    Err(_) => {
                        this.predictions.remove(&question);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Says on the button what will happen.
    fn apply_label(&self, source: &str, name: &str) -> String {
        let prediction = self
            .question()
            .and_then(|question| self.predictions.get(&question));
        let conflicts = matches!(prediction, Some(Some(Prediction::Conflicts { .. })));
        let (incoming, own) = (self.plan.incoming_count, self.plan.own_count);
        match self.strategy {
            Strategy::Rebase if conflicts => t!("merge.apply_rebase_conflicts", count = own, source = source),
            Strategy::Rebase => t!("merge.apply_rebase", count = own, source = source),
            Strategy::Squash if conflicts => t!("merge.apply_squash_conflicts", source = source),
            Strategy::Squash => t!("app.integrate.apply_squash", source = source, name = name),
            _ if conflicts => t!("merge.apply_conflicts", source = source),
            Strategy::FastForward => t!("merge.apply_forward", count = incoming, source = source),
            Strategy::Merge if own == 0 => t!("merge.apply_forward", count = incoming, source = source),
            Strategy::Merge | Strategy::MergeCommit => {
                t!("merge.apply_merge", count = incoming, source = source)
            }
        }
    }

    fn set_options(&mut self, change: impl FnOnce(&mut RebaseOptions), cx: &mut Context<Self>) {
        change(&mut self.options);
        self.predict(cx);
        cx.notify();
    }

    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (strategy, options) = (self.strategy, self.options);
        if self.blocker(strategy).is_some() {
            return;
        }
        // A second click while the dialog fades out must not start it again
        let Some(id) = self.dialog.take() else {
            return;
        };
        window.close_dialog_by_id(id, cx);
        let plan = self.plan.clone();
        if self.elsewhere {
            commands::run(&self.repo.clone(), Op::new("switch.rebase"), cx, move |repo| {
                repo.switch_and_rebase(&plan, options.keep_merges)
            });
            return;
        }
        let name = if strategy == Strategy::Rebase {
            "rebase"
        } else {
            "merge"
        };
        commands::run_keeping_stash(&self.repo.clone(), Op::new(name), cx, move |repo| {
            repo.integrate_with(&plan, strategy, options)
        });
    }

    fn label(strategy: Strategy) -> String {
        match strategy {
            Strategy::FastForward => t!("app.integrate.forward"),
            Strategy::Merge => t!("app.integrate.merge"),
            Strategy::MergeCommit => t!("app.integrate.merge_commit"),
            Strategy::Squash => t!("app.integrate.squash"),
            Strategy::Rebase => t!("app.integrate.rebase"),
        }
    }

    /// What the current branch does; the other one never moves.
    fn describe(&self, strategy: Strategy, source: &str, name: &str) -> String {
        let count = self.plan.own_count;
        match strategy {
            Strategy::FastForward => t!("app.integrate.forward_effect", source = source, name = name),
            Strategy::Merge if count == 0 => {
                t!("app.integrate.forward_effect", source = source, name = name)
            }
            Strategy::Merge | Strategy::MergeCommit => {
                t!("app.integrate.merge_effect", source = source, name = name)
            }
            Strategy::Squash => t!("app.integrate.squash_effect", source = source, name = name),
            Strategy::Rebase => {
                t!(
                    "app.integrate.rebase_effect",
                    source = source,
                    name = name,
                    count = count
                )
            }
        }
    }

    fn explain(blocker: StrategyBlocker) -> String {
        match blocker {
            StrategyBlocker::Ongoing => t!("app.rewrite.blocked_ongoing"),
            StrategyBlocker::UpToDate => t!("app.integrate.up_to_date"),
            StrategyBlocker::Unrelated => t!("app.integrate.unrelated"),
            StrategyBlocker::Diverged => t!("app.integrate.diverged"),
            StrategyBlocker::Dirty => t!("app.rewrite.blocked_dirty"),
            StrategyBlocker::Staged => t!("app.replay.staged"),
        }
    }
}

impl Render for IntegrationView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let plan = &self.plan;
        let source = source_name(plan);
        let name = target_name(plan.branch.as_ref(), &plan.head);
        let blocker = self.blocker(self.strategy);
        let muted = cx.theme().muted_foreground;
        let mut warnings = Vec::new();
        if self.strategy == Strategy::Rebase && blocker.is_none() {
            if plan.needs_force(self.strategy) {
                warnings.push(t!("merge.needs_force", count = plan.own_published));
            }
            if plan.own_merges > 0 && !self.options.keep_merges {
                warnings.push(t!("app.integrate.rebase_merges", count = plan.own_merges));
            }
        }
        warnings.extend(blocker.map(Self::explain));
        let prediction = self
            .question()
            .filter(|_| blocker.is_none())
            .and_then(|question| self.predictions.get(&question))
            .map(|prediction| prediction::render(prediction.as_ref(), cx));
        let label = self.apply_label(&source, &name);
        let (dirty, merges) = (plan.dirty, plan.own_merges);
        let rebases = self.strategy == Strategy::Rebase;
        // Everyday mode does not talk about rebasing and the like
        let offered: &[Strategy] = if self.elsewhere {
            &[Strategy::Rebase]
        } else if settings(cx).simple {
            &[Strategy::Merge]
        } else {
            &Strategy::ALL
        };
        let more = plan.incoming_count.saturating_sub(MAX_LISTED);
        v_flex()
            .id("integration-view")
            .test_support()
            .gap_3()
            .text_sm()
            .child(if self.elsewhere {
                t!(
                    "app.integrate.intro_elsewhere",
                    source = source,
                    name = name,
                    incoming = plan.incoming_count,
                    own = plan.own_count
                )
            } else {
                t!(
                    "app.integrate.intro",
                    source = source,
                    name = name,
                    incoming = plan.incoming_count,
                    own = plan.own_count
                )
            })
            .when(plan.incoming_count > 0, |this| {
                this.child(
                    v_flex()
                        .text_color(muted)
                        .children(
                            // The latest ones say most about what comes in
                            plan.incoming.iter().rev().take(MAX_LISTED).map(|title| {
                                div().truncate().child(format!(
                                    "{} {}",
                                    format::short_id(&title.id),
                                    title.subject
                                ))
                            }),
                        )
                        .when(more > 0, |this| this.child(t!("app.publish.more", count = more))),
                )
            })
            .when(!self.elsewhere, |this| {
                this.child(
                    RadioGroup::vertical("strategy")
                        .selected_index(offered.iter().position(|strategy| *strategy == self.strategy))
                        .children(offered.iter().enumerate().map(|(ix, strategy)| {
                            let available = self.plan.blocker(*strategy).is_none();
                            Radio::new(("strategy", ix)).label(Self::label(*strategy)).child(
                                div().text_xs().text_color(muted).child(if available {
                                    self.describe(*strategy, &source, &name)
                                } else {
                                    self.plan
                                        .blocker(*strategy)
                                        .map(Self::explain)
                                        .unwrap_or_default()
                                }),
                            )
                        }))
                        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                            if let Some(strategy) = offered.get(*ix) {
                                this.strategy = *strategy;
                                this.predict(cx);
                                cx.notify();
                            }
                        })),
                )
            })
            .when(rebases && merges > 0, |this| {
                this.child(
                    Checkbox::new("keep-merges")
                        .label(t!("merge.keep_merges", count = merges))
                        .checked(self.options.keep_merges)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.set_options(|options| options.keep_merges = *checked, cx);
                        })),
                )
            })
            // What is not committed belongs to the branch that is left
            .when(rebases && dirty && !self.elsewhere, |this| {
                this.child(
                    Checkbox::new("autostash")
                        .label(t!("merge.autostash"))
                        .checked(self.options.autostash)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.set_options(|options| options.autostash = *checked, cx);
                        })),
                )
            })
            .children(prediction)
            .children(warnings.into_iter().map(|text| warning(text, cx)))
            .child(div().text_color(muted).child(if self.elsewhere {
                t!("app.integrate.undo_elsewhere", source = source, name = name)
            } else {
                t!("app.integrate.undo", source = source)
            }))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("integrate-cancel")
                            .label(t!("app.common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("integrate-apply")
                            .primary()
                            .label(label)
                            .disabled(blocker.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.execute(window, cx))),
                    ),
            )
    }
}
