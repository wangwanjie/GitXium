//! Writing something longer than a line: comments, reviews, pull requests and remarks. The text is reported while it
//! is typed, so the caller can keep it until it has really been used.

use std::rc::Rc;

use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, Focusable as _, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Window,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputEvent, InputState, Textarea, TextareaState},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

#[derive(Default)]
pub struct Compose {
    pub title: String,
    pub note: Option<String>,
    /// Label and first value of each single line; all of them must be filled in.
    pub lines: Vec<(String, String)>,
    /// Label and first value of the text.
    pub text: Option<(String, String)>,
    /// Without a text there is nothing to send.
    pub needs_text: bool,
    /// Exactly one of these is chosen; the first one at the start.
    pub choices: Vec<String>,
    /// Those of the choices that go without a text.
    pub silent: Vec<usize>,
    pub toggle: Option<(String, bool)>,
    pub submit: String,
}

#[derive(Debug, Default)]
pub struct Composed {
    pub lines: Vec<String>,
    pub text: String,
    pub choice: usize,
    pub toggle: bool,
}

type Submit = Rc<dyn Fn(Composed, &mut Window, &mut App)>;
type Typed = Rc<dyn Fn(String, &mut App)>;

struct Form {
    spec: Compose,
    lines: Vec<Entity<InputState>>,
    text: Option<Entity<TextareaState>>,
    choice: usize,
    toggle: bool,
    submit: Submit,
    _subscriptions: Vec<Subscription>,
}

pub fn open(
    spec: Compose,
    window: &mut Window,
    cx: &mut App,
    typed: impl Fn(String, &mut App) + 'static,
    submit: impl Fn(Composed, &mut Window, &mut App) + 'static,
) {
    let title: SharedString = spec.title.clone().into();
    let typed: Typed = Rc::new(typed);
    let form = cx.new(|cx| {
        let mut subscriptions = vec![];
        let lines: Vec<_> = spec
            .lines
            .iter()
            .map(|(_, value)| {
                let input = cx.new(|cx| InputState::new(window, cx).default_value(value.clone()));
                subscriptions.push(cx.subscribe(&input, |_: &mut Form, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        cx.notify();
                    }
                }));
                input
            })
            .collect();
        let text = spec.text.as_ref().map(|(_, value)| {
            let input = cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(4, 14)
                    .default_value(value.clone())
            });
            subscriptions.push(cx.subscribe(&input, move |_, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = input.read(cx).value().to_string();
                    typed(text, cx);
                    cx.notify();
                }
            }));
            input
        });
        Form {
            toggle: spec.toggle.as_ref().is_some_and(|(_, checked)| *checked),
            spec,
            lines,
            text,
            choice: 0,
            submit: Rc::new(submit),
            _subscriptions: subscriptions,
        }
    });
    let first = {
        let form = form.read(cx);
        match (form.lines.first(), &form.text) {
            (Some(line), _) => Some(line.focus_handle(cx)),
            (None, Some(text)) => Some(text.focus_handle(cx)),
            _ => None,
        }
    };
    let focus_once = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false)
            && let Some(first) = &first
        {
            first.focus(window, cx);
        }
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(36.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(form.clone())
    });
}

impl Form {
    fn text(&self, cx: &App) -> String {
        self.text
            .as_ref()
            .map_or_else(String::new, |text| text.read(cx).value().trim_end().to_owned())
    }

    /// The text does not belong to the choice that was made.
    fn is_silent(&self) -> bool {
        self.spec.silent.contains(&self.choice)
    }

    fn is_complete(&self, cx: &App) -> bool {
        let filled = |text: &str| !text.trim().is_empty();
        self.lines.iter().all(|line| filled(&line.read(cx).value()))
            && (!self.spec.needs_text || self.is_silent() || filled(&self.text(cx)) || self.toggle)
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.is_complete(cx) {
            return;
        }
        let composed = Composed {
            lines: self
                .lines
                .iter()
                .map(|line| line.read(cx).value().trim().to_owned())
                .collect(),
            text: if self.is_silent() {
                String::new()
            } else {
                self.text(cx)
            },
            choice: self.choice,
            toggle: self.toggle && !self.is_silent(),
        };
        let submit = self.submit.clone();
        // Closing first lets the handler open a follow-up dialog on top
        window.defer(cx, move |window, cx| {
            window.close_dialog(cx);
            submit(composed, window, cx);
        });
    }
}

impl Render for Form {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let complete = self.is_complete(cx);
        let choice = self.choice;
        let choices = self.spec.choices.iter().enumerate().map(|(ix, label)| {
            Button::new(("compose-choice", ix))
                .small()
                .label(label.clone())
                .selected(choice == ix)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.choice = ix;
                    cx.notify();
                }))
        });
        let choices: Vec<Button> = choices.collect();
        let silent = self.is_silent();
        v_flex()
            .gap_3()
            .when_some(self.spec.note.clone(), |this, note| {
                this.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(note),
                )
            })
            .when(!choices.is_empty(), |this| {
                this.child(h_flex().flex_wrap().gap_2().children(choices))
            })
            .children(
                self.spec
                    .lines
                    .iter()
                    .zip(&self.lines)
                    .enumerate()
                    .map(|(ix, ((label, _), input))| {
                        v_flex()
                            .gap_1()
                            .child(div().text_sm().child(label.clone()))
                            .child(
                                Input::new(input)
                                    .id(("compose-line", ix))
                                    .aria_label(label.clone()),
                            )
                    }),
            )
            .when_some(
                self.spec.text.as_ref().zip(self.text.as_ref()),
                |this, ((label, _), input)| {
                    this.child(
                        v_flex()
                            .gap_1()
                            .child(div().text_sm().child(label.clone()))
                            .child(Textarea::new(input).aria_label(label.clone()).disabled(silent)),
                    )
                },
            )
            .when_some(self.spec.toggle.clone(), |this, (label, _)| {
                this.child(
                    Checkbox::new("compose-toggle")
                        .label(label)
                        .checked(self.toggle && !silent)
                        .disabled(silent)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.toggle = *checked;
                            cx.notify();
                        })),
                )
            })
            .child(
                h_flex()
                    .pt_1()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("compose-cancel")
                            .label(t!("app.common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("compose-submit")
                            .primary()
                            .label(self.spec.submit.clone())
                            .disabled(!complete)
                            .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                    ),
            )
    }
}
