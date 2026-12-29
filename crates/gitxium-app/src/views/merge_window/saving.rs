//! Saving the result, and what to do when the file is no longer what it was.

use gitxium_core::{ErrorCode, merge::files::Saved};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;

/// Why the last attempt to save wrote nothing.
pub struct Problem {
    text: String,
    offer: Offer,
}

/// The ways to go on.
pub enum Offer {
    Nothing,
    /// The file changed on disk: the user can agree to replace it.
    Replace(Place),
    /// Someone worked on the conflicted file. Its text, if it still has one, and its version.
    Outside {
        text: Option<SharedString>,
        version: String,
    },
    /// The files that are merged are other ones by now.
    Reload,
}

impl Problem {
    pub fn new(text: String, offer: Offer) -> Self {
        Self { text, offer }
    }
}

/// What came out of looking at a result before it is saved.
enum Checked {
    /// The line, counted from 1, with a forgotten marker.
    Marker(usize),
    /// Nobody can tell whether everything is decided.
    Unclear,
    Written(gitxium_core::Result<(Option<Saved>, bool)>),
}

fn describe(error: &GitError) -> String {
    let parts = [Some(error.message.as_str()), error.hint.as_deref()];
    parts.into_iter().flatten().collect::<Vec<_>>().join(" ")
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
        let folder = self.draft.as_ref().and_then(|draft| {
            let opened = &draft.read(cx).opened;
            let path = opened.right.path.as_ref().or(opened.left.path.as_ref())?;
            path.parent().map(std::path::Path::to_owned)
        });
        let folder = folder.or_else(gitxium_core::config::home_dir).unwrap_or_default();
        // The dialog of the system asks before an existing file is chosen
        let picked = cx.prompt_for_new_path(&folder, Some(&self.request.name));
        cx.spawn_in(window, async move |this, cx| {
            let answer = picked.await;
            let _ = this.update_in(cx, |this, window, cx| match answer {
                // So whatever is there now may go
                Ok(Ok(Some(path))) => this.save(Place::Path(path), true, window, cx),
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
        self.save_checked(place, replace, false, window, cx);
    }

    /// `is_confirmed` when the user said that a text whose differences cannot be told apart is finished.
    fn save_checked(
        &mut self,
        place: Place,
        replace: bool,
        is_confirmed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(draft) = self.draft.clone().filter(|_| !self.saving) else {
            return;
        };
        if draft.read(cx).result.is_resuming() {
            return;
        }
        let is_decided = draft.read(cx).is_decided();
        if is_decided == Some(false) {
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
            let leftover = plan.leftover_markers(&text);
            match leftover.first().filter(|_| plan.has_conflicts()) {
                Some(line) => Checked::Marker(*line),
                None if is_decided.is_none() && !is_confirmed => Checked::Unclear,
                None => Checked::Written(writing.run(&text)),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let done = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.saving = false;
                cx.notify();
                match done {
                    Checked::Marker(line) => {
                        draft.update(cx, |draft, cx| draft.result.show_leftover(line, window, cx));
                    }
                    Checked::Unclear => this.ask_finished(place, replace, window, cx),
                    Checked::Written(Err(error)) => this.explain(error, place),
                    Checked::Written(Ok((saved, undoable))) => {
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

    fn ask_finished(&mut self, place: Place, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let spec = crate::dialogs::Confirmation {
            title: t!("merging.finished_title"),
            effect: t!("merging.finished_effect"),
            scope: t!("diff.edit.discard_scope"),
            undo: t!("merging.replace_undo"),
            confirm: t!("merging.finished"),
        };
        let owner = cx.entity().downgrade();
        let revision = self.draft.as_ref().map(|draft| draft.read(cx).result.revision);
        crate::dialogs::confirm(spec, window, cx, move |window, cx| {
            let _ = owner.update(cx, |this, cx| {
                // Agreed to this text and to no other
                let now = this.draft.as_ref().map(|draft| draft.read(cx).result.revision);
                if now == revision {
                    this.save_checked(place.clone(), replace, true, window, cx);
                }
            });
        });
    }

    /// Tells about an error without a way to go on.
    pub(super) fn explain_text(&mut self, error: &GitError) {
        self.problem = Some(Problem::new(describe(error), Offer::Nothing));
    }

    fn explain(&mut self, error: GitError, place: Place) {
        let is_stale = error.code == ErrorCode::StalePlan;
        let is_conflict = matches!(self.request.goal, Goal::Conflict { .. });
        // What became of a conflict has to be seen before there is something to choose
        self.look_due = is_conflict && matches!(error.code, ErrorCode::StalePlan | ErrorCode::NotFound);
        let text = if is_stale {
            t!("merging.changed_outside")
        } else {
            describe(&error)
        };
        let offer = if is_stale && !is_conflict {
            Offer::Replace(place)
        } else {
            Offer::Nothing
        };
        self.problem = Some(Problem::new(text, offer));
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
        let button = |id: &'static str, label: String| Button::new(id).small().label(label);
        let mut buttons = vec![];
        match &problem.offer {
            Offer::Nothing => {}
            Offer::Replace(place) => {
                let place = place.clone();
                buttons.push(
                    button("merge-replace", t!("merging.replace_anyway")).on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.save(place.clone(), true, window, cx);
                        },
                    )),
                );
            }
            Offer::Outside { text, version } => {
                if let Some(text) = text.clone() {
                    let version = version.clone();
                    buttons.push(
                        button("merge-take-outside", t!("app.conflict.outside_take")).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.accept_version(version.clone());
                                this.with_result(window, cx, |draft, window, cx| {
                                    draft.result.replace_all(text.clone(), window, cx);
                                });
                                cx.notify();
                            },
                        )),
                    );
                }
                let version = version.clone();
                buttons.push(
                    button("merge-keep-mine", t!("app.conflict.outside_keep")).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.accept_version(version.clone());
                            cx.notify();
                        },
                    )),
                );
            }
            Offer::Reload => buttons.push(
                button("merge-read-again", t!("merging.reload"))
                    .on_click(cx.listener(|this, _, window, cx| this.reload(window, cx))),
            ),
        }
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
                .children(buttons)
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
        let (undecided, count) = (shown.result.draft().undecided(), shown.sections.len());
        let open = undecided.unwrap_or(0);
        let text = if let Some(line) = shown.result.leftover {
            t!("app.conflict.marker_line", line = line)
        } else if open == 0 && shown.result.is_loaded() {
            t!("app.conflict.outside_loaded")
        } else if undecided.is_none() {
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
        let blocked = self.saving || shown.result.is_resuming() || open > 0;
        let button = |id: &'static str, label: String, place: Place, cx: &Context<Self>| {
            Button::new(id)
                .label(label)
                .disabled(blocked)
                .on_click(cx.listener(move |this, _, window, cx| this.save(place.clone(), false, window, cx)))
        };
        let buttons = if matches!(self.request.goal, Goal::Choose) {
            // A side that is a version from Git or one of its copies is no place to save to
            let sides = [
                ("merge-save-left", t!("merging.save_left"), Place::Left),
                ("merge-save-right", t!("merging.save_right"), Place::Right),
            ];
            let sides = sides.into_iter().filter(|(_, _, place)| shown.has_target(place));
            let mut buttons: Vec<Button> = sides
                .map(|(id, label, place)| button(id, label, place, cx))
                .collect();
            buttons.push(
                Button::new("merge-save-as")
                    .label(t!("merging.save_as"))
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _, window, cx| this.save_as(window, cx))),
            );
            buttons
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
