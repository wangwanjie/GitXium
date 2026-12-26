//! One screen with its shell: keys, input method, mouse, clipboard and links.

use std::rc::Rc;

use gitxium_i18n::t;
use gitxium_terminal::{Frame, Grab, MouseAction, Session, Spot};
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, ClipboardItem, Context, Entity, EventEmitter, ExternalPaths,
    FocusHandle, InteractiveElement as _, IntoElement, Modifiers, ModifiersChangedEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, Render, ScrollEvent,
    Size, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::Button,
        h_flex, input,
        menu::{ContextMenuExt as _, PopupMenuItem},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, relative,
};

use super::{TERMINAL_CONTEXT, keyboard, links::Hover, screen};
use crate::{
    actions::{registry, sure_item},
    dialogs::{Confirmation, confirm},
    fonts,
    settings::settings,
    terminal::{Life, Part, Terminals, request_close},
};

/// Lines of a paste that a question shows.
const SHOWN_LINES: usize = 6;
const SHOWN_WIDTH: usize = 80;

/// The keys for searching were pressed. The field belongs to all panes.
pub(super) struct FindRequested;

pub struct PaneView {
    pub(super) state: Entity<Terminals>,
    id: u64,
    pub(super) focus: FocusHandle,
    /// Text an input method is still working on.
    pub(super) composing: Option<String>,
    /// The screen as last painted, for finding cells under the mouse.
    pub(super) area: Bounds<Pixels>,
    pub(super) cell: Size<Pixels>,
    /// Where the input method shows its candidates.
    pub(super) cursor: Bounds<Pixels>,
    /// Painted again while a long history is fitted to another width.
    pub(super) last: Rc<Frame>,
    pub(super) hover: Option<Hover>,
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

impl EventEmitter<FindRequested> for PaneView {}

impl PaneView {
    pub fn new(state: Entity<Terminals>, id: u64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        fonts::add_symbols(cx);
        let focus = cx.focus_handle().tab_stop(true);
        let subscriptions = [
            cx.on_focus(&focus, window, |this, _, cx| {
                let id = this.id;
                this.state.update(cx, |state, cx| state.enter(id, cx));
                cx.notify();
            }),
            cx.on_blur(&focus, window, |this, _, cx| {
                this.composing = None;
                this.hover = None;
                cx.notify();
            }),
            keyboard::intercept(cx),
        ];
        Self {
            state,
            id,
            focus,
            composing: None,
            area: Bounds::default(),
            cell: Size::default(),
            cursor: Bounds::default(),
            last: Rc::default(),
            hover: None,
            drag: Drag::None,
            wheel: 0.,
            _subscriptions: subscriptions,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    /// The shell that keys go to. An ended one only shows what it said last.
    pub(super) fn session(&self, cx: &App) -> Option<Rc<Session>> {
        self.state.read(cx).pane(self.id)?.session().cloned()
    }

    /// The middle of a cell in the window.
    #[cfg(all(test, unix))]
    pub fn place_of(&self, row: usize, column: usize) -> Point<Pixels> {
        let (column, row) = (column as f32 + 0.5, row as f32 + 0.5);
        self.area.origin + gpui_kit::point(self.cell.width * column, self.cell.height * row)
    }

    /// Rests the pointer at this place with the key for links held.
    #[cfg(all(test, unix))]
    pub fn point(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.point_at(Some(self.spot(position)), cx);
    }

    /// Clicks here with the key for links held.
    #[cfg(all(test, unix))]
    pub fn follow(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.follow_link(self.spot(position), window, cx)
    }

    // ---- Clipboard ----

    pub(super) fn copy(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session(cx) else {
            return;
        };
        let background = session.background();
        // That can be the whole history
        let text = cx.background_spawn(async move { background.selected_text() });
        cx.spawn(async move |_, cx| {
            if let Some(text) = text.await {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
            }
        })
        .detach();
    }

    /// Pastes from the clipboard, after a question when that would run something right away.
    pub(super) fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        let (Some(session), Some(text)) = (self.session(cx), text) else {
            return;
        };
        let asks = settings(cx).desktop.terminal.ask_before_paste;
        if !(asks && gitxium_terminal::needs_consent(&text, session.mode())) {
            self.insert(&text, cx);
            return;
        }
        let (owner, focus) = (cx.entity().downgrade(), self.focus.clone());
        confirm(
            Confirmation {
                title: t!("desktop.terminal.paste_title"),
                effect: excerpt(&text),
                scope: t!("desktop.terminal.paste_scope", count = text.lines().count()),
                undo: t!("desktop.terminal.paste_undo"),
                confirm: t!("desktop.terminal.paste_confirm"),
            },
            window,
            cx,
            move |window, cx| {
                focus.focus(window, cx);
                let _ = owner.update(cx, |this, cx| this.insert(&text, cx));
            },
        );
    }

    fn insert(&mut self, text: &str, cx: &mut Context<Self>) {
        if let Some(session) = self.session(cx) {
            session.type_in(gitxium_terminal::paste(text, session.mode()));
            cx.notify();
        }
    }

    pub(super) fn select_all(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.session(cx) {
            session.select_all();
            cx.notify();
        }
    }

    /// Dropped files are named on the command line instead of being opened.
    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let names: Vec<String> = paths
            .paths()
            .iter()
            .map(|path| quote(&path.display().to_string(), cfg!(windows)))
            .collect();
        self.insert(&format!("{} ", names.join(" ")), cx);
        self.focus.focus(window, cx);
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
        self.focus.focus(window, cx);
        let Some(session) = self.session(cx) else {
            return;
        };
        let button = match event.button {
            MouseButton::Left => 0,
            MouseButton::Middle => 1,
            _ => return,
        };
        let spot = self.spot(event.position);
        if button == 0 && event.modifiers.secondary(cx) && self.follow_link(spot, window, cx) {
            return;
        }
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
        if event.modifiers.shift && session.has_selection() {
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
            Drag::None => {
                let spot = self.spot(event.position);
                self.point_at(event.modifiers.secondary(cx).then_some(spot), cx);
            }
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

    /// The key for links counts as soon as it is pressed, without moving the pointer.
    fn change_modifiers(
        &mut self,
        event: &ModifiersChangedEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let position = window.mouse_position();
        let over = event.modifiers.secondary(cx) && self.area.contains(&position);
        self.point_at(over.then(|| self.spot(position)), cx);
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

    /// Says how an unused shell ended, or why it did not start.
    fn render_end(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.id;
        let text = match &self.state.read(cx).pane(id)?.life {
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
                        this.focus.focus(window, cx);
                    })),
            );
        Some(bar.into_any_element())
    }
}

impl Render for PaneView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.check_link(cx);
        let owner = cx.entity().downgrade();
        let highlight = cx.theme().primary.opacity(0.08);
        let link = self.show_link();
        v_flex()
            .size_full()
            .child(
                div()
                    .id("terminal-screen")
                    .test_support()
                    .aria_label(t!("desktop.terminal.title"))
                    .key_context(TERMINAL_CONTEXT)
                    .track_focus(&self.focus)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .py_1()
                    .map(|this| {
                        if link.is_some() {
                            this.cursor_pointer()
                        } else {
                            this.cursor_text()
                        }
                    })
                    .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(highlight))
                    .on_drop(cx.listener(Self::drop_paths))
                    // The same commands as in text fields, so that the "Edit" menu works here too
                    .on_action(cx.listener(|this, _: &input::Copy, _, cx| this.copy(cx)))
                    .on_action(cx.listener(|this, _: &input::Paste, window, cx| this.paste(window, cx)))
                    .on_action(cx.listener(|this, _: &input::SelectAll, _, cx| this.select_all(cx)))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
                    .on_mouse_down(MouseButton::Middle, cx.listener(Self::press))
                    .on_mouse_move(cx.listener(Self::drag))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
                    .on_mouse_up(MouseButton::Middle, cx.listener(Self::release))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::release))
                    .on_modifiers_changed(cx.listener(Self::change_modifiers))
                    .on_scroll(cx.listener(Self::turn_wheel))
                    .child(screen::screen(cx.entity()))
                    .children(link.map(|text| {
                        // Below the pointer nobody could read it
                        div()
                            .id("terminal-link")
                            .test_support()
                            .aria_label(text.clone())
                            .absolute()
                            .left_0()
                            .bottom_0()
                            .max_w(relative(0.9))
                            .px_2()
                            .py_0p5()
                            .truncate()
                            .text_xs()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().popover)
                            .text_color(cx.theme().popover_foreground)
                            .child(text)
                    }))
                    .context_menu(move |menu, _, cx| {
                        // As last painted, because the screen itself may be busy
                        let has_selection = owner.read_with(cx, |this, _| this.last.has_selection);
                        let entry = |label: String, run: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                            let owner = owner.clone();
                            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |this, cx| {
                                    this.focus.focus(window, cx);
                                    run(this, window, cx);
                                });
                            })
                        };
                        menu.item(
                            entry(t!("app.menu.copy"), |this, _, cx| this.copy(cx))
                                .disabled(!has_selection.unwrap_or(false)),
                        )
                        .item(entry(t!("app.menu.paste"), Self::paste))
                        .item(entry(t!("app.menu.select_all"), |this, _, cx| {
                            this.select_all(cx)
                        }))
                        .separator()
                        .item(sure_item(&registry::SPLIT_TERMINAL_RIGHT))
                        .item(sure_item(&registry::SPLIT_TERMINAL_DOWN))
                        .separator()
                        .item(sure_item(&registry::CLEAR_TERMINAL))
                        .item(entry(
                            t!("desktop.terminal.close_pane"),
                            |this, window, cx| {
                                request_close(&this.state, Part::Pane(this.id), window, cx);
                            },
                        ))
                    }),
            )
            .children(self.render_end(cx))
    }
}

/// The beginning of a text that is about to be pasted.
fn excerpt(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut shown: Vec<String> = lines
        .iter()
        .take(SHOWN_LINES)
        .map(|line| {
            let visible = line.chars().filter(|c| !c.is_control());
            let mut short: String = visible.take(SHOWN_WIDTH).collect();
            if line.chars().count() > SHOWN_WIDTH {
                short.push('…');
            }
            short
        })
        .collect();
    if lines.len() > SHOWN_LINES {
        shown.push("…".into());
    }
    shown.join("\n")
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
    use super::{excerpt, quote};

    #[test]
    fn a_question_shows_the_beginning_of_a_paste() {
        assert_eq!(excerpt("a\nb\n"), "a\nb");
        assert_eq!(excerpt("a\u{1b}[31mb"), "a[31mb");
        assert_eq!(excerpt(&"x\n".repeat(50)).lines().count(), 7);
        assert_eq!(excerpt(&"x".repeat(500)).chars().count(), 81);
    }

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
