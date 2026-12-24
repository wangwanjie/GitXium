//! Choosing how another branch gets into the current one, in words that say which branch moves where.

use gitxium_core::integration::{IntegrationPlan, Strategy, StrategyBlocker};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogId,
        h_flex,
        radio::{Radio, RadioGroup},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::rebase_plan::{target_name, warning};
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
    dialog: Option<DialogId>,
}

pub fn open(repo: &Entity<RepoState>, plan: IntegrationPlan, window: &mut Window, cx: &mut App) {
    let title = t!(
        "app.integrate.title",
        source = source_name(&plan),
        name = target_name(plan.branch.as_ref(), &plan.head)
    );
    let view = cx.new(|_| IntegrationView {
        repo: repo.clone(),
        plan,
        strategy: Strategy::Merge,
        dialog: None,
    });
    let shown = view.clone();
    let id = window.open_dialog(cx, move |dialog, window, _| {
        dialog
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
    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let strategy = self.strategy;
        if self.plan.blocker(strategy).is_some() {
            return;
        }
        // A second click while the dialog fades out must not start it again
        let Some(id) = self.dialog.take() else {
            return;
        };
        window.close_dialog_by_id(id, cx);
        let plan = self.plan.clone();
        let name = if strategy == Strategy::Rebase {
            "rebase"
        } else {
            "merge"
        };
        commands::run(&self.repo.clone(), Op::new(name), cx, move |repo| {
            repo.integrate(&plan, strategy)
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
        let blocker = plan.blocker(self.strategy);
        let muted = cx.theme().muted_foreground;
        let mut warnings = Vec::new();
        if self.strategy == Strategy::Rebase && blocker.is_none() {
            if plan.own_published > 0 {
                warnings.push(t!("app.integrate.rebase_published", count = plan.own_published));
            }
            if plan.own_merges > 0 {
                warnings.push(t!("app.integrate.rebase_merges", count = plan.own_merges));
            }
        }
        warnings.extend(blocker.map(Self::explain));
        // Everyday mode does not talk about rebasing and the like
        let offered: &[Strategy] = if settings(cx).simple {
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
            .child(t!(
                "app.integrate.intro",
                source = source,
                name = name,
                incoming = plan.incoming_count,
                own = plan.own_count
            ))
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
            .child(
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
                            cx.notify();
                        }
                    })),
            )
            .children(warnings.into_iter().map(|text| warning(text, cx)))
            .child(
                div()
                    .text_color(muted)
                    .child(t!("app.integrate.undo", source = source)),
            )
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
                            .label(match self.strategy {
                                Strategy::Rebase => {
                                    t!("app.integrate.apply_rebase", source = source, name = name)
                                }
                                Strategy::Squash => {
                                    t!("app.integrate.apply_squash", source = source, name = name)
                                }
                                _ => t!("app.integrate.apply_merge", source = source, name = name),
                            })
                            .disabled(blocker.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.execute(window, cx))),
                    ),
            )
    }
}
