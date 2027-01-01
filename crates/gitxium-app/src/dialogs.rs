//! Prompts and confirmations. Every confirmation states what happens, how much is affected and
//! whether it can be undone.

use std::{cell::Cell, rc::Rc};

use gitxium_core::{
    GitError,
    diagnose::{Cause, Remedy},
};
use gitxium_i18n::{t, translate};
use gpui_kit::{
    App, AppContext as _, ClipboardItem, Context, Entity, Focusable as _, IntoElement, ParentElement as _,
    Render, SharedString, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariant, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    format,
    settings::settings,
    views::{
        connections::{self, Section},
        diagnostics, explain,
    },
    windows,
};

/// One text field of a prompt.
pub struct Field {
    label: String,
    value: String,
    placeholder: String,
    optional: bool,
    secret: bool,
}

impl Field {
    pub fn new(label: impl Into<String>) -> Self {
        Self {
            label: label.into(),
            value: String::new(),
            placeholder: String::new(),
            optional: false,
            secret: false,
        }
    }

    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self
    }

    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Hides what is typed.
    pub fn secret(mut self) -> Self {
        self.secret = true;
        self
    }

    pub fn optional(mut self) -> Self {
        self.optional = true;
        self
    }
}

/// A short form with text fields and switches.
pub struct Prompt {
    pub title: String,
    pub note: Option<String>,
    pub fields: Vec<Field>,
    /// `(label, initially checked)`
    pub toggles: Vec<(String, bool)>,
    pub submit: String,
}

/// What the user entered, in the order the fields and toggles were declared.
pub struct Answers {
    pub texts: Vec<String>,
    pub toggles: Vec<bool>,
}

impl Answers {
    pub fn text(&self, ix: usize) -> &str {
        self.texts.get(ix).map_or("", String::as_str)
    }

    /// `None` when an optional field was left empty.
    pub fn optional(&self, ix: usize) -> Option<&str> {
        Some(self.text(ix)).filter(|text| !text.is_empty())
    }

    pub fn toggle(&self, ix: usize) -> bool {
        self.toggles.get(ix).copied().unwrap_or(false)
    }
}

type Submit = Rc<dyn Fn(Answers, &mut Window, &mut App)>;

struct PromptForm {
    note: Option<SharedString>,
    fields: Vec<(SharedString, bool, Entity<InputState>)>,
    toggles: Vec<(SharedString, bool)>,
    submit_label: SharedString,
    submit: Submit,
    _subscriptions: Vec<Subscription>,
}

impl PromptForm {
    fn is_complete(&self, cx: &App) -> bool {
        self.fields
            .iter()
            .all(|(_, optional, input)| *optional || !input.read(cx).value().trim().is_empty())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_complete(cx) {
            return;
        }
        let answers = Answers {
            texts: self
                .fields
                .iter()
                .map(|(_, _, input)| input.read(cx).value().trim().to_owned())
                .collect(),
            toggles: self.toggles.iter().map(|(_, checked)| *checked).collect(),
        };
        let submit = self.submit.clone();
        // Closing first lets the handler open a follow-up dialog on top
        window.defer(cx, move |window, cx| {
            window.close_dialog(cx);
            submit(answers, window, cx);
        });
    }
}

impl Render for PromptForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let complete = self.is_complete(cx);
        v_flex()
            .gap_3()
            .when_some(self.note.clone(), |this, note| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                )
            })
            .children(self.fields.iter().enumerate().map(|(ix, (label, _, input))| {
                v_flex()
                    .gap_1()
                    .child(div().text_sm().child(label.clone()))
                    .child(
                        Input::new(input)
                            .id(("prompt-field", ix))
                            .aria_label(label.clone()),
                    )
            }))
            .children(self.toggles.iter().enumerate().map(|(ix, (label, checked))| {
                Checkbox::new(("prompt-toggle", ix))
                    .label(label.clone())
                    .checked(*checked)
                    .on_click(cx.listener(move |this, checked: &bool, _, cx| {
                        this.toggles[ix].1 = *checked;
                        cx.notify();
                    }))
            }))
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("prompt-cancel")
                            .label(t!("app.common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("prompt-submit")
                            .primary()
                            .label(self.submit_label.clone())
                            .disabled(!complete)
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}

/// Opens a form; `on_submit` runs after the dialog closes.
pub fn prompt(
    spec: Prompt,
    window: &mut Window,
    cx: &mut App,
    on_submit: impl Fn(Answers, &mut Window, &mut App) + 'static,
) {
    let title: SharedString = spec.title.into();
    let form = cx.new(|cx| {
        let mut subscriptions = Vec::new();
        let fields = spec
            .fields
            .into_iter()
            .map(|field| {
                let input = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(field.placeholder)
                        .default_value(field.value)
                        .masked(field.secret)
                });
                subscriptions.push(cx.subscribe_in(
                    &input,
                    window,
                    |this: &mut PromptForm, _, event: &InputEvent, window, cx| match event {
                        InputEvent::PressEnter { .. } => this.submit(window, cx),
                        InputEvent::Change => cx.notify(),
                        _ => {}
                    },
                ));
                (field.label.into(), field.optional, input)
            })
            .collect();
        PromptForm {
            note: spec.note.map(Into::into),
            fields,
            toggles: spec
                .toggles
                .into_iter()
                .map(|(label, checked)| (label.into(), checked))
                .collect(),
            submit_label: spec.submit.into(),
            submit: Rc::new(on_submit),
            _subscriptions: subscriptions,
        }
    });
    let first = form.read(cx).fields.first().map(|(_, _, input)| input.clone());
    let focus_once = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false)
            && let Some(input) = &first
        {
            input.focus_handle(cx).focus(window, cx);
        }
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(30.).to_pixels(window.rem_size()))
            .title(title.clone())
            // The form closes it once it is complete. By itself, Enter would close it with everything entered so far
            .on_ok(|_, _, _| false)
            .child(form.clone())
    });
}

/// Lets the user pick one of a few names. Nothing is preselected, so nothing is chosen by accident.
pub fn choose(
    title: String,
    note: String,
    options: Vec<String>,
    window: &mut Window,
    cx: &mut App,
    on_choose: impl Fn(&str, &mut Window, &mut App) + 'static,
) {
    let title: SharedString = title.into();
    let note: SharedString = note.into();
    let options: Rc<[SharedString]> = options.into_iter().map(Into::into).collect();
    let on_choose = Rc::new(on_choose);
    window.open_dialog(cx, move |dialog, window, cx| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(30.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(note.clone()),
                    )
                    .child(v_flex().gap_2().max_h(rems(18.)).overflow_y_scrollbar().children(
                        options.iter().enumerate().map(|(ix, name)| {
                            let (name, on_choose) = (name.clone(), on_choose.clone());
                            Button::new(("choice", ix))
                                .label(name.clone())
                                .on_click(move |_, window, cx| {
                                    let (name, on_choose) = (name.clone(), on_choose.clone());
                                    // Closing first lets the handler open a follow-up dialog on top
                                    window.defer(cx, move |window, cx| {
                                        window.close_dialog(cx);
                                        on_choose(&name, window, cx);
                                    });
                                })
                        }),
                    ))
                    .child(
                        h_flex().justify_end().child(
                            Button::new("choice-cancel")
                                .label(t!("app.common.cancel"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    ),
            )
    });
}

/// A question about something harmless that is still better not started by accident.
pub fn ask(
    title: String,
    text: String,
    ok: String,
    window: &mut Window,
    cx: &mut App,
    on_ok: impl Fn(&mut Window, &mut App) + 'static,
) {
    let (title, text, ok): (SharedString, SharedString, SharedString) =
        (title.into(), text.into(), ok.into());
    let on_ok = Rc::new(on_ok);
    window.open_alert_dialog(cx, move |alert, window, _| {
        let on_ok = on_ok.clone();
        alert
            .entrance(crate::motion::DIALOG)
            .confirm()
            .width(rems(28.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(div().text_sm().child(text.clone()))
            .ok_text(ok.clone())
            .cancel_text(t!("app.common.cancel"))
            .on_ok(move |_, window, cx| {
                on_ok(window, cx);
                true
            })
    });
}

/// A decision about something that cannot simply be undone afterwards.
pub struct Confirmation {
    pub title: String,
    /// What will happen.
    pub effect: String,
    /// How many files or commits are affected.
    pub scope: String,
    /// Whether and how it can be taken back.
    pub undo: String,
    pub confirm: String,
}

pub fn confirm(
    spec: Confirmation,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let on_confirm = Rc::new(on_confirm);
    let title: SharedString = windows::question_title(spec.title, window, cx).into();
    let confirm: SharedString = spec.confirm.into();
    let lines: Rc<[(SharedString, SharedString)]> = Rc::new([
        (t!("app.confirm.effect").into(), spec.effect.into()),
        (t!("app.confirm.scope").into(), spec.scope.into()),
        (t!("app.confirm.undo").into(), spec.undo.into()),
    ]);
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let on_confirm = on_confirm.clone();
        alert
            .entrance(crate::motion::DIALOG)
            .confirm()
            .width(rems(30.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_2()
                    .text_sm()
                    .children(lines.iter().map(|(label, text)| {
                        h_flex()
                            .items_start()
                            .gap_3()
                            .child(
                                div()
                                    .w(rems(5.5))
                                    .flex_none()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(label.clone()),
                            )
                            .child(div().flex_1().min_w_0().child(text.clone()))
                    })),
            )
            .ok_text(confirm.clone())
            .ok_variant(ButtonVariant::Danger)
            .cancel_text(t!("app.common.cancel"))
            .on_ok(move |_, window, cx| {
                let on_confirm = on_confirm.clone();
                window.defer(cx, move |window, cx| on_confirm(window, cx));
                true
            })
    });
}

/// Localized explanation plus Git's own output, for errors reported by a notification.
pub fn show_error(error: GitError, window: &mut Window, cx: &mut App) {
    crate::diagnostics::note(None, &error, cx);
    let title: SharedString = format::error_title(&error).into();
    let hint: SharedString = format::error_hint(&error).into();
    let details: SharedString = format::error_details(&error).into();
    let cause = gitxium_core::diagnose::diagnose(&error);
    let explains = crate::ai::is_ready(&settings(cx).ai);
    let error = Rc::new(error);
    window.open_dialog(cx, move |dialog, window, cx| {
        let copied = details.clone();
        let asked = error.clone();
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(38.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_3()
                    .child(div().text_sm().child(hint.clone()))
                    .children(cause.map(|cause| connection_help(cause, cx)))
                    .child(git_output(details.clone(), cx))
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .when(explains, |this| {
                                this.child(
                                    Button::new("explain-error")
                                        .label(t!("hosting.explain.error"))
                                        .on_click(move |_, window, cx| explain::error(&asked, window, cx)),
                                )
                            })
                            .child(
                                Button::new("error-diagnostics")
                                    .label(t!("desktop.diagnostics.command"))
                                    .on_click(|_, window, cx| diagnostics::open(window, cx)),
                            )
                            .child(Button::new("copy-error").label(t!("app.common.copy")).on_click(
                                move |_, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                                },
                            ))
                            .child(
                                Button::new("close-error")
                                    .primary()
                                    .label(t!("app.common.close"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            ),
                    ),
            )
    });
}

/// Why a connection failed in particular, with a way to the setting that decides about it.
fn connection_help(cause: Cause, cx: &App) -> impl IntoElement + use<> {
    let section = match cause.remedy() {
        Remedy::Proxy => Some((Section::Network, t!("hosting.proxy.title"))),
        Remedy::Accounts => Some((Section::Accounts, t!("hosting.account.manage"))),
        Remedy::SshKeys => Some((Section::Ssh, t!("hosting.ssh.title"))),
        Remedy::Remote | Remedy::Wait => None,
    };
    h_flex()
        .gap_3()
        .p_3()
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted)
        .text_sm()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(translate(&format!("hosting.cause.{}", cause.id()), &[])),
        )
        .children(section.map(|(section, label)| {
            Button::new("fix-connection")
                .label(label)
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    window.defer(cx, move |window, cx| connections::open(section, window, cx));
                })
        }))
}

/// Scrollable box with Git's untranslated output.
pub fn git_output(text: SharedString, cx: &App) -> impl IntoElement {
    output_box(text, 14., cx)
}

/// The same with a height of its own, in rems.
pub fn output_box(text: SharedString, height: f32, cx: &App) -> impl IntoElement {
    div()
        .max_h(rems(height))
        .rounded(cx.theme().radius)
        .bg(cx.theme().muted)
        .font_family(cx.theme().mono_font_family.clone())
        .text_xs()
        .overflow_y_scrollbar()
        .child(div().p_3().child(text))
}
