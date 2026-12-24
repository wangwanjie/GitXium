//! Settings: language, mode, appearance and themes. Every change applies at once.

use gitxium_i18n::{Language, t};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Window,
    component::{
        ActiveTheme as _, WindowExt as _,
        button::Button,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        v_flex,
    },
    div, rems,
};

use crate::{
    settings::{AppSettings, Appearance, Settings, settings, update_settings},
    themes,
};

struct SettingsForm;

/// One option of a setting: text, whether it is chosen, and how to choose it.
struct Choice {
    label: SharedString,
    selected: bool,
    apply: Box<dyn Fn(&mut Settings)>,
}

pub fn open(window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx: &mut Context<SettingsForm>| {
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        SettingsForm
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(36.).to_pixels(window.rem_size()))
            .title(t!("app.command.settings"))
            .child(form.clone())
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

fn row(id: &'static str, title: String, hint: String, choices: Vec<Choice>, cx: &App) -> AnyElement {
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
            .child(
                div()
                    .pt_3()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(t!("app.settings.user_themes")),
            )
    }
}
