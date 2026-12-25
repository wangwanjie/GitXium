//! Rows of the settings for fonts, code colors, motion, other programs and custom actions. The dialog decides which
//! section shows them.

use gitxium_core::tools::{Tool, ToolKind, discover};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement as _, Window,
    component::{Sizable as _, button::Button},
};

use super::{
    command_form::{self, Spec, Values},
    settings_dialog::{Choice, row},
};
use crate::{
    actions::{perform, registry},
    commands::{program_label, tool_name},
    desktop::Motion,
    dialogs::{Field, Prompt, prompt},
    settings::{Settings, settings, update_settings},
    themes,
};

const KINDS: [ToolKind; 3] = [ToolKind::Terminal, ToolKind::Editor, ToolKind::Diff];

/// Fonts made for code that people use; only installed ones are offered, and any other can be entered.
const CODE_FONTS: [&str; 20] = [
    "Cascadia Code",
    "Cascadia Mono",
    "Consolas",
    "DejaVu Sans Mono",
    "Fira Code",
    "Fira Mono",
    "Hack",
    "IBM Plex Mono",
    "Iosevka",
    "JetBrains Mono",
    "Liberation Mono",
    "Maple Mono",
    "Menlo",
    "Monaco",
    "Noto Sans Mono",
    "Noto Sans Mono CJK SC",
    "Roboto Mono",
    "Sarasa Mono SC",
    "SF Mono",
    "Source Code Pro",
];

pub struct DesktopSettings {
    /// Installed programs in the order of `KINDS`, once they are known.
    tools: [Vec<Tool>; 3],
    fonts: Vec<&'static str>,
}

impl DesktopSettings {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Looking for programs reads many folders
        let found = cx.background_spawn(async { KINDS.map(discover) });
        cx.spawn(async move |this, cx| {
            let tools = found.await;
            let _ = this.update(cx, |this, cx| {
                this.tools = tools;
                cx.notify();
            });
        })
        .detach();
        let installed = cx.text_system().all_font_names();
        Self {
            tools: Default::default(),
            fonts: CODE_FONTS
                .into_iter()
                .filter(|font| installed.iter().any(|name| name == font))
                .collect(),
        }
    }

    fn tool_choices(&self, kind: ToolKind, current: &Settings) -> Vec<Choice> {
        let ix = KINDS.iter().position(|known| *known == kind).unwrap_or(0);
        let found = &self.tools[ix];
        let chosen = current.desktop.tools.chosen(kind);
        let automatic = match found.first() {
            // Nothing else is needed for comparing and merging
            _ if kind == ToolKind::Diff => t!("merging.built_in"),
            Some(first) => t!("desktop.settings.automatic_tool", name = first.name),
            None => t!("desktop.settings.no_tool"),
        };
        let mut choices = vec![Choice {
            label: automatic.into(),
            selected: chosen.is_none(),
            apply: Box::new(move |settings| settings.desktop.tools.choose(kind, None)),
        }];
        let own = chosen.filter(|chosen| !found.contains(chosen));
        choices.extend(found.iter().chain(own).map(|tool| {
            let picked = tool.clone();
            Choice {
                label: program_label(tool).into(),
                selected: chosen == Some(tool),
                apply: Box::new(move |settings| {
                    settings.desktop.tools.choose(kind, Some(picked.clone()));
                }),
            }
        }));
        choices
    }
}

/// Asks for a program that was not found.
fn enter_tool(kind: ToolKind, window: &mut Window, cx: &mut App) {
    let current = settings(cx).desktop.tools.chosen(kind).cloned();
    let tool = current.unwrap_or_else(|| Tool {
        args: kind
            .variables()
            .iter()
            .map(|name| format!("{{{name}}}"))
            .collect(),
        ..Tool::default()
    });
    let spec = Spec {
        title: tool_name(kind),
        values: Values {
            name: tool.name,
            program: tool.program,
            args: tool.args,
            ..Values::default()
        },
        places: vec![(String::new(), kind.variables())],
        toggles: Vec::new(),
        key_of: None,
    };
    command_form::open(spec, window, cx, move |values, _, cx| {
        let tool = Tool {
            name: values.name,
            program: values.program,
            args: values.args,
        };
        tool.check(kind)?;
        update_settings(cx, |settings| settings.desktop.tools.choose(kind, Some(tool)));
        Ok(())
    });
}

pub(super) fn sizes(
    current: Option<f32>,
    offered: &[f32],
    apply: fn(&mut Settings, Option<f32>),
) -> Vec<Choice> {
    let standard = Choice {
        label: t!("desktop.settings.standard").into(),
        selected: current.is_none(),
        apply: Box::new(move |settings| apply(settings, None)),
    };
    // One from an edited file is shown as well
    let other = current.filter(|size| !offered.contains(size));
    let sizes = offered.iter().copied().chain(other).map(|size| Choice {
        label: size.to_string().into(),
        selected: current == Some(size),
        apply: Box::new(move |settings| apply(settings, Some(size))),
    });
    std::iter::once(standard).chain(sizes).collect()
}

fn code_themes(dark: bool, current: &Settings, cx: &App) -> Vec<Choice> {
    let chosen = if dark {
        &current.desktop.dark_code
    } else {
        &current.desktop.light_code
    };
    let apply = move |settings: &mut Settings, name: Option<String>| {
        if dark {
            settings.desktop.dark_code = name;
        } else {
            settings.desktop.light_code = name;
        }
    };
    let same = Choice {
        label: t!("desktop.settings.same_theme").into(),
        selected: chosen.is_none(),
        apply: Box::new(move |settings| apply(settings, None)),
    };
    let themes = themes::choices(cx)
        .into_iter()
        .filter(|theme| theme.dark == dark)
        .map(|theme| Choice {
            selected: chosen.as_deref() == Some(&*theme.name),
            label: theme.label,
            apply: Box::new(move |settings| apply(settings, Some(theme.name.to_string()))),
        });
    std::iter::once(same).chain(themes).collect()
}

fn motions(current: Motion) -> Vec<Choice> {
    [
        (Motion::System, t!("app.settings.system")),
        (Motion::Reduced, t!("desktop.settings.motion_reduced")),
        (Motion::Full, t!("desktop.settings.motion_full")),
    ]
    .into_iter()
    .map(|(value, label)| Choice {
        label: label.into(),
        selected: current == value,
        apply: Box::new(move |settings| settings.desktop.motion = value),
    })
    .collect()
}

pub(super) fn switch(on: bool, apply: fn(&mut Settings, bool)) -> Vec<Choice> {
    [
        (true, t!("desktop.settings.on")),
        (false, t!("desktop.settings.off")),
    ]
    .into_iter()
    .map(|(value, label)| Choice {
        label: label.into(),
        selected: on == value,
        apply: Box::new(move |settings| apply(settings, value)),
    })
    .collect()
}

fn fonts(offered: &[&'static str], current: Option<&str>) -> Vec<Choice> {
    let mut choices = vec![Choice {
        label: t!("desktop.settings.standard").into(),
        selected: current.is_none(),
        apply: Box::new(|settings| settings.desktop.code_font = None),
    }];
    let other = current.filter(|font| !offered.contains(font));
    choices.extend(offered.iter().copied().chain(other).map(|font| {
        let name = font.to_owned();
        Choice {
            label: font.to_owned().into(),
            selected: current == Some(font),
            apply: Box::new(move |settings| settings.desktop.code_font = Some(name.clone())),
        }
    }));
    choices
}

fn enter_font(window: &mut Window, cx: &mut App) {
    let current = settings(cx).desktop.code_font.clone();
    let spec = Prompt {
        title: t!("desktop.settings.code_font"),
        note: Some(t!("desktop.settings.font_note")),
        fields: vec![Field::new(t!("desktop.settings.font_name")).value(current.unwrap_or_default())],
        toggles: Vec::new(),
        submit: t!("app.common.save"),
    };
    prompt(spec, window, cx, |answers, _, cx| {
        let font = answers.text(0).to_owned();
        update_settings(cx, |settings| settings.desktop.code_font = Some(font));
    });
}

fn small(id: &'static str, label: String) -> Button {
    Button::new(id).small().label(label)
}

impl DesktopSettings {
    /// Size of the interface and how much of it moves.
    pub fn appearance_rows(&self, current: &Settings, cx: &App) -> Vec<AnyElement> {
        let desktop = &current.desktop;
        vec![
            row(
                "setting-text-size",
                t!("desktop.settings.text_size"),
                t!("desktop.settings.text_size_hint"),
                sizes(
                    desktop.text_size,
                    &[13., 14., 15., 17., 18., 20.],
                    |settings, size| {
                        settings.desktop.text_size = size;
                    },
                ),
                cx,
            ),
            row(
                "setting-motion",
                t!("desktop.settings.motion"),
                t!("desktop.settings.motion_hint"),
                motions(desktop.motion),
                cx,
            ),
        ]
    }

    /// Font, size and colors of code, changes and the terminal.
    pub fn code_rows(&self, current: &Settings, cx: &App) -> Vec<AnyElement> {
        let desktop = &current.desktop;
        vec![
            row(
                "setting-code-font",
                t!("desktop.settings.code_font"),
                t!("desktop.settings.code_font_hint"),
                fonts(&self.fonts, desktop.code_font.as_deref()),
                cx,
            ),
            row(
                "setting-code-size",
                t!("desktop.settings.code_size"),
                t!("desktop.settings.code_size_hint"),
                sizes(
                    desktop.code_size,
                    &[11., 12., 14., 15., 16., 18.],
                    |settings, size| {
                        settings.desktop.code_size = size;
                    },
                ),
                cx,
            ),
            row(
                "setting-light-code",
                t!("desktop.settings.light_code"),
                t!("desktop.settings.code_theme_hint"),
                code_themes(false, current, cx),
                cx,
            ),
            row(
                "setting-dark-code",
                t!("desktop.settings.dark_code"),
                t!("desktop.settings.code_theme_hint"),
                code_themes(true, current, cx),
                cx,
            ),
        ]
    }

    pub fn code_buttons(&self) -> Vec<AnyElement> {
        vec![
            small("enter-font", t!("desktop.settings.other_font"))
                .on_click(|_, window, cx| enter_font(window, cx))
                .into_any_element(),
        ]
    }

    pub fn keyboard_rows(&self, current: &Settings, cx: &App) -> Vec<AnyElement> {
        vec![row(
            "setting-double-shift",
            t!("desktop.settings.double_shift"),
            t!("desktop.settings.double_shift_hint"),
            switch(current.desktop.double_shift, |settings, on| {
                settings.desktop.double_shift = on
            }),
            cx,
        )]
    }

    /// The terminal, editor and comparing program that commands open.
    pub fn tool_rows(&self, current: &Settings, cx: &App) -> Vec<AnyElement> {
        KINDS
            .into_iter()
            .map(|kind| {
                let (id, hint) = match kind {
                    ToolKind::Terminal => ("setting-terminal", t!("desktop.settings.terminal_hint")),
                    ToolKind::Editor => ("setting-editor", t!("desktop.settings.editor_hint")),
                    ToolKind::Diff => ("setting-diff", t!("desktop.settings.diff_hint")),
                };
                row(id, tool_name(kind), hint, self.tool_choices(kind, current), cx)
            })
            .collect()
    }

    pub fn tool_buttons(&self) -> Vec<AnyElement> {
        let own = KINDS.map(|kind| {
            let (id, label) = match kind {
                ToolKind::Terminal => ("enter-terminal", t!("desktop.settings.own_terminal")),
                ToolKind::Editor => ("enter-editor", t!("desktop.settings.own_editor")),
                ToolKind::Diff => ("enter-diff", t!("desktop.settings.own_diff")),
            };
            small(id, label)
                .on_click(move |_, window, cx| enter_tool(kind, window, cx))
                .into_any_element()
        });
        let actions = small("open-actions", t!("desktop.custom.title"))
            .on_click(|_, window, cx| perform(&registry::EDIT_ACTIONS, None, window, cx))
            .into_any_element();
        let setup = small("set-up-merge-tool", registry::MERGE_TOOL_SETUP.label())
            .on_click(|_, window, cx| perform(&registry::MERGE_TOOL_SETUP, None, window, cx))
            .into_any_element();
        own.into_iter().chain([setup, actions]).collect()
    }
}
