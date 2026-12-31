//! Splitting a commit: its changes on the left, the new commits on the right. Nothing is written until the user
//! confirms, and what was not assigned stays in the last commit.

use std::{cell::Cell, ops::RangeInclusive, rc::Rc};

use gitxium_core::{
    edit_commit::{EditBlocker, EditPlan, SplitPlan, is_divisible},
    model::{ChangeKind, LineKind},
    rebuild::Obstacle,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, ParentElement as _, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle,
    Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        dialog::DialogId,
        h_flex,
        input::{InputEvent, Redo, Textarea, TextareaState, Undo},
        scroll::{ScrollableElement as _, Scrollbar},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use super::{
    common,
    rebase_plan::{caption, show_rewritten, subject_of, target_name, warning},
};
use crate::{
    actions::{
        Activate, ExtendFirst, ExtendLast, ExtendNext, ExtendPrevious, LIST_CONTEXT, QuickPreview,
        SelectFirst, SelectLast, SelectNext, SelectPrevious, ToggleStage,
    },
    dialogs::{Confirmation, confirm},
    icons::IconName,
    state::{
        Op, RepoState,
        split_draft::{Goes, Row, SplitDraft, SplitProblem},
    },
    windows,
};

/// Names a text lists before it only counts the rest.
const MAX_LISTED: usize = 8;

pub struct SplitView {
    repo: Entity<RepoState>,
    plan: SplitPlan,
    draft: SplitDraft,
    /// The new commit that is being filled.
    part: usize,
    /// The row that was picked first, and the one the selection reaches to.
    anchor: usize,
    selected: usize,
    editor: Entity<TextareaState>,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    dialog: Option<DialogId>,
    /// The division is being checked or carried out, so nothing may change and the dialog stays.
    running: bool,
    /// Why the last try was refused; gone with the next change.
    refused: Option<Obstacle>,
    /// The branch moved on; this is what splitting would do now.
    newer: Option<SplitPlan>,
    _subscription: Subscription,
}

pub fn open(repo: &Entity<RepoState>, plan: SplitPlan, window: &mut Window, cx: &mut App) {
    if !plan.basis.blockers.is_empty() {
        show_blocked(t!("app.split.title"), &plan.basis, window, cx);
        return;
    }
    let view = cx.new(|cx| SplitView::new(repo.clone(), plan, window, cx));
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
            .w(rems(70.).to_pixels(window.rem_size()))
            .title(t!("app.split.title"))
            // A click beside the dialog must not throw the division away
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

/// Says why a commit cannot be changed.
pub fn show_blocked(title: String, plan: &EditPlan, window: &mut Window, cx: &mut App) {
    let intro = t!("app.split.blocked", name = subject_of(&plan.commit.subject));
    let reasons: Vec<String> = plan.blockers.iter().map(describe_blocker).collect();
    window.open_dialog(cx, move |dialog, window, cx| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(34.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .id("edit-blocked")
                    .test_support()
                    .gap_3()
                    .child(intro.clone())
                    .children(reasons.iter().map(|reason| warning(reason.clone(), cx)))
                    .child(
                        h_flex().justify_end().child(
                            Button::new("blocked-close")
                                .label(t!("app.common.close"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    ),
            )
    });
}

fn describe_blocker(blocker: &EditBlocker) -> String {
    match blocker {
        EditBlocker::NotIncluded => t!("app.rewrite.blocked_ancestor"),
        EditBlocker::Merge => t!("app.split.blocked_merge"),
        EditBlocker::Published => t!("app.split.blocked_published"),
        EditBlocker::TooManyCommits => t!(
            "app.split.blocked_many",
            count = gitxium_core::rewrite::MAX_COMMITS
        ),
        EditBlocker::Ongoing => t!("app.rewrite.blocked_ongoing"),
        EditBlocker::OtherWorktree(path) => t!("app.rewrite.blocked_worktree", path = path.display()),
        EditBlocker::Shallow => t!("app.split.blocked_shallow"),
        EditBlocker::NothingToSplit => t!("app.split.blocked_nothing"),
        EditBlocker::NothingStaged => t!("app.reason.nothing_staged"),
        EditBlocker::Obstacle(obstacle) => describe_obstacle(obstacle),
    }
}

/// Why the wanted commits cannot be made. Nothing has changed at this point.
pub(super) fn describe_obstacle(obstacle: &Obstacle) -> String {
    match obstacle {
        Obstacle::Conflict { commit, files } => t!(
            "app.rewrite.obstacle_conflict",
            name = subject_of(&commit.subject),
            files = files.join(", ")
        ),
        Obstacle::MergeAgain { commit, files } => t!(
            "app.rewrite.obstacle_merge",
            name = subject_of(&commit.subject),
            files = files.join(", ")
        ),
        Obstacle::NothingToMerge(commit) => {
            t!("app.rewrite.obstacle_no_side", name = subject_of(&commit.subject))
        }
        Obstacle::Emptied(commit) => {
            t!("app.rewrite.obstacle_emptied", name = subject_of(&commit.subject))
        }
        Obstacle::OtherResult(files) => t!("app.rewrite.obstacle_result", files = files.join(", ")),
        Obstacle::EmptyPart(part) => t!("app.split.empty_part", number = part + 1),
        Obstacle::NoMessage(part) => t!("app.split.no_message", number = part + 1),
        Obstacle::Together { part, files } => {
            t!("app.split.together", number = part + 1, files = files.join(", "))
        }
    }
}

/// What happens around the commit itself, for the confirmation of any change to it.
pub fn describe_effects(plan: &EditPlan) -> Vec<String> {
    let mut effects = vec![];
    if !plan.later.is_empty() {
        effects.push(t!("app.split.effect_later", count = plan.later.len()));
    }
    if plan.signed > 0 {
        effects.push(t!("app.split.effect_signed", count = plan.signed));
    }
    effects.push(t!("app.split.effect_hooks"));
    if !plan.kept_by.is_empty() {
        effects.push(t!(
            "app.split.effect_kept",
            names = listed(&plan.kept_by).join(", ")
        ));
    }
    effects
}

pub fn listed(names: &[String]) -> Vec<String> {
    let mut shown: Vec<String> = names.iter().take(MAX_LISTED).cloned().collect();
    if names.len() > MAX_LISTED {
        shown.push(t!("app.publish.more", count = names.len() - MAX_LISTED));
    }
    shown
}

impl SplitView {
    fn new(repo: Entity<RepoState>, plan: SplitPlan, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let editor = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 7));
        let subscription = cx.subscribe_in(&editor, window, |this, editor, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) && !this.running {
                let text = editor.read(cx).value().to_string();
                this.draft.set_message(this.part, &text);
                this.refused = None;
                cx.notify();
            }
        });
        Self {
            repo,
            draft: SplitDraft::new(plan.files.clone(), plan.basis.message.clone()),
            plan,
            part: 0,
            anchor: 0,
            selected: 0,
            editor,
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            dialog: None,
            running: false,
            refused: None,
            newer: None,
            _subscription: subscription,
        }
    }

    fn range(&self) -> RangeInclusive<usize> {
        self.anchor.min(self.selected)..=self.anchor.max(self.selected)
    }

    fn select(&mut self, row: usize, extend: bool, cx: &mut Context<Self>) {
        self.selected = row.min(self.draft.rows().len().saturating_sub(1));
        if !extend {
            self.anchor = self.selected;
        }
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Puts the selected rows into a new commit.
    fn assign(&mut self, part: usize, cx: &mut Context<Self>) {
        if self.running {
            return;
        }
        self.draft.assign(self.range(), part);
        self.refused = None;
        cx.notify();
    }

    fn revise(&mut self, change: fn(&mut SplitDraft), cx: &mut Context<Self>) {
        if !self.running {
            change(&mut self.draft);
            self.refused = None;
            cx.notify();
        }
    }

    /// Puts the selected rows into the commit being filled, or back into the last one.
    fn toggle(&mut self, cx: &mut Context<Self>) {
        let part = if self.draft.is_in(self.range(), self.part) {
            self.draft.last()
        } else {
            self.part
        };
        self.assign(part, cx);
    }

    fn fold(&mut self, file: usize, folded: bool, cx: &mut Context<Self>) {
        self.draft.fold(file, folded);
        let row = self.draft.rows().iter().position(|row| *row == Row::File(file));
        self.select(row.unwrap_or(0), false, cx);
    }

    fn show_part(&mut self, part: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.part = part.min(self.draft.last());
        let text = self.draft.messages()[self.part].clone();
        self.editor.update(cx, |editor, cx| {
            if editor.value().as_ref() != text {
                editor.set_value(text, window, cx);
            }
        });
        cx.notify();
    }

    fn add_part(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let new = self.draft.add_part();
        self.refused = None;
        self.show_part(new, window, cx);
    }

    fn remove_part(&mut self, part: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.draft.remove_part(part);
        self.refused = None;
        let next = if self.part > part {
            self.part - 1
        } else {
            self.part
        };
        self.show_part(next, window, cx);
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keystroke = &event.keystroke;
        if keystroke.modifiers.secondary(cx) && keystroke.key == "z" {
            // Never the repository, whether or not there is something to take back here
            if keystroke.modifiers.shift {
                self.revise(SplitDraft::redo, cx);
            } else {
                self.revise(SplitDraft::undo, cx);
            }
            cx.stop_propagation();
            return;
        }
        if keystroke.modifiers.modified() {
            return;
        }
        let file = self.draft.rows().get(self.selected).map(|row| row.file());
        match (keystroke.key.as_str(), file) {
            ("left", Some(file)) => self.fold(file, true, cx),
            ("right", Some(file)) => {
                if self.draft.is_folded(file) {
                    self.fold(file, false, cx);
                }
            }
            (key, _) => {
                // Only digits that stand for a commit do anything
                let part = key.parse::<usize>().ok().and_then(|number| number.checked_sub(1));
                match part.filter(|part| *part <= self.draft.last()) {
                    Some(part) => self.assign(part, cx),
                    None => return,
                }
            }
        }
        window.prevent_default();
        cx.stop_propagation();
    }

    /// Whether the dialog may close at once. Asks before a division is lost.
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
                    title: t!("app.split.discard_title"),
                    effect: t!("app.split.discard_effect"),
                    scope: t!("app.rewrite.discard_scope"),
                    undo: t!("app.split.discard_undo"),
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

    fn is_ready(&self) -> bool {
        !self.running
            && self.newer.is_none()
            && self.refused.is_none()
            && self.draft.problem(&self.draft.file_counts()).is_none()
    }

    /// Tries the division on the side, then asks about exactly that.
    fn ask(&mut self, cx: &mut Context<Self>) {
        if !self.is_ready() {
            return;
        }
        self.running = true;
        cx.notify();
        let (plan, (parts, rest)) = (self.plan.clone(), self.draft.plan());
        let work = self.repo.update(cx, |repo, cx| {
            repo.run(Op::quiet("app.split.checking"), cx, move |repo, _, _| {
                repo.split_preview(&plan, &parts, &rest)
            })
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.running = false;
                match result {
                    Some(Ok(_)) => {
                        // Asked over this repository, wherever its tab is by now
                        let view = cx.entity();
                        windows::present(&this.repo, cx, move |window, cx| {
                            view.update(cx, |view, cx| view.confirm(window, cx));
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

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let basis = &self.plan.basis;
        let subjects: Vec<String> = self
            .draft
            .messages()
            .iter()
            .enumerate()
            .map(|(ix, message)| format!("{}. {}", ix + 1, subject_of(message)))
            .collect();
        let mut effect = vec![t!(
            "app.split.effect",
            name = subject_of(&basis.commit.subject),
            branch = target_name(basis.branch.as_ref(), &basis.head),
            count = subjects.len()
        )];
        effect.extend(describe_effects(basis));
        let spec = Confirmation {
            title: t!("app.split.confirm_title"),
            effect: effect.join("\n"),
            scope: listed(&subjects).join("\n"),
            undo: t!("app.rewrite.undo"),
            confirm: t!("app.split.confirm"),
        };
        let view = cx.entity();
        window.defer(cx, move |window, cx| {
            confirm(spec, window, cx, move |window, cx| {
                view.update(cx, |view, cx| view.execute(window, cx));
            });
        });
    }

    fn execute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_ready() {
            return;
        }
        self.running = true;
        cx.notify();
        let (plan, (parts, rest)) = (self.plan.clone(), self.draft.plan());
        let work = self.repo.update(cx, |repo, cx| {
            repo.run(Op::new("commit.split"), cx, move |repo, _, _| {
                repo.split_commit(&plan, &parts, &rest)
            })
        });
        let repo = self.repo.read(cx).repo.clone();
        let commit = self.plan.basis.commit.id.clone();
        cx.spawn_in(window, async move |this, cx| {
            if let Some(result) = work.await {
                let _ = this.update_in(cx, |this, window, cx| {
                    this.running = false;
                    this.close(window, cx);
                    windows::present(&this.repo, cx, move |window, cx| {
                        show_rewritten(t!("app.split.done_title"), &result, window, cx);
                    });
                });
                return;
            }
            // The error has been reported. Find out whether the branch is still the same
            let now = cx.background_spawn(async move { repo.split_plan(&commit) }).await;
            let _ = this.update_in(cx, |this, _, cx| {
                this.running = false;
                if let Ok(now) = now
                    && now != this.plan
                {
                    this.newer = Some(now);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Goes on with the branch as it is now. The commit itself never changes, so the division still holds.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.newer.take() else {
            return;
        };
        if !plan.basis.blockers.is_empty() {
            self.close(window, cx);
            window.defer(cx, move |window, cx| {
                show_blocked(t!("app.split.title"), &plan.basis, window, cx);
            });
            return;
        }
        if plan.files != self.plan.files {
            self.draft = SplitDraft::new(plan.files.clone(), plan.basis.message.clone());
            self.show_part(0, window, cx);
            self.select(0, false, cx);
        }
        self.plan = plan;
        // The button that was just pressed is gone, and the focus would go with it
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn render_row(&self, ix: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = *self.draft.rows().get(ix)?;
        let file = self.draft.file(row.file());
        let theme = cx.theme();
        let selected = self.range().contains(&ix);
        let goes = self.draft.goes(row);
        let mono = theme.mono_font_family.clone();
        let quiet = theme.muted_foreground;
        let name = &file.change.path;
        let header = || match (&file.change.old_path, file.change.kind) {
            (Some(old), ChangeKind::Renamed) => t!("app.split.renamed", name = old),
            _ => t!(
                "app.split.mode",
                old = file.old_mode.as_deref().unwrap_or("-"),
                new = file.new_mode.as_deref().unwrap_or("-")
            ),
        };
        let (label, content): (String, AnyElement) = match row {
            Row::File(own) => {
                let folded = self.draft.is_folded(own);
                let divisible = is_divisible(file);
                let content = h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .child(div().w(rems(1.2)).flex_none().when(divisible, |this| {
                        this.child(
                            common::icon_button(
                                SharedString::from(format!("fold:{own}")),
                                if folded {
                                    IconName::ChevronRight
                                } else {
                                    IconName::ChevronDown
                                },
                                if folded {
                                    t!("app.split.unfold")
                                } else {
                                    t!("app.split.fold")
                                },
                            )
                            .xsmall()
                            .on_click(cx.listener(move |this, _, _, cx| this.fold(own, !folded, cx))),
                        )
                    }))
                    .child(common::change_badge(file.change.kind, cx))
                    .child(common::path_label(name, cx))
                    .when(!divisible, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(quiet)
                                .child(t!("app.split.whole_only")),
                        )
                    })
                    .child(common::line_counts(&file.change, cx));
                (name.clone(), content.into_any_element())
            }
            Row::Header(_) => {
                let text = header();
                let content = div().pl_6().truncate().text_color(quiet).child(text.clone());
                (text, content.into_any_element())
            }
            Row::Hunk(_, hunk) => {
                let hunk = file.hunks.get(hunk)?;
                let text = format!(
                    "@@ -{},{} +{},{} @@ {}",
                    hunk.old_start, hunk.old_count, hunk.new_start, hunk.new_count, hunk.section
                );
                let content = div()
                    .pl_6()
                    .truncate()
                    .text_xs()
                    .font_family(mono)
                    .text_color(quiet)
                    .child(text.clone());
                (text, content.into_any_element())
            }
            Row::Line(_, hunk, line) => {
                let line = file.hunks.get(hunk)?.lines.get(line)?;
                let (sign, color) = match line.kind {
                    LineKind::Added => ("+", theme.success),
                    LineKind::Removed => ("−", theme.danger),
                    LineKind::Context => (" ", quiet),
                };
                // Very long lines are of no use here, and laying them out takes time
                let text: String = line
                    .text
                    .chars()
                    .take(300)
                    .collect::<String>()
                    .replace('\t', "    ");
                let label = format!("{sign} {text}");
                let content = h_flex()
                    .pl_6()
                    .gap_2()
                    .min_w_0()
                    .text_xs()
                    .font_family(mono)
                    .text_color(color)
                    .child(div().w(rems(0.7)).flex_none().child(sign))
                    .child(div().min_w_0().truncate().child(text));
                (label, content.into_any_element())
            }
        };
        let (tag, spoken) = match goes {
            Goes::To(part) => ((part + 1).to_string(), t!("app.split.goes_to", number = part + 1)),
            Goes::Divided => ("…".to_owned(), t!("app.split.divided")),
            Goes::Nowhere => (String::new(), String::new()),
        };
        let is_active = goes == Goes::To(self.part);
        Some(
            h_flex()
                .id(SharedString::from(format!("split:{ix}")))
                .test_support()
                .role(gpui_kit::Role::ListItem)
                .aria_label(format!("{label} {spoken}"))
                .aria_selected(selected)
                .h(rems(1.7))
                .w_full()
                .px_2()
                .gap_2()
                .text_sm()
                .when(selected, |this| this.bg(common::selection(cx)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.focus.focus(window, cx);
                        this.select(ix, event.modifiers.shift, cx);
                    }),
                )
                .child(div().w(rems(1.8)).flex_none().when(!tag.is_empty(), |this| {
                    this.child(
                        Button::new(SharedString::from(format!("assign:{ix}")))
                            .xsmall()
                            .compact()
                            .when(is_active, |this| this.primary())
                            .when(!is_active, |this| this.ghost())
                            .label(tag)
                            .tooltip(t!("app.split.assign", number = self.part + 1))
                            .disabled(self.running)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                // A click inside a longer selection is about all of it
                                if !this.range().contains(&ix) {
                                    this.select(ix, false, cx);
                                }
                                this.toggle(cx);
                            })),
                    )
                }))
                .child(div().flex_1().min_w_0().child(content))
                .into_any_element(),
        )
    }

    fn render_changes(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap_1()
            .child(caption(t!("app.split.changes", number = self.part + 1), cx))
            .child(
                div()
                    .id("split-changes")
                    .test_support()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().border)
                    .role(gpui_kit::Role::List)
                    .aria_label(t!("app.split.changes", number = self.part + 1))
                    .track_focus(&self.focus)
                    .key_context(LIST_CONTEXT)
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| {
                        this.select(this.selected + 1, false, cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| this.select(0, false, cx)))
                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| this.select(usize::MAX, false, cx)))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| {
                        this.select(this.selected.saturating_sub(1), false, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ExtendNext, _, cx| {
                        this.select(this.selected + 1, true, cx);
                    }))
                    .on_action(cx.listener(|this, _: &ExtendFirst, _, cx| this.select(0, true, cx)))
                    .on_action(cx.listener(|this, _: &ExtendLast, _, cx| this.select(usize::MAX, true, cx)))
                    .on_action(cx.listener(|this, _: &ExtendPrevious, _, cx| {
                        this.select(this.selected.saturating_sub(1), true, cx);
                    }))
                    .on_action(cx.listener(|this, _: &Activate, _, cx| this.toggle(cx)))
                    // Whatever Space means in lists of files, here it assigns
                    .on_action(cx.listener(|this, _: &ToggleStage, _, cx| this.toggle(cx)))
                    .on_action(cx.listener(|this, _: &QuickPreview, _, cx| this.toggle(cx)))
                    .on_key_down(cx.listener(Self::on_key))
                    .child(
                        uniform_list("split-rows", self.draft.rows().len(), move |range, _, cx| {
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
            .child(caption(t!("app.split.keys"), cx))
            .into_any_element()
    }

    fn render_parts(&self, counts: &[usize], cx: &mut Context<Self>) -> AnyElement {
        let last = self.draft.last();
        let removable = last > 1 && !self.running;
        v_flex()
            .w(rems(22.))
            .flex_none()
            .h_full()
            .gap_1()
            .child(caption(t!("app.split.parts", count = counts.len()), cx))
            .child(
                div()
                    .id("split-parts")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .rounded(cx.theme().radius)
                    .bg(cx.theme().muted)
                    .overflow_y_scrollbar()
                    .child(
                        v_flex()
                            .p_1()
                            .children(self.draft.messages().iter().enumerate().map(|(ix, message)| {
                                let subject = match message.trim() {
                                    "" => t!("app.split.unnamed"),
                                    text => subject_of(text),
                                };
                                h_flex()
                                    .id(SharedString::from(format!("part:{ix}")))
                                    .test_support()
                                    .role(gpui_kit::Role::ListItem)
                                    .aria_label(format!("{}. {subject}", ix + 1))
                                    .aria_selected(ix == self.part)
                                    .px_2()
                                    .py_1()
                                    .gap_2()
                                    .text_sm()
                                    .rounded(cx.theme().radius)
                                    .when(ix == self.part, |this| this.bg(common::selection(cx)))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| {
                                            this.show_part(ix, window, cx);
                                        }),
                                    )
                                    .child(div().flex_none().child(format!("{}.", ix + 1)))
                                    .child(div().flex_1().min_w_0().truncate().child(subject))
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(if ix == last {
                                                t!("app.split.rest", count = counts[ix])
                                            } else {
                                                t!("app.split.files", count = counts[ix])
                                            }),
                                    )
                                    .when(ix != last && removable, |this| {
                                        this.child(
                                            common::icon_button(
                                                SharedString::from(format!("part-remove:{ix}")),
                                                IconName::Close,
                                                t!("app.split.remove"),
                                            )
                                            .xsmall()
                                            .on_click(
                                                cx.listener(move |this, _, window, cx| {
                                                    this.remove_part(ix, window, cx);
                                                }),
                                            ),
                                        )
                                    })
                            })),
                    ),
            )
            .child(
                h_flex().child(
                    Button::new("part-add")
                        .small()
                        .label(t!("app.split.add"))
                        .disabled(self.running)
                        .on_click(cx.listener(|this, _, window, cx| this.add_part(window, cx))),
                ),
            )
            .child(caption(t!("app.split.message", number = self.part + 1), cx))
            .child(
                div()
                    .id("split-message")
                    .test_support()
                    // At the end of the history of this text, undo must not go on with the repository
                    .on_action(|_: &Undo, _, _| {})
                    .on_action(|_: &Redo, _, _| {})
                    .child(
                        Textarea::new(&self.editor)
                            .aria_label(t!("app.split.message", number = self.part + 1))
                            .disabled(self.running),
                    ),
            )
            .into_any_element()
    }

    fn render_footer(&self, counts: &[usize], cx: &mut Context<Self>) -> AnyElement {
        let problem = self.draft.problem(counts);
        let text = match (&self.refused, problem) {
            _ if self.newer.is_some() => None,
            (Some(obstacle), _) => Some(describe_obstacle(obstacle)),
            // Before anything was done, a complaint would only be in the way
            _ if !self.draft.is_changed() => None,
            (None, Some(SplitProblem::EmptyPart(part))) if part == self.draft.last() => {
                Some(t!("app.split.no_rest"))
            }
            (None, Some(SplitProblem::EmptyPart(part))) => {
                Some(t!("app.split.empty_part", number = part + 1))
            }
            (None, Some(SplitProblem::NoMessage(part))) => {
                Some(t!("app.split.no_message", number = part + 1))
            }
            (None, None) => None,
        };
        h_flex()
            .pt_2()
            .gap_2()
            .child(
                common::icon_button("split-undo", IconName::Undo2, t!("app.rewrite.draft_undo"))
                    .disabled(!self.draft.can_undo() || self.running)
                    .on_click(cx.listener(|this, _, _, cx| this.revise(SplitDraft::undo, cx))),
            )
            .child(
                common::icon_button("split-redo", IconName::Redo2, t!("app.rewrite.draft_redo"))
                    .disabled(!self.draft.can_redo() || self.running)
                    .on_click(cx.listener(|this, _, _, cx| this.revise(SplitDraft::redo, cx))),
            )
            .child(
                div()
                    .id("split-problem")
                    .test_support()
                    .aria_label(text.clone().unwrap_or_default())
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .children(text),
            )
            .child(
                Button::new("split-cancel")
                    .label(t!("app.common.cancel"))
                    .disabled(self.running)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.may_close(window, cx) {
                            this.close(window, cx);
                        }
                    })),
            )
            .child(
                Button::new("split-apply")
                    .primary()
                    .label(t!("app.split.apply"))
                    .loading(self.running)
                    .disabled(!self.is_ready())
                    .on_click(cx.listener(|this, _, _, cx| this.ask(cx))),
            )
            .into_any_element()
    }
}

impl Render for SplitView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let counts = self.draft.file_counts();
        v_flex()
            .id("split-view")
            .test_support()
            .gap_2()
            .child(div().text_sm().child(t!(
                "app.split.intro",
                name = subject_of(&self.plan.basis.commit.subject)
            )))
            .when(self.newer.is_some(), |this| {
                this.child(
                    warning(t!("app.split.stale"), cx).child(
                        Button::new("split-reload")
                            .xsmall()
                            .label(t!("app.split.reload"))
                            .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
                    ),
                )
            })
            .child(
                h_flex()
                    .items_start()
                    .h(rems(24.))
                    .gap_3()
                    .child(self.render_changes(cx))
                    .child(self.render_parts(&counts, cx)),
            )
            .child(self.render_footer(&counts, cx))
    }
}
