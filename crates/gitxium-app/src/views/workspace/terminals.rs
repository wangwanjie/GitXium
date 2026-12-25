//! The terminal panel below the page.

use gpui_kit::{
    AnyElement, App, AppContext as _, Context, IntoElement, ParentElement as _, Styled as _, Window,
    component::resizable::{resizable_panel, v_resizable},
    div, px,
};

use super::{super::terminal::TerminalPanel, Workspace};
use crate::settings::{settings, update_settings};

impl Workspace {
    /// The terminals are part of the repository, so they may already be there when its tab arrives in a window.
    pub(super) fn follow_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.state.read(cx).terminals.clone();
        cx.observe_in(&terminals, window, |this, _, window, cx| {
            this.on_terminals(window, cx);
        })
        .detach();
        self.on_terminals(window, cx);
    }

    fn on_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.state.read(cx).terminals.clone();
        if terminals.read(cx).is_visible() {
            if self.terminal.is_none() {
                self.terminal = Some(cx.new(|cx| TerminalPanel::new(terminals, window, cx)));
                cx.notify();
            }
        } else if let Some(panel) = self.terminal.take() {
            if panel.read(cx).is_focused(window) {
                self.focus(window, cx);
            }
            cx.notify();
        }
    }

    /// Shows the terminal, gives it the keyboard, or hides it when it has that already.
    pub fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.state.read(cx).terminals.clone();
        let focused = self
            .terminal
            .as_ref()
            .is_some_and(|panel| panel.read(cx).is_focused(window));
        if focused {
            terminals.update(cx, |terminals, cx| terminals.hide(cx));
        } else {
            self.uncover(cx);
            terminals.update(cx, |terminals, cx| terminals.show(cx));
            self.focus_terminal(window, cx);
        }
    }

    pub fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.uncover(cx);
        let terminals = self.state.read(cx).terminals.clone();
        terminals.update(cx, |terminals, cx| terminals.open(cx));
        self.focus_terminal(window, cx);
    }

    /// Closes what fills the window, or a shell would get the keyboard without being seen.
    fn uncover(&mut self, cx: &mut Context<Self>) {
        self.leave_full(cx);
        if self.preview.take().is_some() {
            cx.notify();
        }
    }

    fn focus_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.on_terminals(window, cx);
        if let Some(panel) = &self.terminal {
            panel.update(cx, |panel, cx| panel.focus(window, cx));
        }
    }

    #[cfg(all(test, unix))]
    pub fn terminal_panel(&self) -> Option<gpui_kit::Entity<TerminalPanel>> {
        self.terminal.clone()
    }

    pub(super) fn render_with_terminal(&self, body: AnyElement, cx: &App) -> AnyElement {
        let place = div().flex_1().min_h_0();
        let Some(panel) = &self.terminal else {
            return place.child(body).into_any_element();
        };
        let split = v_resizable("terminal-split")
            .on_resize(|state, _, cx| {
                if let Some(height) = state.read(cx).sizes().get(1).copied() {
                    update_settings(cx, |settings| {
                        settings.desktop.terminal_height = f32::from(height);
                    });
                }
            })
            .child(resizable_panel().size_range(px(120.)..px(10_000.)).child(body))
            .child(
                resizable_panel()
                    .size(px(settings(cx).desktop.terminal_height))
                    .size_range(px(90.)..px(1200.))
                    .child(panel.clone()),
            );
        place.child(split).into_any_element()
    }
}
