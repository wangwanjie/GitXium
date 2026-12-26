//! What can be chosen from what is installed: fonts, themes for code, and the programs other than Git.

use std::rc::Rc;

use gitxium_core::tools::{Tool, ToolKind, discover};
use gitxium_i18n::t;
use gpui_kit::{App, AppContext as _, Context, Window};

use super::{
    super::command_form::{self, Spec, Values},
    parts::{Choice, Other, Row, select_or},
};
use crate::{
    commands::{program_label, tool_name},
    dialogs::{Field, Prompt, prompt},
    settings::{Settings, settings, update_settings},
    themes,
};

pub const KINDS: [ToolKind; 3] = [ToolKind::Terminal, ToolKind::Editor, ToolKind::Diff];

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

/// Fonts for code that were given symbols for prompts. Those called "Propo" have characters of different widths.
fn is_patched(name: &str) -> bool {
    let symbols = ["Nerd Font", "Powerline"].iter().any(|word| name.contains(word));
    let short = [" NF", " NFM"].iter().any(|end| name.ends_with(end));
    (symbols || short) && !name.contains("Propo") && !name.contains("Symbols")
}

/// Fonts for text, of which the systems and people's own collections usually have some.
const TEXT_FONTS: [&str; 18] = [
    "Cantarell",
    "Helvetica Neue",
    "Hiragino Sans",
    "Hiragino Sans GB",
    "Inter",
    "LXGW WenKai",
    "Microsoft JhengHei",
    "Microsoft YaHei",
    "MiSans",
    "Noto Sans",
    "Noto Sans CJK SC",
    "PingFang SC",
    "PingFang TC",
    "Sarasa UI SC",
    "Segoe UI",
    "Source Han Sans SC",
    "Ubuntu",
    "Yu Gothic UI",
];

pub struct Installed {
    /// Installed programs in the order of `KINDS`, once they are known.
    tools: [Vec<Tool>; 3],
    code_fonts: Vec<String>,
    text_fonts: Vec<String>,
}

impl Installed {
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
        let known = |fonts: &[&str]| -> Vec<String> {
            let is_installed = |font: &&&str| installed.iter().any(|name| name == **font);
            let fonts = fonts.iter().filter(is_installed);
            fonts.map(|font| (*font).to_owned()).collect()
        };
        let mut code_fonts = known(&CODE_FONTS);
        code_fonts.extend(installed.iter().filter(|name| is_patched(name)).cloned());
        code_fonts.sort_unstable();
        Self {
            tools: Default::default(),
            code_fonts,
            text_fonts: known(&TEXT_FONTS),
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

impl Installed {
    pub fn tool(&self, kind: ToolKind, current: &Settings) -> Row {
        let (id, hint) = match kind {
            ToolKind::Terminal => ("setting-terminal", t!("desktop.settings.terminal_hint")),
            ToolKind::Editor => ("setting-editor", t!("desktop.settings.editor_hint")),
            ToolKind::Diff => ("setting-diff", t!("desktop.settings.diff_hint")),
        };
        let other = Other {
            label: t!("app.settings.other"),
            open: Rc::new(move |window, cx| enter_tool(kind, window, cx)),
        };
        select_or(
            id,
            tool_name(kind),
            hint,
            self.tool_choices(kind, current),
            Some(other),
        )
    }

    pub fn code_font(&self, current: &Settings) -> Row {
        select_or(
            "setting-code-font",
            t!("desktop.settings.code_font"),
            t!("desktop.settings.code_font_hint"),
            fonts(
                &self.code_fonts,
                current.desktop.code_font.as_deref(),
                |settings, font| settings.desktop.code_font = font,
            ),
            Some(other_font(|settings| &mut settings.desktop.code_font)),
        )
    }

    pub fn terminal_font(&self, current: &Settings) -> Row {
        select_or(
            "setting-terminal-font",
            t!("desktop.terminal.setting.font"),
            t!("desktop.terminal.setting.font_hint"),
            fonts(
                &self.code_fonts,
                current.desktop.terminal.font.as_deref(),
                |settings, font| settings.desktop.terminal.font = font,
            ),
            Some(other_font(|settings| &mut settings.desktop.terminal.font)),
        )
    }

    pub fn text_font(&self, current: &Settings) -> Row {
        select_or(
            "setting-text-font",
            t!("desktop.settings.text_font"),
            t!("desktop.settings.text_font_hint"),
            fonts(
                &self.text_fonts,
                current.desktop.text_font.as_deref(),
                |settings, font| settings.desktop.text_font = font,
            ),
            Some(other_font(|settings| &mut settings.desktop.text_font)),
        )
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

pub fn sizes(current: Option<f32>, offered: &[f32], apply: fn(&mut Settings, Option<f32>)) -> Vec<Choice> {
    let standard = Choice::new(
        t!("desktop.settings.standard"),
        current.is_none(),
        move |settings| apply(settings, None),
    );
    // One from an edited file is shown as well
    let other = current.filter(|size| !offered.contains(size));
    let sizes = offered.iter().copied().chain(other).map(|size| {
        Choice::new(size.to_string(), current == Some(size), move |settings| {
            apply(settings, Some(size));
        })
    });
    std::iter::once(standard).chain(sizes).collect()
}

pub fn code_themes(dark: bool, current: &Settings, cx: &App) -> Vec<Choice> {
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
    let same = Choice::new(
        t!("desktop.settings.same_theme"),
        chosen.is_none(),
        move |settings| {
            apply(settings, None);
        },
    );
    let themes = themes::choices(cx)
        .into_iter()
        .filter(|theme| theme.dark == dark)
        .map(|theme| {
            let selected = chosen.as_deref() == Some(&*theme.name);
            Choice::new(theme.label, selected, move |settings| {
                apply(settings, Some(theme.name.to_string()));
            })
        });
    std::iter::once(same).chain(themes).collect()
}

fn fonts(offered: &[String], current: Option<&str>, apply: fn(&mut Settings, Option<String>)) -> Vec<Choice> {
    let standard = Choice::new(
        t!("desktop.settings.standard"),
        current.is_none(),
        move |settings| apply(settings, None),
    );
    let other = current.filter(|font| !offered.iter().any(|known| known == font));
    let fonts = offered.iter().map(String::as_str).chain(other).map(|font| {
        let name = font.to_owned();
        Choice::new(name.clone(), current == Some(font), move |settings| {
            apply(settings, Some(name.clone()));
        })
    });
    std::iter::once(standard).chain(fonts).collect()
}

/// The entry that asks for a font by its name. `place` is where the settings keep it.
fn other_font(place: fn(&mut Settings) -> &mut Option<String>) -> Other {
    let open = move |window: &mut Window, cx: &mut App| {
        let current = place(&mut settings(cx).clone()).clone();
        let spec = Prompt {
            title: t!("desktop.settings.font_name"),
            note: Some(t!("desktop.settings.font_note")),
            fields: vec![Field::new(t!("desktop.settings.font_name")).value(current.unwrap_or_default())],
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        };
        prompt(spec, window, cx, move |answers, _, cx| {
            let font = answers.text(0).to_owned();
            update_settings(cx, |settings| *place(settings) = Some(font));
        });
    };
    Other {
        label: t!("app.settings.other"),
        open: Rc::new(open),
    }
}
