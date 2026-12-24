//! Settings: language, mode, appearance and themes. Every change applies at once.

use gitxium_core::ai::Provider;
use gitxium_i18n::{Language, t};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, WindowExt as _,
        button::Button,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::keymap,
    ai,
    dialogs::{self, Field, Prompt, prompt},
    settings::{AppSettings, Appearance, Settings, SpaceKey, settings, update_settings},
    themes,
    views::{connections, settings_desktop::DesktopSettings, shortcuts},
};

struct SettingsForm {
    desktop: Entity<DesktopSettings>,
}

/// One option of a setting: text, whether it is chosen, and how to choose it.
pub(super) struct Choice {
    pub label: SharedString,
    pub selected: bool,
    pub apply: Box<dyn Fn(&mut Settings)>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx: &mut Context<SettingsForm>| {
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        SettingsForm {
            desktop: cx.new(DesktopSettings::new),
        }
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(36.).to_pixels(window.rem_size()))
            .title(t!("app.command.settings"))
            .child(
                // More than fits on a small screen
                div()
                    .max_h(window.viewport_size().height * 0.7)
                    .overflow_y_scrollbar()
                    // Clear of the scroll bar, which lies over the content
                    .child(div().pr_3().child(form.clone())),
            )
    });
}

fn languages(current: Option<&str>) -> Vec<Choice> {
    let system = Choice {
        label: t!("app.settings.system").into(),
        selected: current.is_none(),
        apply: Box::new(|settings| settings.language = None),
    };
    let known = Language::ALL.into_iter().map(|language| Choice {
        label: language.native_name().into(),
        selected: current == Some(language.code()),
        apply: Box::new(move |settings| settings.language = Some(language.code().into())),
    });
    std::iter::once(system).chain(known).collect()
}

fn appearances(current: Appearance) -> Vec<Choice> {
    [
        (Appearance::System, t!("app.settings.system")),
        (Appearance::Light, t!("app.settings.light")),
        (Appearance::Dark, t!("app.settings.dark")),
    ]
    .into_iter()
    .map(|(value, label)| Choice {
        label: label.into(),
        selected: current == value,
        apply: Box::new(move |settings| settings.appearance = value),
    })
    .collect()
}

fn space_choices(current: SpaceKey) -> Vec<Choice> {
    [
        (SpaceKey::Preview, t!("app.space.preview")),
        (SpaceKey::Classic, t!("app.space.classic")),
    ]
    .into_iter()
    .map(|(value, label)| Choice {
        label: label.into(),
        selected: current == value,
        apply: Box::new(move |settings| settings.space = value),
    })
    .collect()
}

fn theme_choices(dark: bool, current: &str, cx: &App) -> Vec<Choice> {
    themes::choices(cx)
        .into_iter()
        .filter(|choice| choice.dark == dark)
        .map(|choice| Choice {
            selected: choice.name == current,
            label: choice.label,
            apply: Box::new(move |settings| {
                let name = choice.name.to_string();
                if dark {
                    settings.dark_theme = name;
                } else {
                    settings.light_theme = name;
                }
            }),
        })
        .collect()
}

fn fetch_choices(current: u32) -> Vec<Choice> {
    [0, 5, 10, 30, 60]
        .into_iter()
        .map(|minutes| Choice {
            label: if minutes == 0 {
                t!("app.ai.off").into()
            } else {
                t!("repo.auto_fetch.every", count = minutes).into()
            },
            selected: current == minutes,
            apply: Box::new(move |settings| settings.auto_fetch_minutes = minutes),
        })
        .collect()
}

/// "Off" and the four providers. Choosing one is the consent to send changes there.
fn ai_choices(current: &Settings) -> Vec<Choice> {
    let off = Choice {
        label: t!("app.ai.off").into(),
        selected: !ai::is_ready(&current.ai),
        apply: Box::new(|settings| settings.ai.enabled = false),
    };
    let providers = [
        Provider::ClaudeCode,
        Provider::Codex,
        Provider::Anthropic,
        Provider::OpenAiCompatible,
    ];
    let known = providers.into_iter().map(|provider| Choice {
        label: ai::provider_name(provider).into(),
        selected: current.ai.enabled && current.ai.provider == Some(provider),
        apply: Box::new(move |settings| {
            if settings.ai.provider != Some(provider) {
                // An address or model of one service means nothing to another
                settings.ai.base_url = None;
                settings.ai.model = None;
            }
            settings.ai.provider = Some(provider);
            settings.ai.enabled = true;
        }),
    });
    std::iter::once(off).chain(known).collect()
}

/// Model, address and key of the chosen provider. The key goes to the system keychain.
fn configure_ai(window: &mut Window, cx: &mut App) {
    let current = settings(cx).ai.clone();
    let Some(provider) = current.provider else {
        return;
    };
    let api = provider.needs_key();
    let mut fields = vec![
        Field::new(t!("app.ai.model"))
            .value(current.model.unwrap_or_default())
            .optional(),
    ];
    if api {
        fields.push(
            Field::new(t!("app.ai.base_url"))
                .value(current.base_url.unwrap_or_default())
                .placeholder("https://")
                .optional(),
        );
        fields.push(
            Field::new(t!("app.ai.key"))
                .placeholder(t!("app.ai.key_hint"))
                .secret()
                .optional(),
        );
    }
    prompt(
        Prompt {
            title: t!("app.ai.setup_title", name = ai::provider_name(provider)),
            note: None,
            fields,
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        },
        window,
        cx,
        |answers, window, cx| {
            let model = answers.optional(0).map(str::to_owned);
            let base_url = answers.optional(1).map(str::to_owned);
            update_settings(cx, |settings| {
                settings.ai.model = model;
                settings.ai.base_url = base_url;
            });
            let Some(key) = answers.optional(2).map(str::to_owned) else {
                return;
            };
            let settings = settings(cx).ai.clone();
            // The system may ask the user for permission, so this must not block the window
            let stored = cx.background_spawn(async move { ai::store_key(&settings, &key) });
            window
                .spawn(cx, async move |cx| {
                    if let Err(error) = stored.await {
                        let _ = cx.update(|window, cx| dialogs::show_error(error, window, cx));
                    }
                })
                .detach();
        },
    );
}

pub(super) fn row(
    id: &'static str,
    title: String,
    hint: String,
    choices: Vec<Choice>,
    cx: &App,
) -> AnyElement {
    let current = choices
        .iter()
        .find(|choice| choice.selected)
        .map_or_else(SharedString::default, |choice| choice.label.clone());
    let choices = std::rc::Rc::new(choices);
    h_flex()
        .py_3()
        .gap_4()
        .border_b_1()
        .border_color(cx.theme().border.opacity(0.6))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().child(title.clone()))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                ),
        )
        .child(
            Button::new(id)
                .label(current)
                .dropdown_caret(true)
                .accessibility_label(title)
                .dropdown_menu_with_anchor(gpui_kit::Anchor::TopRight, move |menu, _, _| {
                    (0..choices.len()).fold(menu, |menu, ix| {
                        let choices = choices.clone();
                        menu.item(
                            PopupMenuItem::new(choices[ix].label.clone())
                                .checked(choices[ix].selected)
                                .on_click(move |_, _, cx| {
                                    update_settings(cx, |settings| (choices[ix].apply)(settings));
                                }),
                        )
                    })
                }),
        )
        .into_any_element()
}

impl Render for SettingsForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = settings(cx).clone();
        let modes = vec![
            Choice {
                label: t!("app.mode.simple").into(),
                selected: current.simple,
                apply: Box::new(|settings| settings.simple = true),
            },
            Choice {
                label: t!("app.mode.pro").into(),
                selected: !current.simple,
                apply: Box::new(|settings| settings.simple = false),
            },
        ];
        v_flex()
            .child(row(
                "setting-language",
                t!("app.settings.language"),
                t!("app.settings.language_hint"),
                languages(current.language.as_deref()),
                cx,
            ))
            .child(row(
                "setting-mode",
                t!("app.settings.mode"),
                t!("app.settings.mode_hint"),
                modes,
                cx,
            ))
            .child(row(
                "setting-appearance",
                t!("app.settings.appearance"),
                t!("app.settings.appearance_hint"),
                appearances(current.appearance),
                cx,
            ))
            .child(row(
                "setting-light-theme",
                t!("app.settings.light_theme"),
                t!("app.settings.light_theme_hint"),
                theme_choices(false, &current.light_theme, cx),
                cx,
            ))
            .child(row(
                "setting-dark-theme",
                t!("app.settings.dark_theme"),
                t!("app.settings.dark_theme_hint"),
                theme_choices(true, &current.dark_theme, cx),
                cx,
            ))
            .child(row(
                "setting-auto-fetch",
                t!("repo.auto_fetch.title"),
                t!("repo.auto_fetch.hint"),
                fetch_choices(current.auto_fetch_minutes),
                cx,
            ))
            .child(row(
                "setting-ai",
                t!("app.ai.title"),
                t!("app.ai.hint"),
                ai_choices(&current),
                cx,
            ))
            .child(self.desktop.clone())
            .when(keymap::has_space_choice(), |this| {
                this.child(row(
                    "setting-space",
                    t!("app.space.title"),
                    t!("app.space.hint"),
                    space_choices(current.space),
                    cx,
                ))
            })
            .child(
                h_flex().pt_2().justify_end().child(
                    Button::new("open-shortcuts")
                        .small()
                        .label(t!("app.command.shortcuts"))
                        .on_click(|_, window, cx| shortcuts::open(window, cx)),
                ),
            )
            .child(
                h_flex().pt_2().justify_end().child(
                    Button::new("open-connections")
                        .small()
                        .label(t!("hosting.connections"))
                        .on_click(|_, window, cx| {
                            connections::open(connections::Section::Accounts, window, cx)
                        }),
                ),
            )
            .when(ai::is_ready(&current.ai), |this| {
                this.child(
                    h_flex().pt_2().justify_end().child(
                        Button::new("configure-ai")
                            .small()
                            .label(t!("app.ai.configure"))
                            .on_click(|_, window, cx| configure_ai(window, cx)),
                    ),
                )
            })
            .child(
                div()
                    .pt_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("app.settings.user_themes")),
            )
    }
}
