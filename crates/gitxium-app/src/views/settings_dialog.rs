//! Settings, one section at a time: a list of sections on the left, the rows of the chosen one beside it. Every
//! change applies at once.

use gitxium_core::ai::Provider;
use gitxium_i18n::{Language, t};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _,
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
    actions::{
        keymap,
        schemes::{self, Scheme},
    },
    ai,
    desktop::Updates,
    dialogs::{self, Field, Prompt, prompt},
    settings::{AppSettings, Appearance, Settings, SpaceKey, settings, update_settings},
    themes,
    views::{
        connections, settings_desktop::DesktopSettings, settings_terminal::TerminalSettings, shortcuts,
        updates,
    },
};

/// What the settings are sorted into. Each shows only its own rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    General,
    Appearance,
    Code,
    Terminal,
    Keyboard,
    Sync,
    Ai,
    Tools,
}

impl Section {
    pub const ALL: [Self; 8] = [
        Self::General,
        Self::Appearance,
        Self::Code,
        Self::Terminal,
        Self::Keyboard,
        Self::Sync,
        Self::Ai,
        Self::Tools,
    ];

    fn title(self) -> String {
        match self {
            Self::General => t!("app.settings.section.general"),
            Self::Appearance => t!("app.settings.section.appearance"),
            Self::Code => t!("app.settings.section.code"),
            Self::Terminal => t!("desktop.terminal.toggle"),
            Self::Keyboard => t!("app.settings.section.keyboard"),
            Self::Sync => t!("app.settings.section.sync"),
            Self::Ai => t!("app.ai.title"),
            Self::Tools => t!("app.settings.section.tools"),
        }
    }

    /// Name of the entry in the list of sections.
    pub fn id(self) -> &'static str {
        match self {
            Self::General => "settings-general",
            Self::Appearance => "settings-appearance",
            Self::Code => "settings-code",
            Self::Terminal => "settings-terminal",
            Self::Keyboard => "settings-keyboard",
            Self::Sync => "settings-sync",
            Self::Ai => "settings-ai",
            Self::Tools => "settings-tools",
        }
    }
}

struct SettingsForm {
    section: Section,
    desktop: Entity<DesktopSettings>,
    terminal: Entity<TerminalSettings>,
}

/// One option of a setting: text, whether it is chosen, and how to choose it.
pub(super) struct Choice {
    pub label: SharedString,
    pub selected: bool,
    pub apply: Box<dyn Fn(&mut Settings)>,
}

/// Rows of one section, the buttons that lead further, and a closing remark.
#[derive(Default)]
struct Page {
    rows: Vec<AnyElement>,
    buttons: Vec<AnyElement>,
    note: Option<String>,
}

/// Opens the settings at one section.
pub fn open(section: Section, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx: &mut Context<SettingsForm>| {
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        let desktop = cx.new(DesktopSettings::new);
        // The installed programs arrive later
        cx.observe(&desktop, |_, _, cx| cx.notify()).detach();
        let terminal = cx.new(TerminalSettings::new);
        cx.observe(&terminal, |_, _, cx| cx.notify()).detach();
        SettingsForm {
            section,
            desktop,
            terminal,
        }
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .w(rems(44.).to_pixels(window.rem_size()))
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

fn modes(simple: bool) -> Vec<Choice> {
    [(true, t!("app.mode.simple")), (false, t!("app.mode.pro"))]
        .into_iter()
        .map(|(value, label)| Choice {
            label: label.into(),
            selected: simple == value,
            apply: Box::new(move |settings| settings.simple = value),
        })
        .collect()
}

fn update_choices(current: Updates) -> Vec<Choice> {
    [
        (Updates::Download, t!("update.setting.download")),
        (Updates::Notify, t!("update.setting.notify")),
        (Updates::Off, t!("update.setting.off")),
    ]
    .into_iter()
    .map(|(value, label)| Choice {
        label: label.into(),
        selected: current == value,
        apply: Box::new(move |settings| settings.desktop.updates = value),
    })
    .collect()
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

fn scheme_choices(current: &Settings) -> Vec<Choice> {
    let chosen = Scheme::of(current).id;
    schemes::ALL
        .iter()
        .map(|scheme| Choice {
            label: scheme.name.into(),
            selected: scheme.id == chosen,
            apply: Box::new(|settings| settings.key_scheme = Some(scheme.id.into())),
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

fn small(id: &'static str, label: String) -> Button {
    Button::new(id).small().label(label)
}

impl SettingsForm {
    fn page(&self, current: &Settings, cx: &App) -> Page {
        let desktop = self.desktop.read(cx);
        match self.section {
            Section::General => Page {
                rows: vec![
                    row(
                        "setting-language",
                        t!("app.settings.language"),
                        t!("app.settings.language_hint"),
                        languages(current.language.as_deref()),
                        cx,
                    ),
                    row(
                        "setting-mode",
                        t!("app.settings.mode"),
                        t!("app.settings.mode_hint"),
                        modes(current.simple),
                        cx,
                    ),
                    row(
                        "setting-updates",
                        t!("update.title"),
                        t!("update.setting.hint"),
                        update_choices(current.desktop.updates),
                        cx,
                    ),
                ],
                buttons: vec![
                    small("check-updates", t!("update.check"))
                        .on_click(|_, window, cx| updates::open(window, cx))
                        .into_any_element(),
                ],
                note: None,
            },
            Section::Appearance => {
                let mut rows = vec![
                    row(
                        "setting-appearance",
                        t!("app.settings.appearance"),
                        t!("app.settings.appearance_hint"),
                        appearances(current.appearance),
                        cx,
                    ),
                    row(
                        "setting-light-theme",
                        t!("app.settings.light_theme"),
                        t!("app.settings.light_theme_hint"),
                        theme_choices(false, &current.light_theme, cx),
                        cx,
                    ),
                    row(
                        "setting-dark-theme",
                        t!("app.settings.dark_theme"),
                        t!("app.settings.dark_theme_hint"),
                        theme_choices(true, &current.dark_theme, cx),
                        cx,
                    ),
                ];
                rows.extend(desktop.appearance_rows(current, cx));
                Page {
                    rows,
                    note: Some(t!("app.settings.user_themes")),
                    ..Page::default()
                }
            }
            Section::Code => Page {
                rows: desktop.code_rows(current, cx),
                buttons: desktop.code_buttons(),
                note: None,
            },
            Section::Terminal => {
                let terminal = self.terminal.read(cx);
                Page {
                    rows: terminal.rows(current, cx),
                    buttons: terminal.buttons(),
                    note: None,
                }
            }
            Section::Keyboard => {
                let mut rows = vec![row(
                    "setting-key-scheme",
                    t!("app.scheme.title"),
                    t!("app.scheme.hint"),
                    scheme_choices(current),
                    cx,
                )];
                rows.extend(desktop.keyboard_rows(current, cx));
                if keymap::has_space_choice() {
                    rows.push(row(
                        "setting-space",
                        t!("app.space.title"),
                        t!("app.space.hint"),
                        space_choices(current.space),
                        cx,
                    ));
                }
                Page {
                    rows,
                    buttons: vec![
                        small("open-shortcuts", t!("app.command.shortcuts"))
                            .on_click(|_, window, cx| shortcuts::open(window, cx))
                            .into_any_element(),
                    ],
                    note: None,
                }
            }
            Section::Sync => Page {
                rows: vec![row(
                    "setting-auto-fetch",
                    t!("repo.auto_fetch.title"),
                    t!("repo.auto_fetch.hint"),
                    fetch_choices(current.auto_fetch_minutes),
                    cx,
                )],
                buttons: vec![
                    small("open-connections", t!("hosting.connections"))
                        .on_click(|_, window, cx| {
                            connections::open(connections::Section::Accounts, window, cx)
                        })
                        .into_any_element(),
                ],
                note: None,
            },
            Section::Ai => {
                let mut buttons = Vec::new();
                if ai::is_ready(&current.ai) {
                    buttons.push(
                        small("configure-ai", t!("app.ai.configure"))
                            .on_click(|_, window, cx| configure_ai(window, cx))
                            .into_any_element(),
                    );
                }
                Page {
                    rows: vec![row(
                        "setting-ai",
                        t!("app.ai.title"),
                        t!("app.ai.hint"),
                        ai_choices(current),
                        cx,
                    )],
                    buttons,
                    note: None,
                }
            }
            Section::Tools => Page {
                rows: desktop.tool_rows(current, cx),
                buttons: desktop.tool_buttons(),
                note: None,
            },
        }
    }

    fn render_entry(&self, section: Section, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let selected = self.section == section;
        let title = SharedString::from(section.title());
        h_flex()
            .id(section.id())
            .test_support()
            .role(gpui_kit::Role::Tab)
            .aria_label(title.clone())
            .aria_selected(selected)
            .h(rems(1.87))
            .w_full()
            .px_3()
            .rounded(theme.radius)
            .text_sm()
            .when(selected, |this| {
                this.bg(theme.accent)
                    .text_color(theme.accent_foreground)
                    .font_medium()
            })
            .when(!selected, |this| {
                this.hover(|this| this.bg(theme.accent.opacity(0.6)))
            })
            .child(div().flex_1().min_w_0().truncate().child(title))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.section = section;
                cx.notify();
            }))
            .into_any_element()
    }
}

impl Render for SettingsForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = settings(cx).clone();
        let page = self.page(&current, cx);
        // The same for every section, so the dialog does not jump when another one is chosen
        let height = (window.viewport_size().height * 0.7).min(rems(28.).to_pixels(window.rem_size()));
        let entries: Vec<AnyElement> = Section::ALL
            .into_iter()
            .map(|section| self.render_entry(section, cx))
            .collect();
        h_flex()
            .id("settings")
            .test_support()
            .items_start()
            .gap_4()
            .child(
                v_flex()
                    .id("settings-sections")
                    .role(gpui_kit::Role::TabList)
                    .aria_label(t!("app.settings.sections"))
                    .flex_none()
                    .w(rems(11.))
                    .gap_0p5()
                    .children(entries),
            )
            .child(
                div().flex_1().min_w_0().child(
                    // More than fits on a small screen
                    div().h(height).overflow_y_scrollbar().child(
                        // Clear of the scroll bar, which lies over the content
                        v_flex()
                            .pr_3()
                            .children(page.rows)
                            .when(!page.buttons.is_empty(), |this| {
                                this.child(
                                    h_flex()
                                        .pt_3()
                                        .gap_2()
                                        .flex_wrap()
                                        .justify_end()
                                        .children(page.buttons),
                                )
                            })
                            .when_some(page.note, |this, note| {
                                this.child(
                                    div()
                                        .pt_3()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(note),
                                )
                            }),
                    ),
                ),
            )
    }
}
