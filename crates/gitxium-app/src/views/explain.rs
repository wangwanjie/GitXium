//! Explanations by a model. The dialog first says what would be sent and to whom; nothing leaves before that is
//! agreed to.

use gitxium_core::{
    GitError, Result,
    ai::{Question, Subject},
    model::{ConflictFile, DiffSource},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Task, Window,
    component::{
        ActiveTheme as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        scroll::ScrollableElement as _,
        spinner::Spinner,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{markdown, settings_dialog};
use crate::{ai, commands::inspect, dialogs::git_output, format, settings::settings, state::RepoState};

/// Files named before the rest is only counted.
const NAMED: usize = 12;

enum Stage {
    Asking,
    Waiting(
        Cancel,
        #[expect(dead_code, reason = "dropping it would stop the work")] Task<()>,
    ),
    Done(SharedString),
    Failed(GitError),
}

struct ExplainView {
    question: Question,
    /// The exact text is on show.
    reading: bool,
    /// The answer as it came instead of formatted.
    source: bool,
    stage: Stage,
}

impl Drop for ExplainView {
    fn drop(&mut self) {
        // Nobody will read the answer any more
        if let Stage::Waiting(cancel, _) = &self.stage {
            cancel.cancel();
        }
    }
}

/// Explains changes: all of a source, or some of its files.
pub fn changes(
    repo: &Entity<RepoState>,
    source: DiffSource,
    paths: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    if !is_ready(window, cx) {
        return;
    }
    let settings = settings(cx).ai.clone();
    inspect(
        repo,
        window,
        cx,
        move |repo| ai::changes_question(&settings, repo, &source, &paths),
        |_, question, window, cx| open(question, window, cx),
    );
}

pub fn error(error: &GitError, window: &mut Window, cx: &mut App) {
    if is_ready(window, cx) {
        show(ai::error_question(&settings(cx).ai, error), window, cx);
    }
}

pub fn conflict(file: &ConflictFile, window: &mut Window, cx: &mut App) {
    if is_ready(window, cx) {
        show(ai::conflict_question(&settings(cx).ai, file), window, cx);
    }
}

pub fn show(question: Result<Question>, window: &mut Window, cx: &mut App) {
    match question {
        Ok(question) => open(question, window, cx),
        Err(error) => {
            let text = format!("{}\n{}", format::error_title(&error), error.message);
            window.push_notification(Notification::warning(text), cx);
        }
    }
}

pub fn is_ready(window: &mut Window, cx: &mut App) -> bool {
    if ai::is_ready(&settings(cx).ai) {
        return true;
    }
    window.push_notification(Notification::info(t!("hosting.explain.off")), cx);
    // Straight to where it is turned on
    settings_dialog::open(settings_dialog::Section::Ai, window, cx);
    false
}

fn open(question: Question, window: &mut Window, cx: &mut App) {
    let title = match question.subject {
        Subject::Recap => t!("recap.summary.title"),
        _ => t!("hosting.explain.title"),
    };
    let view = cx.new(|_| ExplainView {
        question,
        reading: false,
        source: false,
        stage: Stage::Asking,
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(40.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(view.clone())
    });
}

impl ExplainView {
    fn send(&mut self, cx: &mut Context<Self>) {
        if matches!(self.stage, Stage::Waiting(..)) {
            return;
        }
        let cancel = Cancel::new();
        let (settings, question, stop) = (settings(cx).ai.clone(), self.question.clone(), cancel.clone());
        let work = cx.background_spawn(async move { ai::explain(&settings, &question, &stop) });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                this.stage = match result {
                    Ok(answer) => Stage::Done(answer.into()),
                    Err(error) => Stage::Failed(error),
                };
                cx.notify();
            });
        });
        self.stage = Stage::Waiting(cancel, task);
        cx.notify();
    }

    fn render_question(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = settings(cx);
        let provider = current.ai.provider.map(ai::provider_name).unwrap_or_default();
        let list = |title: String, files: &[String], cx: &App| {
            let mut names: Vec<String> = files.iter().take(NAMED).cloned().collect();
            if files.len() > NAMED {
                names.push(t!("app.handover.more", count = files.len() - NAMED));
            }
            (!names.is_empty()).then(|| {
                v_flex()
                    .text_sm()
                    .child(div().text_color(cx.theme().muted_foreground).child(title))
                    .children(names.into_iter().map(|name| div().truncate().child(name)))
            })
        };
        let sent = match self.question.subject {
            Subject::Recap => t!("recap.summary.sent"),
            _ => t!("hosting.explain.sent"),
        };
        let sent = list(sent, &self.question.sent, cx);
        let withheld = list(t!("hosting.explain.withheld"), &self.question.withheld, cx);
        let size = format::size(self.question.size() as u64);
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .child(t!("hosting.explain.note", provider = provider, size = size)),
            )
            .children(sent)
            .children(withheld)
            .when(self.question.truncated, |this| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().warning)
                        .child(t!("hosting.explain.cut")),
                )
            })
            .child(
                h_flex().child(
                    Button::new("explain-read")
                        .link()
                        .label(if self.reading {
                            t!("app.common.hide_details")
                        } else {
                            t!("hosting.explain.read")
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reading = !this.reading;
                            cx.notify();
                        })),
                ),
            )
            .when(self.reading, |this| {
                this.child(git_output(self.question.text.clone().into(), cx))
            })
            .into_any_element()
    }
}

impl Render for ExplainView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body =
            match &self.stage {
                Stage::Asking => self.render_question(cx),
                Stage::Waiting(..) => h_flex()
                    .gap_2()
                    .text_sm()
                    .child(Spinner::new())
                    .child(t!("hosting.explain.waiting"))
                    .into_any_element(),
                Stage::Done(answer) => {
                    v_flex()
                        .gap_2()
                        .child(div().max_h(rems(28.)).overflow_y_scrollbar().text_sm().child(
                            if self.source {
                                div().child(answer.clone()).into_any_element()
                            } else {
                                markdown::formatted("explain-answer", answer)
                            },
                        ))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(t!("hosting.explain.doubt")),
                                )
                                .child(markdown::source_button(
                                    "explain-source",
                                    self.source,
                                    cx.listener(|this, _, _, cx| {
                                        this.source ^= true;
                                        cx.notify();
                                    }),
                                )),
                        )
                        .into_any_element()
                }
                Stage::Failed(error) => v_flex()
                    .gap_2()
                    .text_sm()
                    .child(div().font_medium().child(ai::error_title(error)))
                    .children(ai::error_hint(error))
                    .child(git_output(format::error_details(error).into(), cx))
                    .into_any_element(),
            };
        let done = match &self.stage {
            Stage::Done(answer) => Some(answer.clone()),
            _ => None,
        };
        let can_send = matches!(self.stage, Stage::Asking | Stage::Failed(_));
        v_flex().gap_4().child(body).child(
            h_flex()
                .gap_2()
                .justify_end()
                .child(
                    Button::new("explain-close")
                        .label(if done.is_some() {
                            t!("app.common.close")
                        } else {
                            t!("app.common.cancel")
                        })
                        .on_click(|_, window, cx| window.close_dialog(cx)),
                )
                .when_some(done, |this, answer| {
                    this.child(Button::new("explain-copy").label(t!("app.common.copy")).on_click(
                        move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(answer.to_string()));
                        },
                    ))
                })
                .when(can_send, |this| {
                    this.child(
                        Button::new("explain-send")
                            .primary()
                            .label(if matches!(self.stage, Stage::Failed(_)) {
                                t!("app.common.retry")
                            } else {
                                match self.question.subject {
                                    Subject::Recap => t!("recap.summary.send"),
                                    _ => t!("hosting.explain.send"),
                                }
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.send(cx))),
                    )
                }),
        )
    }
}
