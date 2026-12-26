//! The page for the built-in terminal.

use std::rc::Rc;

use gitxium_i18n::t;
use gitxium_terminal::shells;
use gpui_kit::{App, AppContext as _, Context, Window};

use super::{
    pages::{choices, numbers},
    parts::{Choice, Group, Other, segments, select, select_or, switch},
    programs::{Installed, sizes},
};
use crate::{
    desktop::CursorLook,
    dialogs::{Field, Prompt, prompt},
    settings::{Settings, settings, update_settings},
};

/// Installed shells, once they are known.
pub struct Shells(Vec<String>);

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

impl Shells {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let found = cx.background_spawn(async { shells() });
        cx.spawn(async move |this, cx| {
            let shells = found.await;
            let _ = this.update(cx, |this, cx| {
                this.0 = shells;
                cx.notify();
            });
        })
        .detach();
        Self(Vec::new())
    }

    fn choices(&self, current: Option<&String>) -> Vec<Choice> {
        let usual = Choice::new(t!("desktop.settings.standard"), current.is_none(), |settings| {
            settings.desktop.terminal.shell = None;
        });
        let own = current.filter(|shell| !self.0.contains(shell));
        let others = self.0.iter().chain(own).map(|shell| {
            let picked = shell.clone();
            Choice::new(shell.clone(), current == Some(shell), move |settings| {
                settings.desktop.terminal.shell = Some(picked.clone());
            })
        });
        std::iter::once(usual).chain(others).collect()
    }
}

pub fn terminal(shells: &Shells, installed: &Installed, current: &Settings, cx: &App) -> Vec<Group> {
    let terminal = &current.desktop.terminal;
    let other = Other {
        label: t!("desktop.terminal.setting.other_shell"),
        open: Rc::new(enter_shell),
    };
    let look = vec![
        installed.terminal_font(current),
        select(
            "setting-terminal-size",
            t!("desktop.terminal.setting.text_size"),
            t!("desktop.terminal.setting.text_size_hint"),
            sizes(
                terminal.text_size,
                &[11., 12., 13., 14., 15., 16., 18., 20.],
                |settings, size| settings.desktop.terminal.text_size = size,
            ),
        ),
        segments(
            "setting-terminal-cursor",
            t!("desktop.terminal.setting.cursor"),
            t!("desktop.terminal.setting.cursor_hint"),
            choices(
                terminal.cursor,
                [
                    (CursorLook::Block, t!("desktop.terminal.setting.block")),
                    (CursorLook::Bar, t!("desktop.terminal.setting.bar")),
                    (CursorLook::Underline, t!("desktop.terminal.setting.underline")),
                ],
                |settings, cursor| settings.desktop.terminal.cursor = cursor,
            ),
            cx,
        ),
    ];
    let sessions = vec![
        select_or(
            "setting-terminal-shell",
            t!("desktop.terminal.setting.shell"),
            t!("desktop.terminal.setting.shell_hint"),
            shells.choices(terminal.shell.as_ref()),
            Some(other),
        ),
        select(
            "setting-terminal-history",
            t!("desktop.terminal.setting.history"),
            t!("desktop.terminal.setting.history_hint"),
            numbers(
                terminal.history,
                &[1_000, 5_000, 10_000, 50_000, 100_000],
                |lines| t!("desktop.terminal.setting.lines", count = lines),
                |settings, lines| settings.desktop.terminal.history = lines,
            ),
        ),
    ];
    let clipboard = vec![
        switch(
            "setting-terminal-paste",
            t!("desktop.terminal.setting.paste"),
            t!("desktop.terminal.setting.paste_hint"),
            terminal.ask_before_paste,
            |settings, on| settings.desktop.terminal.ask_before_paste = on,
        ),
        switch(
            "setting-terminal-copy",
            t!("desktop.terminal.setting.copy"),
            t!("desktop.terminal.setting.copy_hint"),
            terminal.may_copy,
            |settings, on| settings.desktop.terminal.may_copy = on,
        ),
    ];
    vec![
        Group::new(t!("app.settings.group.terminal_look"), look),
        Group::new(t!("app.settings.group.terminal_sessions"), sessions),
        Group::new(t!("app.settings.group.clipboard"), clipboard),
    ]
}
