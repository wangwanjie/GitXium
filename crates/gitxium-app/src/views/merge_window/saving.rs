//! Saving the result, and what to do when the file is no longer what it was.

use gitxium_core::ErrorCode;
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;

/// Why the last attempt to save wrote nothing.
pub struct Problem {
    text: String,
    /// The file changed on disk: the user can agree to replace it.
    place: Option<Place>,
}

impl MergeView {
    /// To where it went last, or where the goal says. Without either the user names a file.
    pub(super) fn save_again(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let last = self
            .draft
            .as_ref()
            .and_then(|draft| draft.read(cx).last_place.clone());
        match (&self.request.goal, last) {
            (Goal::Choose, Some(place)) => self.save(place, false, window, cx),
            (Goal::Choose, None) => self.save_as(window, cx),
            _ => self.save(Place::Goal, false, window, cx),
        }
    }

    pub(super) fn save_as(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = match &self.request.inputs.right {
            gitxium_core::merge::files::Source::File(path) => path.parent().map(std::path::Path::to_owned),
            _ => None,
        };
        let folder = folder.unwrap_or_else(std::env::temp_dir);
        // The dialog of the system asks before an existing file is chosen
        let picked = cx.prompt_for_new_path(&folder, Some(&self.request.name));
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked.await;
            let _ = this.update_in(cx, |this, window, cx| match answer {
                Ok(Ok(Some(path))) => this.save(Place::Path(path), false, window, cx),
                Ok(Err(_)) => {
                    window.push_notification(Notification::error(t!("app.file.no_picker")), cx);
                }
                _ => {}
            });
        })
        .detach();
    }

    /// Checks the result for forgotten markers, then writes it.
    pub(super) fn save(&mut self, place: Place, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(draft) = self.draft.clone().filter(|_| !self.saving) else {
            return;
        };
        if !draft.read(cx).is_decided() {
            self.step_open(window, cx);
            window.push_notification(Notification::warning(t!("merging.still_open")), cx);
            return;
        }
        let shown = draft.read(cx);
        let Some(writing) = shown.saving(&place, &self.request.goal, replace) else {
            return;
        };
        let (text, plan, revision) = (shown.result.text(cx), shown.plan().clone(), shown.result.revision);
        self.saving = true;
        self.problem = None;
        cx.notify();
        let work = cx.background_spawn(async move {
            let text = text.to_string();
            match plan.leftover_markers(&text).first() {
                Some(line) if plan.has_base() => Err(*line),
                _ => Ok(writing.run(&text)),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                cx.notify();
                match done {
                    Err(line) => draft.update(cx, |draft, cx| draft.result.show_leftover(line, window, cx)),
                    Ok(Err(error)) => this.explain(error, place),
                    Ok(Ok((saved, undoable))) => {
                        draft.update(cx, |draft, cx| {
                            draft.saved(place.clone(), saved.as_ref(), revision);
                            cx.notify();
                        });
                        this.finish(place, undoable, window, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn explain(&mut self, error: GitError, place: Place) {
        let is_stale = error.code == ErrorCode::StalePlan;
        // A conflict that moved on is no longer the same question, so it cannot be answered anyway
        let can_replace = is_stale && !matches!(self.request.goal, Goal::Conflict { .. });
        self.problem = Some(Problem {
            text: if is_stale {
                t!("merging.changed_outside")
            } else {
                [Some(error.message), error.hint]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
            },
            place: can_replace.then_some(place),
        });
    }

    /// The window goes once its goal is reached; otherwise it tells what was done.
    pub(super) fn finish(
        &mut self,
        place: Place,
        undoable: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if place == Place::Goal {
            if let Some(done) = self.done.take() {
                cx.defer(done);
            }
            closing::request(What::Window(window.window_handle().window_id()), cx);
            return;
        }
        let text = if undoable {
            t!("merging.saved_undoable")
        } else {
            t!("merging.saved")
        };
        window.push_notification(Notification::success(text), cx);
    }

    pub(super) fn render_problem(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let problem = self.problem.as_ref()?;
        let replace = problem.place.clone().map(|place| {
            Button::new("merge-replace")
                .small()
                .label(t!("merging.replace_anyway"))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.save(place.clone(), true, window, cx);
                }))
        });
        Some(
            h_flex()
                .id("merge-problem")
                .test_support()
                .role(gpui_kit::Role::Status)
                .aria_label(problem.text.clone())
                .flex_none()
                .flex_wrap()
                .px_3()
                .py_2()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .bg(cx.theme().warning.opacity(0.12))
                .text_sm()
                .child(div().flex_1().min_w(px(240.)).child(problem.text.clone()))
                .children(replace)
                .child(
                    Button::new("merge-dismiss")
                        .small()
                        .label(t!("app.common.close"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.problem = None;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }

    pub(super) fn render_footer(&self, draft: &Entity<MergeDraft>, cx: &Context<Self>) -> AnyElement {
        let shown = draft.read(cx);
        let (open, count) = (shown.result.draft().undecided(), shown.sections.len());
        let text = if let Some(line) = shown.result.leftover {
            t!("app.conflict.marker_line", line = line)
        } else if !shown.result.draft().is_located() {
            t!("app.conflict.unlocated")
        } else if open > 0 {
            t!("app.conflict.remaining", count = open, total = count)
        } else if count == 0 && !shown.opened.is_same {
            // Otherwise two files that differ would look the same
            t!("merging.same_text")
        } else if count == 0 {
            t!("merging.same")
        } else {
            t!("app.conflict.ready")
        };
        let blocked = self.saving || open > 0;
        let button = |id: &'static str, label: String, place: Place, cx: &Context<Self>| {
            Button::new(id)
                .label(label)
                .disabled(blocked || !shown.has_target(&place))
                .on_click(cx.listener(move |this, _, window, cx| this.save(place.clone(), false, window, cx)))
        };
        let buttons = if matches!(self.request.goal, Goal::Choose) {
            vec![
                button("merge-save-left", t!("merging.save_left"), Place::Left, cx),
                button("merge-save-right", t!("merging.save_right"), Place::Right, cx),
                Button::new("merge-save-as")
                    .label(t!("merging.save_as"))
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _, window, cx| this.save_as(window, cx))),
            ]
        } else {
            vec![button("merge-save", t!("merging.save"), Place::Goal, cx).primary()]
        };
        h_flex()
            .flex_none()
            .px_3()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            // On the left, because notices cover the right corner
            .children(buttons)
            .when(open > 0, |this| {
                this.child(
                    Button::new("merge-next-open")
                        .ghost()
                        .label(t!("merging.next_open"))
                        .on_click(cx.listener(|this, _, window, cx| this.step_open(window, cx))),
                )
            })
            .child(
                div()
                    .id("merge-state")
                    .test_support()
                    .role(gpui_kit::Role::Status)
                    .aria_label(text.clone())
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(text),
            )
            .into_any_element()
    }
}
