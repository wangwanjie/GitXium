//! All worktrees with what is in them, and folders that were left behind.

use std::{path::PathBuf, sync::Arc};

use gitxium_core::worktree::{WorktreeFiles, WorktreeInfo, WorktreeOverview, WorktreeUse};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, EventEmitter, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
};

use super::{RescueEvent, load, pending};
use crate::{
    actions::{AddWorktree, perform, registry},
    commands, format,
    icons::IconName,
    scrolling::Scrolls as _,
    state::{Load, RepoState},
};

pub struct WorktreesView {
    repo: Entity<RepoState>,
    overview: Load<Arc<WorktreeOverview>>,
}

impl EventEmitter<RescueEvent> for WorktreesView {}

/// A fact about a worktree, with the details in a tooltip.
struct Fact {
    text: String,
    color: Hsla,
    details: Option<String>,
}

impl WorktreesView {
    pub fn new(repo: Entity<RepoState>, _: &mut Context<Self>) -> Self {
        Self {
            repo,
            overview: Load::default(),
        }
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.read(cx).repo.clone();
        load(
            self,
            |this| &mut this.overview,
            repo,
            |repo| repo.worktree_overview().map(Arc::new),
            |_, _| {},
            cx,
        );
    }

    fn render_worktree(&self, info: &WorktreeInfo, cx: &mut Context<Self>) -> AnyElement {
        let worktree = &info.worktree;
        let here = worktree.path == self.repo.read(cx).path();
        let exists = info.files != WorktreeFiles::Missing;
        let name = match (&worktree.branch, &worktree.head) {
            (Some(branch), _) => branch.clone(),
            (None, Some(head)) => t!("app.worktree.detached", id = format::short_id(head)),
            (None, None) => t!("app.worktree.no_branch"),
        };
        let facts: Vec<_> = facts(info, here, cx)
            .into_iter()
            .enumerate()
            .map(|(ix, fact)| {
                div()
                    .id(("fact", ix))
                    .flex_none()
                    .text_xs()
                    .text_color(fact.color)
                    .child(fact.text)
                    .when_some(fact.details, |this, details| {
                        let details: SharedString = details.into();
                        this.tooltip(move |window, cx| Tooltip::new(details.clone()).build(window, cx))
                    })
            })
            .collect();
        let (open, reveal) = (worktree.path.clone(), worktree.path.clone());
        let (repo, removed) = (self.repo.clone(), worktree.clone());
        row(&worktree.path, cx)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(div().min_w_0().truncate().text_sm().font_medium().child(name))
                            .children(facts),
                    )
                    .child(path_text(&worktree.path, cx)),
            )
            .when(exists && !here, |this| {
                this.child(
                    Button::new("worktree-open")
                        .small()
                        .label(t!("app.worktree.open"))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(RescueEvent::OpenPath(PathBuf::clone(&open)));
                        })),
                )
            })
            .when(exists, |this| this.child(reveal_button(reveal)))
            .when(!here && !worktree.is_main, |this| {
                this.child(
                    Button::new("worktree-remove")
                        .small()
                        .ghost()
                        .label(t!("app.worktree.remove"))
                        .on_click(move |_, window, cx| {
                            commands::remove_worktree(&repo, &removed, window, cx);
                        }),
                )
            })
            .into_any_element()
    }
}

fn facts(info: &WorktreeInfo, here: bool, cx: &App) -> Vec<Fact> {
    let theme = cx.theme();
    let fact = |text: String, color: Hsla| Fact {
        text,
        color,
        details: None,
    };
    let mut facts = vec![];
    if info.worktree.is_main {
        facts.push(fact(t!("app.worktree.main"), theme.muted_foreground));
    }
    if here {
        facts.push(fact(t!("app.worktree.here"), theme.primary));
    }
    facts.push(match &info.files {
        WorktreeFiles::Clean => fact(t!("app.worktree.clean"), theme.success),
        WorktreeFiles::Changed { count } => fact(t!("app.worktree.changed", count = count), theme.warning),
        WorktreeFiles::Missing => fact(t!("app.worktree.missing"), theme.danger),
        WorktreeFiles::Unknown { reason } => Fact {
            details: Some(reason.clone()),
            ..fact(t!("app.worktree.unknown"), theme.danger)
        },
    });
    match &info.in_use {
        Some(WorktreeUse::Ongoing { .. }) => {
            facts.push(fact(t!("app.worktree.ongoing"), theme.warning));
        }
        Some(WorktreeUse::GitRunning) => facts.push(fact(t!("app.worktree.git_running"), theme.warning)),
        Some(WorktreeUse::Current) | None => {}
    }
    if info.worktree.locked {
        facts.push(Fact {
            details: info.lock_reason.clone().filter(|reason| !reason.is_empty()),
            ..fact(t!("app.worktree.locked"), theme.warning)
        });
    }
    facts
}

fn row(
    path: &std::path::Path,
    cx: &App,
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let theme = cx.theme();
    let path = path.display().to_string();
    h_flex()
        .id(SharedString::from(format!("overview:{path}")))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(path)
        .w_full()
        .px_4()
        .py_2()
        .gap_3()
        .border_b_1()
        .border_color(theme.border.opacity(0.6))
        .child(Icon::new(IconName::FolderTree).text_color(theme.muted_foreground))
}

fn path_text(path: &std::path::Path, cx: &App) -> impl IntoElement + use<> {
    div()
        .truncate()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(path.display().to_string())
}

fn reveal_button(path: PathBuf) -> Button {
    Button::new("worktree-reveal")
        .small()
        .ghost()
        .label(t!("app.file.reveal"))
        .on_click(move |_, _, cx| cx.reveal_path(&path))
}

impl Render for WorktreesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(overview) = self.overview.value.clone() else {
            let view = cx.entity();
            return pending(
                "worktrees-error",
                &self.overview,
                move |_, cx| view.update(cx, |this, cx| this.reload(cx)),
                window,
                cx,
            );
        };
        let rows: Vec<_> = overview
            .worktrees
            .iter()
            .map(|info| self.render_worktree(info, cx))
            .collect();
        let leftovers: Vec<_> = overview
            .leftovers
            .iter()
            .map(|path| {
                row(path, cx)
                    .child(div().flex_1().min_w_0().child(path_text(path, cx)))
                    .child(reveal_button(path.clone()))
            })
            .collect();
        let muted = cx.theme().muted_foreground;
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .flex_none()
                    .px_4()
                    .py_3()
                    .gap_3()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_sm()
                            .text_color(muted)
                            .child(t!("app.worktree.snapshots_note")),
                    )
                    .child(
                        Button::new("worktree-prune")
                            .small()
                            .ghost()
                            .label(t!("repo.worktree.prune"))
                            .on_click(|_, window, cx| perform(&registry::PRUNE_WORKTREES, None, window, cx)),
                    )
                    .child(
                        Button::new("worktree-repair")
                            .small()
                            .ghost()
                            .label(t!("repo.worktree.repair"))
                            .on_click(|_, window, cx| perform(&registry::REPAIR_WORKTREES, None, window, cx)),
                    )
                    .child(
                        Button::new("worktree-add")
                            .small()
                            .label(t!("app.command.add_worktree"))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(AddWorktree), cx)),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(v_flex().size_full().scrolls_y().children(rows).when(
                        !leftovers.is_empty(),
                        |this| {
                            this.child(
                                v_flex()
                                    .px_4()
                                    .pt_4()
                                    .pb_2()
                                    .child(div().text_sm().font_medium().child(t!("app.worktree.leftovers")))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(muted)
                                            .child(t!("app.worktree.leftovers_hint")),
                                    ),
                            )
                            .children(leftovers)
                        },
                    )),
            )
            .into_any_element()
    }
}
