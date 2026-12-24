//! A program with its arguments, one per line. Lines instead of one text keep them apart without any quoting rules.

use std::rc::Rc;

use gitxium_core::GitError;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _, InteractiveElement as _,
    IntoElement, KeystrokeEvent, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        input::{Input, InputState, Textarea, TextareaState},
        kbd::Kbd,
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::keymap::{self, Problem},
    format,
    settings::settings,
};

/// What the form edits. Parts that make no sense for a kind of command are left out.
#[derive(Debug, Clone, Default)]
pub struct Values {
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    /// Index into the places, for commands that belong to a menu.
    pub place: Option<usize>,
    pub toggles: Vec<bool>,
    pub key: Option<String>,
}

pub struct Spec {
    pub title: String,
    pub values: Values,
    /// Names of the places and the variables each of them knows.
    pub places: Vec<(String, &'static [&'static str])>,
    pub toggles: Vec<String>,
    /// The ID that owns the key; `None` leaves the key out.
    pub key_of: Option<String>,
}

type Save = Rc<dyn Fn(Values, &mut Window, &mut App) -> Result<(), GitError>>;

struct CommandForm {
    name: Entity<InputState>,
    program: Entity<InputState>,
    args: Entity<TextareaState>,
    values: Values,
    places: Vec<(String, &'static [&'static str])>,
    toggles: Vec<String>,
    key_of: Option<String>,
    recorder: FocusHandle,
    recording: Option<Subscription>,
    problem: Option<String>,
    save: Save,
}

/// Opens the form. `save` may refuse, and then the form stays open and says why.
pub fn open(
    spec: Spec,
    window: &mut Window,
    cx: &mut App,
    save: impl Fn(Values, &mut Window, &mut App) -> Result<(), GitError> + 'static,
) {
    let title: SharedString = spec.title.into();
    let form = cx.new(|cx| {
        let values = spec.values;
        CommandForm {
            name: cx.new(|cx| InputState::new(window, cx).default_value(values.name.clone())),
            program: cx.new(|cx| InputState::new(window, cx).default_value(values.program.clone())),
            args: cx.new(|cx| {
                TextareaState::new(window, cx)
                    .auto_grow(3, 8)
                    .default_value(values.args.join("\n"))
            }),
            values,
            places: spec.places,
            toggles: spec.toggles,
            key_of: spec.key_of,
            recorder: cx.focus_handle(),
            recording: None,
            problem: None,
            save: Rc::new(save),
        }
    });
    let first = form.read(cx).name.clone();
    window.defer(cx, move |window, cx| first.focus_handle(cx).focus(window, cx));
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(34.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(form.clone())
    });
}

impl CommandForm {
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |input: &Entity<InputState>, cx: &App| input.read(cx).value().trim().to_owned();
        let mut values = self.values.clone();
        values.name = text(&self.name, cx);
        values.program = text(&self.program, cx);
        // An empty line is no argument; one with only blanks is
        values.args = self
            .args
            .read(cx)
            .value()
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect();
        let (save, form) = (self.save.clone(), cx.entity().downgrade());
        window.defer(cx, move |window, cx| match save(values, window, cx) {
            Ok(()) => window.close_dialog(cx),
            Err(error) => {
                let _ = form.update(cx, |this, cx| {
                    this.problem = Some(format::error_details(&error));
                    cx.notify();
                });
            }
        });
    }

    fn record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        self.recorder.focus(window, cx);
        let form = cx.weak_entity();
        self.recording = Some(
            cx.intercept_keystrokes(move |event: &KeystrokeEvent, window, cx| {
                let taken = form.update(cx, |this, cx| this.on_key(event, window, cx));
                if taken.unwrap_or(false) {
                    cx.stop_propagation();
                }
            }),
        );
        cx.notify();
    }

    fn on_key(&mut self, event: &KeystrokeEvent, window: &Window, cx: &mut Context<Self>) -> bool {
        let (Some(id), true) = (&self.key_of, self.recording.is_some()) else {
            return false;
        };
        if !self.recorder.is_focused(window) {
            self.recording = None;
            cx.notify();
            return false;
        }
        let key = &event.keystroke;
        if ["shift", "control", "alt", "platform", "function"].contains(&key.key.as_str()) {
            return true;
        }
        self.recording = None;
        if key.key != "escape" {
            self.problem = match keymap::check_own(id, key, settings(cx)) {
                Ok(()) => {
                    self.values.key = Some(keymap::written(key));
                    None
                }
                Err(Problem::Reserved) => Some(t!("app.shortcuts.reserved")),
                Err(Problem::NeedsModifier) => Some(t!("app.shortcuts.needs_modifier")),
                Err(Problem::Taken(other)) => Some(t!(
                    "app.shortcuts.taken",
                    name = other.label().trim_end_matches('…')
                )),
                Err(Problem::TakenByOwn) => Some(t!("desktop.custom.key_taken")),
            };
        }
        cx.notify();
        true
    }

    fn render_place(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let current = self.values.place?;
        let names: Vec<String> = self.places.iter().map(|(name, _)| name.clone()).collect();
        let owner = cx.entity().downgrade();
        let button = Button::new("command-place")
            .label(names.get(current).cloned().unwrap_or_default())
            .accessibility_label(t!("desktop.command.place"))
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                names.iter().enumerate().fold(menu, |menu, (ix, name)| {
                    let owner = owner.clone();
                    menu.item(PopupMenuItem::new(name.clone()).checked(ix == current).on_click(
                        move |_, _, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                this.values.place = Some(ix);
                                cx.notify();
                            });
                        },
                    ))
                })
            });
        Some(field(t!("desktop.command.place"), button).into_any_element())
    }

    fn render_key(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.key_of.as_ref()?;
        let shown = self.values.key.as_deref().and_then(keymap::parse);
        let row = h_flex()
            .gap_2()
            .map(|this| {
                if self.recording.is_some() {
                    this.child(
                        div()
                            .text_color(cx.theme().primary)
                            .child(t!("app.shortcuts.press")),
                    )
                } else {
                    this.children(shown.clone().map(Kbd::new)).child(
                        Button::new("command-key")
                            .small()
                            .label(t!("app.shortcuts.change"))
                            .on_click(cx.listener(|this, _, window, cx| this.record(window, cx))),
                    )
                }
            })
            .when(shown.is_some(), |this| {
                this.child(
                    Button::new("command-key-remove")
                        .small()
                        .ghost()
                        .label(t!("app.common.remove"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.values.key = None;
                            cx.notify();
                        })),
                )
            });
        Some(field(t!("desktop.command.key"), row).into_any_element())
    }
}

fn field(label: String, content: impl IntoElement) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(div().text_sm().child(label))
        .child(content)
}

impl Render for CommandForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let quiet = cx.theme().muted_foreground;
        let known = self
            .places
            .get(self.values.place.unwrap_or(0))
            .map_or(&[][..], |(_, variables)| variables);
        let variables: Vec<String> = known.iter().map(|name| format!("{{{name}}}")).collect();
        let toggles: Vec<AnyElement> = self
            .toggles
            .iter()
            .enumerate()
            .map(|(ix, label)| {
                Checkbox::new(("command-toggle", ix))
                    .label(label.clone())
                    .checked(self.values.toggles.get(ix).copied().unwrap_or(false))
                    .on_click(cx.listener(move |this, on: &bool, _, cx| {
                        if let Some(toggle) = this.values.toggles.get_mut(ix) {
                            *toggle = *on;
                        }
                        cx.notify();
                    }))
                    .into_any_element()
            })
            .collect();
        v_flex()
            .id("command-form")
            .test_support()
            .track_focus(&self.recorder)
            .gap_3()
            .text_sm()
            .child(field(
                t!("desktop.command.name"),
                Input::new(&self.name)
                    .id("command-name")
                    .aria_label(t!("desktop.command.name")),
            ))
            .children(self.render_place(cx))
            .child(field(
                t!("desktop.command.program"),
                Input::new(&self.program)
                    .id("command-program")
                    .aria_label(t!("desktop.command.program")),
            ))
            .child(field(
                t!("desktop.command.args"),
                Textarea::new(&self.args).aria_label(t!("desktop.command.args")),
            ))
            .child(
                div()
                    .text_xs()
                    .text_color(quiet)
                    .child(t!("desktop.command.variables", list = variables.join(" "))),
            )
            .children(toggles)
            .children(self.render_key(cx))
            .when_some(self.problem.clone(), |this, problem| {
                this.child(
                    div()
                        .id("command-problem")
                        .test_support()
                        .aria_label(problem.clone())
                        .text_color(cx.theme().danger)
                        .child(problem),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("command-cancel")
                            .label(t!("app.common.cancel"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("command-save")
                            .primary()
                            .label(t!("app.common.save"))
                            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
                    ),
            )
    }
}
