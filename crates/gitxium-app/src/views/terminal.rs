//! The terminal panel below a repository: its tabs, the screen of the one in front, keys, input method and mouse.

mod keyboard;
mod screen;

use std::rc::Rc;

use gitxium_i18n::t;
use gitxium_terminal::{Grab, MouseAction, Session, Spot};
use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, Context, Entity, ExternalPaths, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, Point, Render, ScrollEvent, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::Button,
        h_flex, input,
        menu::{ContextMenuExt as _, PopupMenuItem},
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::common;
use crate::{
    actions::{perform, registry},
    icons::IconName,
    terminal::{Life, Terminals, request_close},
};

/// Key context of the screen, where every key belongs to the shell unless it is one of the application's own.
pub const TERMINAL_CONTEXT: &str = "GitXiumTerminal";

pub struct TerminalPanel {
    pub(super) state: Entity<Terminals>,
    focus: FocusHandle,
    /// Text an input method is still working on.
    composing: Option<String>,
    /// The screen as last painted, for finding cells under the mouse.
    area: Bounds<Pixels>,
    cell: Size<Pixels>,
    /// Where the input method shows its candidates.
    cursor: Bounds<Pixels>,
    drag: Drag,
    /// Parts of a line a smooth wheel has moved.
    wheel: f32,
    _subscriptions: [Subscription; 3],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    None,
    Selecting,
    /// The program in the terminal asked for the mouse and got the press.
    Reported(u8),
}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalPanel {
    pub fn new(state: Entity<Terminals>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let lost = cx.on_blur(&focus, window, |this, _, cx| {
            this.composing = None;
            cx.notify();
        });
        let subscriptions = [
            cx.observe(&state, |_, _, cx| cx.notify()),
            lost,
            keyboard::intercept(cx),
        ];
        Self {
            state,
            focus,
            composing: None,
            area: Bounds::default(),
            cell: Size::default(),
            cursor: Bounds::default(),
            drag: Drag::None,
            wheel: 0.,
            _subscriptions: subscriptions,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// The shell that keys go to. An ended one only shows what it said last.
    fn session(&self, cx: &App) -> Option<Rc<Session>> {
        self.state.read(cx).active()?.session().cloned()
    }

    // ---- Clipboard ----

    fn copy(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = self.session(cx).and_then(|session| session.selected_text()) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn paste(&mut self, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if let (Some(session), Some(text)) = (self.session(cx), text) {
            session.type_in(gitxium_terminal::paste(&text, session.mode()));
            cx.notify();
        }
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session(cx) {
            session.select_all();
            cx.notify();
        }
    }

    /// Dropped files are named on the command line instead of being opened.
    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        if let Some(session) = self.session(cx) {
            let names: Vec<String> = paths
                .paths()
                .iter()
                .map(|path| quote(&path.display().to_string(), cfg!(windows)))
                .collect();
            let text = format!("{} ", names.join(" "));
            session.type_in(gitxium_terminal::paste(&text, session.mode()));
            self.focus(window, cx);
        }
    }

    // ---- Mouse ----

    fn spot(&self, position: Point<Pixels>) -> Spot {
        let place = position - self.area.origin;
        let column = (place.x / self.cell.width.max(px(1.))).max(0.);
        let row = (place.y / self.cell.height.max(px(1.))).max(0.);
        Spot {
            column: column as usize,
            row: row as usize,
            right_half: column.fract() >= 0.5,
        }
    }

    /// Hands the mouse to a program that asked for it. With Shift it always selects text.
    fn report(
        &self,
        session: &Session,
        action: MouseAction,
        position: Point<Pixels>,
        modifiers: Modifiers,
    ) -> bool {
        if modifiers.shift {
            return false;
        }
        let spot = self.spot(position);
        let key = keyboard::key("", modifiers);
        let report = gitxium_terminal::mouse(action, spot.column, spot.row, key, session.mode());
        match report {
            Some(bytes) => {
                session.write(bytes);
                true
            }
            None => false,
        }
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        let Some(session) = self.session(cx) else {
            return;
        };
        let button = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            _ => return,
        };
        if self.report(
            &session,
            MouseAction::Press(button),
            event.position,
            event.modifiers,
        ) {
            self.drag = Drag::Reported(button);
            return;
        }
        if button != 0 {
            return;
        }
        let spot = self.spot(event.position);
        if event.modifiers.shift && session.selected_text().is_some() {
            session.extend_selection(spot);
        } else {
            let grab = match event.click_count {
                2 => Grab::Words,
                count if count > 2 => Grab::Lines,
                _ => Grab::Characters,
            };
            session.select(spot, grab);
        }
        self.drag = Drag::Selecting;
        cx.notify();
    }

    fn drag(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else {
            return;
        };
        match self.drag {
            Drag::None => {}
            // The release happened outside the window
            _ if event.pressed_button.is_none() => self.drag = Drag::None,
            Drag::Reported(button) => {
                self.report(
                    &session,
                    MouseAction::Drag(button),
                    event.position,
                    event.modifiers,
                );
            }
            Drag::Selecting => {
                if event.position.y < self.area.top() {
                    session.scroll(1);
                } else if event.position.y > self.area.bottom() {
                    session.scroll(-1);
                }
                session.extend_selection(self.spot(event.position));
                cx.notify();
            }
        }
    }

    fn release(&mut self, event: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let (Drag::Reported(button), Some(session)) = (self.drag, self.session(cx)) {
            self.report(
                &session,
                MouseAction::Release(button),
                event.position,
                event.modifiers,
            );
        }
        self.drag = Drag::None;
    }

    fn turn_wheel(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let Some(session) = self.session(cx) else {
            return;
        };
        let height = self.cell.height.max(px(1.));
        self.wheel += event.delta.pixel_delta(height).y / height;
        let lines = self.wheel.trunc();
        self.wheel -= lines;
        let lines = lines as i32;
        if lines == 0 {
            return;
        }
        let action = if lines > 0 {
            MouseAction::WheelUp
        } else {
            MouseAction::WheelDown
        };
        let mut reported = false;
        for _ in 0..lines.unsigned_abs() {
            reported = self.report(&session, action, event.position, event.modifiers);
        }
        if reported {
            return;
        }
        let mode = session.mode();
        if mode.contains(gitxium_terminal::Mode::ALT_SCREEN) {
            // Pagers have no lines to scroll back to but understand the arrow keys
            let name = if lines > 0 { "up" } else { "down" };
            if let Some(key) = gitxium_terminal::encode(keyboard::key(name, Modifiers::default()), mode) {
                session.write(key.repeat(lines.unsigned_abs() as usize));
            }
            return;
        }
        session.scroll(lines);
        cx.notify();
    }

    // ---- Rendering ----

    fn render_tab(&self, id: u64, name: String, active: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let name: SharedString = name.into();
        let full = name.clone();
        h_flex()
            .id(("terminal-tab", id))
            .test_support()
            .role(gpui_kit::Role::Tab)
            .aria_label(name.clone())
            .aria_selected(active)
            .h_6()
            .max_w(rems(14.))
            .pl_2()
            .pr_1()
            .gap_1()
            .rounded(theme.radius)
            .text_xs()
            .map(|this| {
                if active {
                    this.bg(theme.tab_active).text_color(theme.tab_active_foreground)
                } else {
                    this.text_color(theme.muted_foreground)
                        .hover(|this| this.bg(theme.list_hover))
                }
            })
            .child(div().min_w_0().truncate().child(name))
            .child(
                common::icon_button("close-terminal", IconName::Close, t!("desktop.terminal.close"))
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        request_close(&this.state, id, window, cx);
                    })),
            )
            .tooltip(move |window, cx| Tooltip::new(full.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.state.update(cx, |state, cx| state.activate(id, cx));
                this.focus(window, cx);
            }))
            .into_any_element()
    }

    fn render_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let active = state.active().map(|tab| tab.id);
        let names: Vec<(u64, String)> = state.tabs().iter().map(|tab| (tab.id, tab.name())).collect();
        let tabs: Vec<AnyElement> = names
            .into_iter()
            .map(|(id, name)| self.render_tab(id, name, active == Some(id), cx))
            .collect();
        h_flex()
            .id("terminal-tabs")
            .role(gpui_kit::Role::TabList)
            .h_8()
            .flex_none()
            .px_2()
            .gap_1()
            .bg(cx.theme().tab_bar)
            .child(h_flex().min_w_0().gap_1().overflow_hidden().children(tabs))
            .child(
                common::icon_button("terminal-new", IconName::Plus, t!("desktop.terminal.new"))
                    .xsmall()
                    .on_click(|_, window, cx| perform(&registry::NEW_TERMINAL, None, window, cx)),
            )
            .child(div().flex_1())
            .child(
                common::icon_button(
                    "terminal-hide",
                    IconName::ChevronDown,
                    t!("desktop.terminal.hide"),
                )
                .xsmall()
                .on_click(|_, window, cx| perform(&registry::TOGGLE_TERMINAL, None, window, cx)),
            )
    }
}

impl TerminalPanel {
    /// Says how an unused shell ended, or why it did not start.
    fn render_end(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tab = self.state.read(cx).active()?;
        let id = tab.id;
        let text = match &tab.life {
            Life::Starting | Life::Running(_) => return None,
            Life::Ended(_, Some(code)) => t!("desktop.terminal.ended_code", code = code),
            Life::Ended(_, None) => t!("desktop.terminal.ended"),
            Life::Failed(reason) => t!("desktop.terminal.failed", reason = reason),
        };
        let bar = h_flex()
            .id("terminal-ended")
            .test_support()
            .aria_label(text.clone())
            .flex_none()
            .px_3()
            .py_1()
            .gap_3()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .border_t_1()
            .border_color(cx.theme().border)
            .child(div().flex_1().min_w_0().child(text))
            .child(
                Button::new("terminal-restart")
                    .xsmall()
                    .label(t!("desktop.terminal.restart"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.state.update(cx, |state, cx| state.restart(id, cx));
                        this.focus(window, cx);
                    })),
            );
        Some(bar.into_any_element())
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let owner = cx.entity().downgrade();
        let highlight = cx.theme().primary.opacity(0.08);
        let has_selection = self
            .session(cx)
            .is_some_and(|session| session.selected_text().is_some());
        v_flex()
            .id("terminal-panel")
            .test_support()
            .size_full()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .child(self.render_strip(cx))
            .child(
                div()
                    .id("terminal-screen")
                    .test_support()
                    .aria_label(t!("desktop.terminal.title"))
                    .key_context(TERMINAL_CONTEXT)
                    .track_focus(&self.focus)
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_1()
                    .cursor_text()
                    .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(highlight))
                    .on_drop(cx.listener(Self::drop_paths))
                    // The same commands as in text fields, so that the "Edit" menu works here too
                    .on_action(cx.listener(|this, _: &input::Copy, _, cx| this.copy(cx)))
                    .on_action(cx.listener(|this, _: &input::Paste, _, cx| this.paste(cx)))
                    .on_action(cx.listener(|this, _: &input::SelectAll, _, cx| this.select_all(cx)))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
                    .on_mouse_down(MouseButton::Middle, cx.listener(Self::press))
                    .on_mouse_move(cx.listener(Self::drag))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
                    .on_mouse_up(MouseButton::Middle, cx.listener(Self::release))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::release))
                    .on_scroll(cx.listener(Self::turn_wheel))
                    .child(screen::screen(cx.entity()))
                    .context_menu(move |menu, _, _| {
                        let entry = |label: String, run: fn(&mut Self, &mut Context<Self>)| {
                            let owner = owner.clone();
                            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    run(this, cx);
                                    this.focus(window, cx);
                                });
                            })
                        };
                        menu.item(entry(t!("app.menu.copy"), Self::copy).disabled(!has_selection))
                            .item(entry(t!("app.menu.paste"), Self::paste))
                            .item(entry(t!("app.menu.select_all"), Self::select_all))
                            .separator()
                            .item(entry(t!("desktop.terminal.clear"), |this, cx| {
                                if let Some(session) = this.session(cx) {
                                    session.clear();
                                    cx.notify();
                                }
                            }))
                    }),
            )
            .children(self.render_end(cx))
    }
}

/// A path as one word of a command line, for a POSIX shell or for PowerShell, which is the shell on Windows.
fn quote(path: &str, powershell: bool) -> String {
    let others = if powershell { r"\/._-:" } else { "/._-+:@%," };
    let safe = |c: char| c.is_alphanumeric() || others.contains(c);
    if path.chars().all(safe) {
        return path.to_owned();
    }
    if !powershell {
        return format!("'{}'", path.replace('\'', r"'\''"));
    }
    // PowerShell runs `$(…)` within double quotes. It takes typographic quotes for plain ones, and each of them
    // stands for itself when doubled
    let mut quoted = String::from("'");
    for c in path.chars() {
        quoted.push(c);
        if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
            quoted.push(c);
        }
    }
    quoted.push('\'');
    quoted
}

#[cfg(test)]
mod tests {
    use super::quote;

    #[test]
    fn dropped_paths_stay_one_word() {
        for (path, word) in [
            ("/a/b-c.txt", "/a/b-c.txt"),
            ("/a/中文.txt", "/a/中文.txt"),
            ("/a b/$(x)'s", r"'/a b/$(x)'\''s'"),
        ] {
            assert_eq!(quote(path, false), word);
        }
    }

    #[test]
    fn powershell_does_not_evaluate_dropped_paths() {
        for (path, word) in [
            (r"C:\a\b-c.txt", r"C:\a\b-c.txt"),
            (r"C:\a b\$(calc).txt", r"'C:\a b\$(calc).txt'"),
            (r"C:\it's", r"'C:\it''s'"),
            ("C:\\x\u{2019};calc", "'C:\\x\u{2019}\u{2019};calc'"),
            // An array and a variable would become something else
            (r"C:\a,b", r"'C:\a,b'"),
            (r"C:\@x", r"'C:\@x'"),
        ] {
            assert_eq!(quote(path, true), word);
        }
    }
}
