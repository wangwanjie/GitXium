//! Every command with its keys. Keys can be recorded anew, removed and reset; a key that is taken says by what.

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    KeystrokeEvent, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{Input, InputEvent, InputState},
        kbd::Kbd,
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::{
        keymap::{self, Problem},
        registry::{self, Command, Scope},
        schemes::{self, Scheme},
    },
    settings::{AppSettings, Settings, SpaceKey, settings, update_settings},
};

struct Shortcuts {
    filter: Entity<InputState>,
    /// The command waiting for its new key.
    recording: Option<(&'static Command, Subscription)>,
    problem: Option<(&'static Command, String)>,
    /// Holds the keyboard while recording, so that no button reacts to the key.
    recorder: FocusHandle,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| Shortcuts::new(window, cx));
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(42.).to_pixels(window.rem_size()))
            .title(t!("app.command.shortcuts"))
            .child(view.clone())
    });
}

impl Shortcuts {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("app.shortcuts.filter")));
        cx.subscribe(&filter, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        let input = filter.clone();
        window.defer(cx, move |window, cx| {
            input.update(cx, |input, cx| input.focus(window, cx));
        });
        Self {
            filter,
            recording: None,
            problem: None,
            recorder: cx.focus_handle(),
        }
    }

    fn record(&mut self, command: &'static Command, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        self.recorder.focus(window, cx);
        let view = cx.weak_entity();
        // Before any binding is looked up: the key pressed may already do something
        let keys = cx.intercept_keystrokes(move |event: &KeystrokeEvent, window, cx| {
            let taken = view.update(cx, |this, cx| this.on_key(event, window, cx));
            if taken.unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        self.recording = Some((command, keys));
        cx.notify();
    }

    /// Returns whether the key was meant for the recording.
    fn on_key(&mut self, event: &KeystrokeEvent, window: &Window, cx: &mut Context<Self>) -> bool {
        let Some((command, _)) = &self.recording else {
            return false;
        };
        let command = *command;
        if !self.recorder.is_focused(window) {
            self.recording = None;
            cx.notify();
            return false;
        }
        let key = &event.keystroke;
        if matches!(
            key.key.as_str(),
            "shift" | "control" | "alt" | "platform" | "function"
        ) {
            return true;
        }
        if key.key == "escape" && !key.modifiers.modified() {
            self.recording = None;
            cx.notify();
            return true;
        }
        match keymap::check(command, key, settings(cx)) {
            Ok(()) => {
                self.recording = None;
                self.problem = None;
                let keys = vec![keymap::written(key)];
                update_settings(cx, |settings| {
                    settings.keymap.insert(command.id.into(), keys);
                });
            }
            Err(problem) => {
                self.problem = Some((command, problem.text()));
            }
        }
        cx.notify();
        true
    }

    fn render_command(&self, command: &'static Command, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let current = settings(cx);
        let keys = keymap::keys(command, current);
        let displaced = keymap::displaced(command, current);
        let changed = current.keymap.contains_key(command.id);
        let recording = self
            .recording
            .as_ref()
            .is_some_and(|(other, _)| *other == command);
        let problem = self.problem.as_ref().filter(|(other, _)| *other == command);
        let text = if keys.is_empty() {
            t!("app.shortcuts.none")
        } else {
            keys.join(", ")
        };
        h_flex()
            .id(SharedString::from(format!("key:{}", command.id)))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(format!("{}, {text}", name(command)))
            .min_h(rems(2.))
            .gap_2()
            .text_sm()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(name(command)))
                    .children(displaced.into_iter().filter_map(|(keys, holder)| {
                        let key = Kbd::format(&keymap::parse(&keys)?);
                        let text = format!("{key}: {}", holder.text());
                        Some(
                            div()
                                .id(SharedString::from(format!("key-lost:{keys}")))
                                .test_support()
                                .aria_label(text.clone())
                                .text_xs()
                                .text_color(theme.warning)
                                .child(text),
                        )
                    }))
                    .when_some(problem, |this, (_, problem)| {
                        this.child(
                            div()
                                .id("key-problem")
                                .test_support()
                                .aria_label(problem.clone())
                                .text_xs()
                                .text_color(theme.danger)
                                .child(problem.clone()),
                        )
                    }),
            )
            .map(|this| {
                if recording {
                    return this.child(
                        div()
                            .text_xs()
                            .text_color(theme.primary)
                            .child(t!("app.shortcuts.press")),
                    );
                }
                this.children(keys.iter().filter_map(|keys| keymap::parse(keys)).map(Kbd::new))
                    .child(
                        Button::new("change-key")
                            .xsmall()
                            .ghost()
                            .label(t!("app.shortcuts.change"))
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.record(command, window, cx)),
                            ),
                    )
                    .when(!keys.is_empty(), |this| {
                        this.child(
                            Button::new("remove-key")
                                .xsmall()
                                .ghost()
                                .label(t!("app.common.remove"))
                                .on_click(move |_, _, cx| {
                                    update_settings(cx, |settings| {
                                        settings.keymap.insert(command.id.into(), Vec::new());
                                    });
                                }),
                        )
                    })
                    .when(changed, |this| {
                        this.child(
                            Button::new("reset-key")
                                .xsmall()
                                .ghost()
                                .label(t!("app.shortcuts.reset"))
                                .on_click(cx.listener(move |this, _, _, cx| this.reset(command, cx))),
                        )
                    })
            })
            .into_any_element()
    }

    /// Back to the default, unless another command has got that key in the meantime.
    fn reset(&mut self, command: &'static Command, cx: &mut Context<Self>) {
        let current = settings(cx);
        let taken = keymap::default_keys(command, current)
            .iter()
            .filter_map(|keys| keymap::parse(keys))
            .filter_map(|key| keymap::check(command, &key, current).err())
            .find(|problem| matches!(problem, Problem::Taken(_) | Problem::TakenByOwn));
        if let Some(problem) = taken {
            self.problem = Some((command, problem.text()));
        } else {
            self.problem = None;
            update_settings(cx, |settings| {
                settings.keymap.remove(command.id);
            });
        }
        cx.notify();
    }
}

impl Problem {
    pub fn text(self) -> String {
        match self {
            Self::Reserved => t!("app.shortcuts.reserved"),
            Self::NeedsModifier => t!("app.shortcuts.needs_modifier"),
            Self::Taken(other) => t!("app.shortcuts.taken", name = name(other)),
            Self::TakenByOwn => t!("desktop.custom.key_taken"),
        }
    }
}

pub fn name(command: &Command) -> String {
    command.label().trim_end_matches('…').to_owned()
}

impl Render for Shortcuts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.filter.read(cx).value().to_lowercase();
        let current = settings(cx);
        let matches = |command: &Command| {
            let text = command.search_text();
            query.split_whitespace().all(|word| text.contains(word))
                || keymap::is_meant(&query, &keymap::keys(command, current))
        };
        let groups = [
            (Scope::App, t!("app.palette.general")),
            (Scope::Repository, t!("app.palette.repository")),
            (Scope::List, t!("app.shortcuts.lists")),
        ]
        .map(|(scope, title)| {
            let commands: Vec<&'static Command> = registry::ALL
                .iter()
                .copied()
                // One that is only in menus can still have keys, which work where its objects are listed
                .filter(|command| !command.menu_only || command.has_list_keys())
                .filter(|command| command.scope == scope && matches(command))
                .collect();
            (title, commands)
        });
        let muted = cx.theme().muted_foreground;
        let any = !settings(cx).keymap.is_empty();
        v_flex()
            .gap_3()
            .track_focus(&self.recorder)
            .child(Input::new(&self.filter).id("shortcut-filter").small())
            .child(
                v_flex().max_h(rems(28.)).overflow_y_scrollbar().children(
                    groups
                        .into_iter()
                        .filter(|(_, commands)| !commands.is_empty())
                        .map(|(title, commands)| {
                            v_flex()
                                .pb_3()
                                .child(
                                    div()
                                        .py_1()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(muted)
                                        .child(title),
                                )
                                .children(
                                    commands
                                        .into_iter()
                                        .map(|command| self.render_command(command, cx))
                                        .collect::<Vec<_>>(),
                                )
                        }),
                ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_xs()
                            .text_color(muted)
                            .child(t!("app.shortcuts.note")),
                    )
                    .when(any, |this| {
                        this.child(
                            Button::new("reset-keys")
                                .small()
                                .label(t!("app.shortcuts.reset_all"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.problem = None;
                                    update_settings(cx, |settings| settings.keymap.clear());
                                })),
                        )
                    }),
            )
    }
}

struct SchemeNotice;

/// Once a scheme is chosen, in whatever way, the notice about it would only be wrong.
pub fn keys_changed(window: &mut Window, cx: &mut App) {
    if settings(cx).key_scheme.is_some() {
        window.remove_notification::<SchemeNotice>(cx);
    }
}

/// Tells users of an earlier version once what is different about their keys. One thing at a time: what waits is told
/// at the next start.
pub fn explain_changes(window: &mut Window, cx: &mut App) {
    let current = settings(cx);
    if !current.scheme_explained {
        let is_new = current.key_scheme.is_none();
        update_settings(cx, |settings| settings.scheme_explained = true);
        if is_new {
            explain::<SchemeNotice>(
                t!("app.scheme.explain", name = Scheme::of(settings(cx)).label()),
                "keep-keys",
                t!("app.scheme.keep"),
                |settings| settings.key_scheme = Some(schemes::GITXIUM.id.into()),
                window,
                cx,
            );
            return;
        }
    }
    let current = settings(cx);
    if keymap::has_space_choice() && current.space == SpaceKey::Classic && !current.space_explained {
        struct SpaceNotice;
        update_settings(cx, |settings| settings.space_explained = true);
        explain::<SpaceNotice>(
            t!("app.space.explain"),
            "space-preview",
            t!("app.space.use_preview"),
            |settings| settings.space = SpaceKey::Preview,
            window,
            cx,
        );
    }
}

/// A notice that stays until it is closed or its one button has changed a setting.
fn explain<Notice: 'static>(
    text: String,
    button: &'static str,
    label: String,
    change: fn(&mut Settings),
    window: &mut Window,
    cx: &mut App,
) {
    window.defer(cx, move |window, cx| {
        window.push_notification(
            Notification::info(text)
                .id::<Notice>()
                .autohide(false)
                .action(move |_, _, cx| {
                    Button::new(button)
                        .small()
                        .label(label.clone())
                        .on_click(cx.listener(move |notice, _, window, cx| {
                            update_settings(cx, change);
                            notice.dismiss(window, cx);
                        }))
                }),
            cx,
        );
    });
}
