//! Files that cannot be merged line by line: one version replaces the other as a whole.

use gitxium_core::{
    Result,
    conflict::Resolution,
    merge::files::{Source, Version, save_whole},
};

use super::*;
use crate::{
    dialogs::{self, Confirmation},
    format,
};

/// What taking one side as a whole does.
#[derive(Clone)]
enum Taking {
    /// Puts it in this place, which is as it was read.
    Copy(Slot),
    /// Puts it into the file the window was opened for.
    Goal(Slot),
    Conflict(Resolution),
}

impl MergeView {
    fn taking(&self, is_left: bool, other: &Version) -> Option<Taking> {
        Some(match &self.request.goal {
            Goal::Choose => Taking::Copy(Slot {
                path: other.path.clone()?,
                version: other.version.clone(),
            }),
            Goal::File(_) => Taking::Goal(self.slot.clone()?),
            Goal::Conflict { .. } if is_left => Taking::Conflict(Resolution::Ours),
            Goal::Conflict { .. } => Taking::Conflict(Resolution::Theirs),
        })
    }

    fn take_whole(&mut self, source: Source, taking: Taking, window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        self.saving = true;
        cx.notify();
        let goal = self.request.goal.clone();
        let is_goal = !matches!(taking, Taking::Copy(_));
        let work = cx.background_spawn(async move {
            Ok(match (taking, goal) {
                (Taking::Copy(slot) | Taking::Goal(slot), _) => save_whole(&source, &slot)?,
                (Taking::Conflict(resolution), Goal::Conflict { repo, path, version }) => {
                    repo.resolve_conflict_if(&path, &resolution, Some(&version))?;
                    true
                }
                (Taking::Conflict(_), _) => false,
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            let done: Result<bool> = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                cx.notify();
                match done {
                    Ok(undoable) if is_goal => this.finish(Place::Goal, undoable, window, cx),
                    Ok(undoable) => {
                        this.finish(Place::Left, undoable, window, cx);
                        this.load(cx);
                    }
                    Err(error) => dialogs::show_error(error, window, cx),
                }
            });
        })
        .detach();
    }

    /// Replacing a file as a whole is confirmed, unless that is what the window is there for.
    fn ask_whole(
        &mut self,
        is_left: bool,
        is_gone: bool,
        other: &Version,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = if is_left {
            self.request.inputs.left.clone()
        } else {
            self.request.inputs.right.clone()
        };
        let Some(taking) = self.taking(is_left, other) else {
            return;
        };
        let Taking::Copy(Slot { path, .. }) = &taking else {
            self.take_whole(source, taking, window, cx);
            return;
        };
        // Becoming like a side without the file means deleting it
        let (title, effect, confirm) = if is_gone {
            (
                t!("merging.delete_title"),
                t!("merging.delete_effect", name = path.display()),
                t!("app.common.delete"),
            )
        } else {
            (
                t!("merging.replace_title"),
                t!("merging.replace_effect", name = path.display()),
                t!("merging.replace"),
            )
        };
        let spec = Confirmation {
            title,
            effect,
            scope: t!("diff.edit.discard_scope"),
            undo: t!("merging.replace_undo"),
            confirm,
        };
        let owner = cx.entity().downgrade();
        dialogs::confirm(spec, window, cx, move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                this.take_whole(source.clone(), taking.clone(), window, cx);
            });
        });
    }

    pub(super) fn render_whole(
        &self,
        opened: &Arc<Opened>,
        reason: Unfit,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let why = match reason {
            Unfit::NoText => t!("merging.no_text"),
            Unfit::TooLarge => t!("merging.too_large"),
            Unfit::LongLines => t!("merging.long_lines"),
        };
        let card = |is_left: bool, cx: &mut Context<Self>| {
            let (own, other) = if is_left {
                (&opened.left, opened.right.clone())
            } else {
                (&opened.right, opened.left.clone())
            };
            let title = self.request.titles[usize::from(!is_left)].clone();
            let fact = own
                .size
                .map_or_else(|| t!("app.conflict.fact_absent"), format::size);
            let is_gone = own.size.is_none();
            let (id, label) = match (&self.request.goal, is_left) {
                (Goal::Choose, true) if is_gone => ("merge-whole-left", t!("merging.delete_right")),
                (Goal::Choose, false) if is_gone => ("merge-whole-right", t!("merging.delete_left")),
                (Goal::Choose, true) => ("merge-whole-left", t!("merging.copy_right")),
                (Goal::Choose, false) => ("merge-whole-right", t!("merging.copy_left")),
                (_, true) => ("merge-whole-left", t!("merging.use_left")),
                (_, false) => ("merge-whole-right", t!("merging.use_right")),
            };
            let blocked = self.saving || opened.is_same || self.taking(is_left, &other).is_none();
            v_flex()
                .flex_1()
                .min_w(px(260.))
                .p_4()
                .gap_2()
                .rounded(cx.theme().radius)
                .border_1()
                .border_color(cx.theme().border)
                .child(div().font_semibold().truncate().child(title))
                .child(div().text_color(cx.theme().muted_foreground).child(fact))
                .child(
                    h_flex().child(
                        Button::new(id)
                            .label(label)
                            .disabled(blocked)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.ask_whole(is_left, is_gone, &other, window, cx)
                            })),
                    ),
                )
        };
        let same = opened.is_same.then(|| div().child(t!("merging.same")));
        v_flex()
            .id("merge-whole")
            .test_support()
            .aria_label(why.clone())
            .size_full()
            .p_4()
            .gap_4()
            .text_sm()
            .child(div().child(why))
            .children(same)
            .child(
                h_flex()
                    .flex_wrap()
                    .items_start()
                    .gap_4()
                    .child(card(true, cx))
                    .child(card(false, cx)),
            )
            .into_any_element()
    }
}
