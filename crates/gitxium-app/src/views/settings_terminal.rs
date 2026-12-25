//! Rows of the settings for the built-in terminal.

use gitxium_i18n::t;
use gitxium_terminal::shells;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement as _, Window,
    component::{Sizable as _, button::Button},
};

use super::{
    settings_desktop::{sizes, switch},
    settings_dialog::{Choice, row},
};
use crate::{
    desktop::{CursorLook, Terminal},
    dialogs::{Field, Prompt, prompt},
    settings::{Settings, settings, update_settings},
};

const HISTORIES: [usize; 5] = [1_000, 5_000, 10_000, 50_000, 100_000];

pub struct TerminalSettings {
    /// Installed shells, once they are known.
    shells: Vec<String>,
}

fn choice(label: String, selected: bool, apply: impl Fn(&mut Terminal) + 'static) -> Choice {
    Choice {
        label: label.into(),
        selected,
        apply: Box::new(move |settings| apply(&mut settings.desktop.terminal)),
    }
}

fn histories(current: usize) -> Vec<Choice> {
    // One from an edited file is shown as well
    let other = Some(current).filter(|lines| !HISTORIES.contains(lines));
    HISTORIES
        .into_iter()
        .chain(other)
        .map(|lines| {
            let label = t!("desktop.terminal.setting.lines", count = lines);
            choice(label, current == lines, move |terminal| terminal.history = lines)
        })
        .collect()
}

fn cursors(current: CursorLook) -> Vec<Choice> {
    [
        (CursorLook::Block, t!("desktop.terminal.setting.block")),
        (CursorLook::Bar, t!("desktop.terminal.setting.bar")),
        (CursorLook::Underline, t!("desktop.terminal.setting.underline")),
    ]
    .into_iter()
    .map(|(look, label)| choice(label, current == look, move |terminal| terminal.cursor = look))
    .collect()
}

/// Asks for a shell that was not found.
fn enter_shell(window: &mut Window, cx: &mut App) {
    let current = settings(cx).desktop.terminal.shell.clone();
    let spec = Prompt {
        title: t!("desktop.terminal.setting.shell"),
        note: Some(t!("desktop.terminal.setting.shell_note")),
        fields: vec![
            Field::new(t!("desktop.terminal.setting.shell_path"))
                .value(current.unwrap_or_default())
                .optional(),
        ],
        toggles: Vec::new(),
        submit: t!("app.common.save"),
    };
    prompt(spec, window, cx, |answers, _, cx| {
        let shell = answers.optional(0).map(str::to_owned);
        update_settings(cx, |settings| settings.desktop.terminal.shell = shell);
    });
}

impl TerminalSettings {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let found = cx.background_spawn(async { shells() });
        cx.spawn(async move |this, cx| {
            let shells = found.await;
            let _ = this.update(cx, |this, cx| {
                this.shells = shells;
                cx.notify();
            });
        })
        .detach();
        Self { shells: Vec::new() }
    }

    fn shell_choices(&self, current: Option<&String>) -> Vec<Choice> {
        let usual = choice(t!("desktop.settings.standard"), current.is_none(), |terminal| {
            terminal.shell = None;
        });
        let own = current.filter(|shell| !self.shells.contains(shell));
        let others = self.shells.iter().chain(own).map(|shell| {
            let picked = shell.clone();
            choice(shell.clone(), current == Some(shell), move |terminal| {
                terminal.shell = Some(picked.clone());
            })
        });
        std::iter::once(usual).chain(others).collect()
    }

    pub fn rows(&self, current: &Settings, cx: &App) -> Vec<AnyElement> {
        let terminal = &current.desktop.terminal;
        vec![
            row(
                "setting-terminal-shell",
                t!("desktop.terminal.setting.shell"),
                t!("desktop.terminal.setting.shell_hint"),
                self.shell_choices(terminal.shell.as_ref()),
                cx,
            ),
            row(
                "setting-terminal-size",
                t!("desktop.terminal.setting.text_size"),
                t!("desktop.terminal.setting.text_size_hint"),
                sizes(
                    terminal.text_size,
                    &[11., 12., 13., 14., 15., 16., 18., 20.],
                    |settings, size| settings.desktop.terminal.text_size = size,
                ),
                cx,
            ),
            row(
                "setting-terminal-cursor",
                t!("desktop.terminal.setting.cursor"),
                t!("desktop.terminal.setting.cursor_hint"),
                cursors(terminal.cursor),
                cx,
            ),
            row(
                "setting-terminal-history",
                t!("desktop.terminal.setting.history"),
                t!("desktop.terminal.setting.history_hint"),
                histories(terminal.history),
                cx,
            ),
            row(
                "setting-terminal-paste",
                t!("desktop.terminal.setting.paste"),
                t!("desktop.terminal.setting.paste_hint"),
                switch(terminal.ask_before_paste, |settings, on| {
                    settings.desktop.terminal.ask_before_paste = on;
                }),
                cx,
            ),
            row(
                "setting-terminal-copy",
                t!("desktop.terminal.setting.copy"),
                t!("desktop.terminal.setting.copy_hint"),
                switch(terminal.may_copy, |settings, on| {
                    settings.desktop.terminal.may_copy = on;
                }),
                cx,
            ),
        ]
    }

    pub fn buttons(&self) -> Vec<AnyElement> {
        vec![
            Button::new("enter-shell")
                .small()
                .label(t!("desktop.terminal.setting.other_shell"))
                .on_click(|_, window, cx| enter_shell(window, cx))
                .into_any_element(),
        ]
    }
}
