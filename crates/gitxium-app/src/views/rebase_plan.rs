//! Rearranging the latest commits: order, combine, reword and remove, with the result next to it. Nothing is written
//! until the user confirms.

use std::{cell::Cell, rc::Rc};

use gitxium_core::{
    integrate::RebaseAction,
    integration::RebaseOptions,
    rebuild::Obstacle,
    rewrite::{CommitTitle, RebaseBlocker, RebasePlan, Rewritten},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogId,
        h_flex,
        input::{InputEvent, Textarea, TextareaState},
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::{ScrollableElement as _, Scrollbar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{common, split::describe_obstacle};
use crate::{
    actions::{
        Activate, LIST_CONTEXT, MoveItemDown, MoveItemUp, SelectFirst, SelectLast, SelectNext, SelectPrevious,
    },
    commands,
    dialogs::{Confirmation, confirm},
    format,
    icons::IconName,
    state::{
        Op, RepoState,
        rebase_draft::{DraftProblem, RebaseDraft},
    },
    windows,
};

/// Results a confirmation lists before it only counts the rest.
const MAX_LISTED: usize = 8;

/// The row being dragged.
struct DraggedRow(usize);

struct DragPreview(SharedString);

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(rems(20.))
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .text_sm()
            .truncate()
            .child(self.0.clone())
    }
}

pub struct RebasePlanView {
    repo: Entity<RepoState>,
    plan: RebasePlan,
    draft: RebaseDraft,
    /// What the user allowed so that the history can be organized in spite of uncommitted changes.
    options: RebaseOptions,
    selected: usize,
    editor: Entity<TextareaState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    dialog: Option<DialogId>,
    /// The rebase is running, so nothing may change and the dialog stays.
    running: bool,
    /// The repository moved on; this is what it looks like now.
    newer: Option<RebasePlan>,
    /// Why the last try was refused; gone with the next change.
    refused: Option<Obstacle>,
    _subscription: Subscription,
}

pub fn open(repo: &Entity<RepoState>, plan: RebasePlan, window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| RebasePlanView::new(repo.clone(), plan, window, cx));
    let focus = view.read(cx).focus.clone();
    let focus_once = Cell::new(true);
    let shown = view.clone();
    let id = window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false) {
            focus.focus(window, cx);
        }
        let closing = shown.clone();
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(62.).to_pixels(window.rem_size()))
            .title(t!("app.rewrite.title"))
            // A click beside the dialog must not throw the arrangement away
            .overlay_closable(false)
            .on_ok(|_, _, _| false)
            .on_cancel(move |_, window, cx| closing.update(cx, |view, cx| view.may_close(window, cx)))
            .child(shown.clone())
    });
    view.update(cx, |view, _| view.dialog = Some(id));
    let unsaved = view.downgrade();
    repo.update(cx, |state, _| {
        state.unsaved_plan = Some(Rc::new(move |cx| {
            let view = unsaved.upgrade();
            view.is_some_and(|view| view.read(cx).draft.is_changed())
        }));
    });
}

/// The checked-out branch as named in sentences.
pub(super) fn target_name(branch: Option<&String>, head: &str) -> String {
    match branch {
        Some(name) => name.clone(),
        None => t!("app.branch.detached", id = format::short_id(head)),
    }
}

fn action_label(action: RebaseAction) -> String {
    match action {
        RebaseAction::Pick => t!("app.rewrite.pick"),
        RebaseAction::Reword => t!("app.rewrite.reword"),
        RebaseAction::Squash => t!("app.rewrite.squash"),
        RebaseAction::Fixup => t!("app.rewrite.fixup"),
        RebaseAction::Drop => t!("app.rewrite.drop"),
    }
}

pub(super) fn subject_of(message: &str) -> String {
    match message.lines().next().unwrap_or_default() {
        "" => t!("app.history.no_subject"),
        subject => subject.to_owned(),
    }
}

fn describe(blocker: &RebaseBlocker) -> String {
    match blocker {
        RebaseBlocker::NotAnAncestor => t!("app.rewrite.blocked_ancestor"),
        RebaseBlocker::NoCommits => t!("app.rewrite.blocked_none"),
        RebaseBlocker::TooManyCommits => {
            t!(
                "app.rewrite.blocked_many",
                count = gitxium_core::rewrite::MAX_COMMITS
            )
        }
        RebaseBlocker::Ongoing => t!("app.rewrite.blocked_ongoing"),
        RebaseBlocker::Dirty => t!("app.rewrite.blocked_dirty"),
        RebaseBlocker::OtherWorktree(path) => t!("app.rewrite.blocked_worktree", path = path.display()),
    }
}

impl RebasePlanView {
    fn new(repo: Entity<RepoState>, plan: RebasePlan, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| TextareaState::new(window, cx).auto_grow(5, 9));
        let subscription = cx.subscribe_in(&editor, window, |this, editor, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) && !this.running {
                let text = editor.read(cx).value().to_string();
                this.draft.set_message(this.selected, &text);
                this.refused = None;
                cx.notify();
            }
        });
        let mut this = Self {
            repo,
            draft: RebaseDraft::new(plan.commits.clone()),
            plan,
            options: RebaseOptions::default(),
            selected: 0,
            editor,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            dialog: None,
            running: false,
            newer: None,
            refused: None,
            _subscription: subscription,
        };
        this.show_message(window, cx);
        this
    }

    fn target(&self) -> String {
        target_name(self.plan.branch.as_ref(), &self.plan.head)
    }

    fn blocked(&self) -> bool {
        !self.plan.blockers_with(self.options).is_empty()
    }

    /// Goes on with whatever can be allowed for this plan.
    fn allow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.options = RebaseOptions {
            autostash: true,
            keep_merges: true,
        };
        self.show_message(window, cx);
        self.focus.focus(window, cx);
        cx.notify();
    }

    /// Puts the message of the selected result into the editor.
    fn show_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.draft.message(self.selected).unwrap_or_default();
        self.editor.update(cx, |editor, cx| {
            if editor.value().as_ref() != text {
                editor.set_value(text, window, cx);
            }
        });
    }

    fn select(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.selected = row.min(self.draft.steps().len().saturating_sub(1));
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        self.show_message(window, cx);
        cx.notify();
    }

    fn edit(&mut self, window: &mut Window, cx: &mut Context<Self>, change: impl FnOnce(&mut RebaseDraft)) {
        if self.running || self.blocked() {
            return;
        }
        change(&mut self.draft);
        self.refused = None;
        self.show_message(window, cx);
        cx.notify();
    }

    fn move_row(&mut self, from: usize, to: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || to >= self.draft.steps().len() {
            return;
        }
        self.edit(window, cx, |draft| draft.move_step(from, to));
        self.select(to, window, cx);
    }

    fn set_action(&mut self, row: usize, action: RebaseAction, window: &mut Window, cx: &mut Context<Self>) {
        self.select(row, window, cx);
        if action != RebaseAction::Reword {
            self.edit(window, cx, |draft| draft.set_action(row, action));
            return;
        }
        // Rewording starts with typing. Until then the commit is simply kept
        let current = self.draft.steps().get(row).map(|step| step.action);
        if !matches!(current, Some(RebaseAction::Pick | RebaseAction::Reword)) {
            self.edit(window, cx, |draft| draft.set_action(row, RebaseAction::Pick));
        }
        self.focus_editor(window, cx);
    }

    fn focus_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.draft.message(self.selected).is_some() && !self.draft.is_merge(self.selected) {
            self.editor.update(cx, |editor, cx| editor.focus(window, cx));
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        let modifiers = keystroke.modifiers;
        if modifiers.secondary(cx) && keystroke.key == "z" {
            self.edit(window, cx, |draft| {
                if modifiers.shift {
                    draft.redo();
                } else {
                    draft.undo();
                }
            });
            cx.stop_propagation();
            return;
        }
        if modifiers.modified() {
            return;
        }
        let action = match keystroke.key.as_str() {
            "p" => RebaseAction::Pick,
            "r" => RebaseAction::Reword,
            "s" => RebaseAction::Squash,
            "f" => RebaseAction::Fixup,
            "d" => RebaseAction::Drop,
            _ => return,
        };
        self.set_action(self.selected, action, window, cx);
        // Otherwise the letter would also be typed into the editor that just got the focus
        window.prevent_default();
        cx.stop_propagation();
    }

    /// Whether the dialog may close at once. Asks before an arrangement is lost.
    fn may_close(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.running {
            return false;
        }
        if !self.draft.is_changed() {
            return true;
        }
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            confirm(
                Confirmation {
                    title: t!("app.rewrite.discard_title"),
                    effect: t!("app.rewrite.discard_effect"),
                    scope: t!("app.rewrite.discard_scope"),
                    undo: t!("app.rewrite.discard_undo"),
                    confirm: t!("app.rewrite.discard"),
                },
                window,
                cx,
                move |window, cx| view.update(cx, |view, cx| view.close(window, cx)),
            );
        });
        false
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    /// Closes the arrangement, asking first when it would be lost, and splits the commit instead.
    fn split(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.draft.commit(row).map(|commit| commit.id.clone()) else {
            return;
        };
        if !self.may_close(window, cx) {
            return;
        }
        self.close(window, cx);
        let repo = self.repo.clone();
        window.defer(cx, move |window, cx| {
            commands::split_commit(&repo, commit, window, cx)
        });
    }

    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running
            || self.blocked()
            || self.newer.is_some()
            || self.refused.is_some()
            || self.draft.problem().is_some()
        {
            return;
        }
        if !self.plan.has_merges() {
            let (published, signed) = (self.plan.published(), self.draft.signed());
            self.confirm(published, signed, window, cx);
            return;
        }
        // Whether the merges can be made again is known only after trying
        self.running = true;
        cx.notify();
        let (plan, steps) = (self.plan.clone(), self.draft.plan());
        let work = self.repo.update(cx, |repo, cx| {
            repo.run(Op::quiet("app.rewrite.checking"), cx, move |repo, _, _| {
                repo.rebuild_preview(&plan, &steps)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                match result {
                    Some(Ok(preview)) => {
                        // Asked over this repository, wherever its tab is by now
                        let view = cx.entity();
                        windows::present(&this.repo, cx, move |window, cx| {
                            view.update(cx, |view, cx| {
                                view.confirm(preview.published, preview.signed, window, cx);
                            });
                        });
                    }
                    Some(Err(obstacle)) => this.refused = Some(obstacle),
                    // Reported already
                    None => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn confirm(&mut self, published: usize, signed: usize, window: &mut Window, cx: &mut Context<Self>) {
        let results = self.draft.result();
        let mut scope: Vec<String> = results
            .iter()
            .take(MAX_LISTED)
            .map(|(message, _)| subject_of(message))
            .collect();
        if results.len() > MAX_LISTED {
            scope.push(t!("app.publish.more", count = results.len() - MAX_LISTED));
        }
        if results.is_empty() {
            scope.push(t!("app.rewrite.all_dropped"));
        }
        let mut effect = vec![t!(
            "app.rewrite.effect",
            name = self.target(),
            before = self.plan.commits.len(),
            after = results.len()
        )];
        if self.draft.dropped() > 0 {
            effect.push(t!("app.rewrite.effect_dropped", count = self.draft.dropped()));
        }
        if self.options.autostash {
            effect.push(t!("merge.autostash"));
        }
        if published > 0 {
            effect.push(t!("app.rewrite.effect_published", count = published));
        }
        if signed > 0 {
            effect.push(t!("app.split.effect_signed", count = signed));
        }
        if self.plan.has_merges() {
            effect.push(t!("app.rewrite.effect_merges"));
            effect.push(t!("app.split.effect_hooks"));
        }
        let spec = Confirmation {
            title: t!("app.rewrite.confirm_title", name = self.target()),
            effect: effect.join("\n"),
            scope: scope.join("\n"),
            undo: t!("app.rewrite.undo"),
            confirm: t!("app.rewrite.confirm"),
        };
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            confirm(spec, window, cx, move |window, cx| {
                view.update(cx, |view, cx| view.execute(window, cx));
            });
        });
    }

    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.running || self.draft.problem().is_some() {
            return;
        }
        self.running = true;
        cx.notify();
        let (plan, steps, options) = (self.plan.clone(), self.draft.plan(), self.options);
        let work = self.repo.update(cx, |repo, cx| {
            repo.run(Op::new("rebase.interactive"), cx, move |repo, _, _| {
                repo.rebase_planned_with(&plan, &steps, options)
            })
        });
        let repo = self.repo.read(cx).repo.clone();
        let base = self.plan.base.id.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            if let Some(result) = result {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.running = false;
                    this.close(window, cx);
                    window.defer(cx, move |window, cx| show_result(&result, window, cx));
                });
                return;
            }
            // The error has been reported. Find out whether the rebase stopped halfway or never began
            let now = cx.background_spawn(async move { repo.rebase_plan(&base) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.running = false;
                match now {
                    // Conflicts are resolved in the changes view, with the banner above it
                    Ok(now) if now.blockers.contains(&RebaseBlocker::Ongoing) => this.close(window, cx),
                    Ok(now) if now != this.plan => this.newer = Some(now),
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Starts over with the current state of the repository.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(plan) = self.newer.take() {
            self.draft = RebaseDraft::new(plan.commits.clone());
            self.plan = plan;
            self.refused = None;
            self.select(0, window, cx);
            // The button that was just pressed is gone, and the focus would go with it
            self.focus.focus(window, cx);
        }
    }

    fn render_row(&self, row: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let step = self.draft.steps().get(row)?;
        let commit = self.draft.commit(row)?;
        let theme = cx.theme();
        let selected = row == self.selected;
        let dropped = step.action == RebaseAction::Drop;
        let merge = commit.is_merge();
        let combined = matches!(step.action, RebaseAction::Squash | RebaseAction::Fixup);
        let subject: SharedString = subject_of(commit.subject()).into();
        let action = if merge {
            t!("app.rewrite.merge")
        } else {
            action_label(step.action)
        };
        let last = self.draft.steps().len() - 1;
        let view = cx.entity();
        let menu_view = view.clone();
        let line = theme.primary;
        let preview = subject.clone();
        Some(
            h_flex()
                .id(SharedString::from(format!("draft:{row}")))
                .test_support()
                .role(gpui_kit::Role::ListItem)
                .aria_label(format!("{action} {subject}"))
                .aria_selected(selected)
                .h(rems(2.2))
                .w_full()
                .px_2()
                .gap_2()
                .text_sm()
                .border_t_2()
                .border_color(gpui_kit::transparent_black())
                .when(selected, |this| this.bg(common::selection(cx)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.focus.focus(window, cx);
                        this.select(row, window, cx);
                    }),
                )
                .on_drag(DraggedRow(row), move |_, _, _, cx| {
                    let subject = preview.clone();
                    cx.new(|_| DragPreview(subject))
                })
                .drag_over::<DraggedRow>(move |style, _, _, _| style.border_color(line))
                .on_drop(cx.listener(move |this, dragged: &DraggedRow, window, cx| {
                    this.move_row(dragged.0, row, window, cx);
                }))
                .child(
                    Icon::new(IconName::GripVertical)
                        .small()
                        .text_color(theme.muted_foreground),
                )
                .child(
                    div().w(rems(9.5)).flex_none().child(
                        Button::new(SharedString::from(format!("action:{row}")))
                            .xsmall()
                            .label(action)
                            .dropdown_caret(!merge)
                            .disabled(self.running || merge)
                            .dropdown_menu(move |menu, _, _| {
                                [
                                    RebaseAction::Pick,
                                    RebaseAction::Reword,
                                    RebaseAction::Squash,
                                    RebaseAction::Fixup,
                                    RebaseAction::Drop,
                                ]
                                .into_iter()
                                .fold(menu, |menu, action| {
                                    let view = menu_view.clone();
                                    menu.item(PopupMenuItem::new(action_label(action)).on_click(
                                        move |_, window, cx| {
                                            view.update(cx, |view, cx| {
                                                view.set_action(row, action, window, cx);
                                            });
                                        },
                                    ))
                                })
                            }),
                    ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .font_family(theme.mono_font_family.clone())
                        .text_color(theme.muted_foreground)
                        .child(format::short_id(&commit.id).to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .when(combined, |this| this.pl_4())
                        .when(dropped, |this| {
                            this.line_through().text_color(theme.muted_foreground)
                        })
                        .child(subject),
                )
                .when(commit.published, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme.warning)
                            .child(t!("app.rewrite.published")),
                    )
                })
                .when(selected && !merge, |this| {
                    this.when(!commit.published, |this| {
                        this.child(
                            common::icon_button("split-commit", IconName::Scissors, t!("app.rewrite.split"))
                                .xsmall()
                                .disabled(self.running)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.split(row, window, cx);
                                })),
                        )
                    })
                    .child(
                        common::icon_button("move-up", IconName::ChevronUp, t!("app.rewrite.move_up"))
                            .xsmall()
                            .disabled(row == 0 || self.running)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.move_row(row, row.saturating_sub(1), window, cx);
                            })),
                    )
                    .child(
                        common::icon_button("move-down", IconName::ChevronDown, t!("app.rewrite.move_down"))
                            .xsmall()
                            .disabled(row == last || self.running)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.move_row(row, row + 1, window, cx);
                            })),
                    )
                })
                .into_any_element(),
        )
    }

    fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_1()
            .child(caption(t!("app.rewrite.order"), cx))
            .child(
                div()
                    .id("draft-list")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .role(gpui_kit::Role::List)
                    .aria_label(t!("app.rewrite.order"))
                    .track_focus(&self.focus)
                    .key_context(LIST_CONTEXT)
                    .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                        this.select(this.selected + 1, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectFirst, window, cx| this.select(0, window, cx)))
                    .on_action(
                        cx.listener(|this, _: &SelectLast, window, cx| this.select(usize::MAX, window, cx)),
                    )
                    .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                        this.select(this.selected.saturating_sub(1), window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &MoveItemUp, window, cx| {
                        if let Some(to) = this.selected.checked_sub(1) {
                            this.move_row(this.selected, to, window, cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &MoveItemDown, window, cx| {
                        this.move_row(this.selected, this.selected + 1, window, cx);
                    }))
                    .on_action(cx.listener(|this, _: &Activate, window, cx| this.focus_editor(window, cx)))
                    .on_key_down(cx.listener(Self::on_key))
                    .child(
                        uniform_list("draft-rows", self.draft.steps().len(), move |range, _, cx| {
                            view.update(cx, |this, cx| {
                                range
                                    .filter_map(|row| this.render_row(row, cx))
                                    .collect::<Vec<_>>()
                            })
                        })
                        .size_full()
                        .track_scroll(&self.scroll),
                    )
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .child(caption(
                t!(
                    "app.rewrite.keys",
                    alt = if cfg!(target_os = "macos") { "⌥" } else { "Alt+" }
                ),
                cx,
            ))
            .into_any_element()
    }

    fn render_result(&self, cx: &mut Context<Self>) -> AnyElement {
        let results = self.draft.result();
        let current = self.draft.result_ix(self.selected);
        v_flex()
            .w(rems(24.))
            .flex_none()
            .h_full()
            .gap_1()
            .child(caption(t!("app.rewrite.result", count = results.len()), cx))
            .child(
                div()
                    .id("draft-result")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted)
                    .overflow_y_scrollbar()
                    .child(v_flex().p_1().children(results.into_iter().enumerate().map(
                        |(ix, (message, count))| {
                            h_flex()
                                .px_2()
                                .py_1()
                                .gap_2()
                                .text_sm()
                                .rounded(cx.theme().radius)
                                .when(current == Some(ix), |this| this.bg(common::selection(cx)))
                                .child(div().flex_1().min_w_0().truncate().child(subject_of(&message)))
                                .when(count > 1, |this| {
                                    this.child(
                                        div()
                                            .flex_none()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(t!("app.rewrite.from", count = count)),
                                    )
                                })
                        },
                    ))),
            )
            .child(caption(
                match current {
                    Some(_) => t!("app.rewrite.message"),
                    None => t!("app.rewrite.message_dropped"),
                },
                cx,
            ))
            .child(
                Textarea::new(&self.editor)
                    .aria_label(t!("app.rewrite.message"))
                    .disabled(current.is_none() || self.running || self.draft.is_merge(self.selected)),
            )
            .into_any_element()
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let problem = self.draft.problem();
        let text = match problem {
            _ if self.newer.is_some() => None,
            _ if self.refused.is_some() => self.refused.as_ref().map(describe_obstacle),
            Some(DraftProblem::Misplaced(row)) => self
                .draft
                .commit(row)
                .map(|commit| t!("app.rewrite.misplaced", name = subject_of(commit.subject()))),
            Some(DraftProblem::NothingBefore(row)) => self
                .draft
                .commit(row)
                .map(|commit| t!("app.rewrite.nothing_before", name = subject_of(commit.subject()))),
            Some(DraftProblem::EmptyMessage) => Some(t!("app.rewrite.empty_message")),
            Some(DraftProblem::Unchanged) | None => None,
        };
        let idle = !self.running;
        h_flex()
            .pt_2()
            .gap_2()
            .child(
                common::icon_button("draft-undo", IconName::Undo2, t!("app.rewrite.draft_undo"))
                    .disabled(!self.draft.can_undo() || !idle)
                    .on_click(cx.listener(|this, _, window, cx| this.edit(window, cx, RebaseDraft::undo))),
            )
            .child(
                common::icon_button("draft-redo", IconName::Redo2, t!("app.rewrite.draft_redo"))
                    .disabled(!self.draft.can_redo() || !idle)
                    .on_click(cx.listener(|this, _, window, cx| this.edit(window, cx, RebaseDraft::redo))),
            )
            .child(
                Button::new("draft-reset")
                    .small()
                    .ghost()
                    .label(t!("app.rewrite.reset"))
                    .disabled(!self.draft.is_changed() || !idle)
                    .on_click(cx.listener(|this, _, window, cx| this.edit(window, cx, RebaseDraft::reset))),
            )
            .child(
                div()
                    .id("draft-problem")
                    .test_support()
                    .aria_label(text.clone().unwrap_or_default())
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .children(text),
            )
            .child(
                Button::new("draft-cancel")
                    .label(t!("app.common.cancel"))
                    .disabled(!idle)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.may_close(window, cx) {
                            this.close(window, cx);
                        }
                    })),
            )
            .child(
                Button::new("draft-apply")
                    .primary()
                    .label(t!("app.rewrite.apply"))
                    .loading(self.running)
                    .disabled(problem.is_some() || self.newer.is_some() || self.refused.is_some() || !idle)
                    .on_click(cx.listener(|this, _, window, cx| this.ask(window, cx))),
            )
            .into_any_element()
    }

    fn render_blocked(&self, cx: &mut Context<Self>) -> AnyElement {
        let can_allow = self
            .plan
            .blockers
            .iter()
            .all(|blocker| *blocker == RebaseBlocker::Dirty)
            && !self.plan.has_merges();
        v_flex()
            .id("rewrite-blocked")
            .test_support()
            .gap_3()
            .child(t!("app.rewrite.blocked", name = self.target()))
            .children(
                self.plan
                    .blockers
                    .iter()
                    .map(|blocker| warning(describe(blocker), cx)),
            )
            .when(can_allow, |this| {
                this.child(div().text_sm().child(t!("rework.allow_changes")))
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("draft-cancel")
                            .label(t!("app.common.close"))
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    )
                    .when(can_allow, |this| {
                        this.child(
                            Button::new("draft-allow")
                                .primary()
                                .label(t!("rework.allow"))
                                .on_click(cx.listener(|this, _, window, cx| this.allow(window, cx))),
                        )
                    }),
            )
            .into_any_element()
    }
}

/// A quiet line above or below a list.
pub(super) fn caption(text: String, cx: &App) -> impl IntoElement + use<> {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(text)
}

/// Something to know before going on.
pub(super) fn warning(text: String, cx: &App) -> gpui_kit::Div {
    h_flex()
        .items_start()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(cx.theme().radius)
        .bg(cx.theme().warning.opacity(0.12))
        .text_sm()
        .child(
            Icon::new(IconName::TriangleAlert)
                .small()
                .text_color(cx.theme().warning),
        )
        .child(div().flex_1().min_w_0().child(text))
}

impl Render for RebasePlanView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.blocked() {
            return self.render_blocked(cx);
        }
        let published = self.plan.published();
        let branch_repo = self.repo.clone();
        v_flex()
            .id("rewrite-view")
            .test_support()
            .gap_2()
            .child(div().text_sm().child(t!(
                "app.rewrite.intro",
                name = self.target(),
                base = subject_of(&self.plan.base.subject)
            )))
            .when(published > 0, |this| {
                this.child(
                    warning(t!("app.rewrite.warn_published", count = published), cx).child(
                        Button::new("draft-branch")
                            .xsmall()
                            .label(t!("app.rewrite.new_branch"))
                            .disabled(self.running)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if !this.may_close(window, cx) {
                                    return;
                                }
                                this.close(window, cx);
                                let repo = branch_repo.clone();
                                window.defer(cx, move |window, cx| {
                                    commands::create_branch(&repo, None, window, cx);
                                });
                            })),
                    ),
                )
            })
            .when(self.newer.is_some(), |this| {
                this.child(
                    warning(t!("app.rewrite.stale"), cx).child(
                        Button::new("draft-reload")
                            .xsmall()
                            .label(t!("app.rewrite.reload"))
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                    ),
                )
            })
            .child(
                h_flex()
                    .items_start()
                    .h(rems(24.))
                    .gap_3()
                    .child(self.render_list(cx))
                    .child(self.render_result(cx)),
            )
            .child(self.render_footer(cx))
            .into_any_element()
    }
}

/// Old and new commits side by side after a finished rebase.
pub fn show_result(result: &Rewritten, window: &mut Window, cx: &mut App) {
    show_rewritten(t!("app.rewrite.done_title"), result, window, cx);
}

pub(super) fn show_rewritten(title: String, result: &Rewritten, window: &mut Window, cx: &mut App) {
    let result = result.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let column = |label: String, titles: &[CommitTitle]| {
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(div().text_sm().font_medium().child(label))
                .children(titles.iter().map(|title| {
                    h_flex()
                        .gap_2()
                        .text_sm()
                        .child(
                            div()
                                .flex_none()
                                .text_xs()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_color(cx.theme().muted_foreground)
                                .child(format::short_id(&title.id).to_owned()),
                        )
                        .child(div().min_w_0().truncate().child(subject_of(&title.subject)))
                }))
        };
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(46.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .id("rewrite-result")
                    .test_support()
                    .gap_3()
                    .child(div().text_sm().child(if result.same_files {
                        t!("app.rewrite.done_same")
                    } else {
                        t!("app.rewrite.done_different")
                    }))
                    .child(
                        div().max_h(rems(24.)).overflow_y_scrollbar().child(
                            h_flex()
                                .items_start()
                                .gap_4()
                                .child(column(
                                    t!("app.rewrite.before", count = result.before.len()),
                                    &result.before,
                                ))
                                .child(column(
                                    t!("app.rewrite.after", count = result.after.len()),
                                    &result.after,
                                )),
                        ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.rewrite.done_remote")),
                    )
                    .child(
                        h_flex().justify_end().child(
                            Button::new("close-result")
                                .primary()
                                .label(t!("app.common.close"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    ),
            )
    });
}
