//! The terminals of the repository: below the page or instead of it.

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        resizable::{resizable_panel, v_resizable},
        v_flex,
    },
    div, px,
};

use super::{
    super::{
        terminal::{TEXT_SIZES, TerminalPanel, text_size},
        toolbar,
    },
    Workspace,
};
use crate::{
    actions::{
        perform, registry,
        target::{Object, Target},
    },
    settings::{settings, update_settings},
    surface,
    terminal::{
        Part, Terminals,
        layout::{Axis, Toward},
        request_close,
    },
    windows,
};

impl Workspace {
    fn terminals(&self, cx: &App) -> Entity<Terminals> {
        self.state.read(cx).terminals.clone()
    }

    /// The terminals are part of the repository, so they may already be there when its tab arrives in a window.
    pub(super) fn follow_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.terminals(cx);
        // The shells of the last session are gone; a new one takes their place
        if self.luggage.view.terminal_panel && !terminals.read(cx).is_visible() {
            terminals.update(cx, |terminals, cx| terminals.show(cx));
        }
        if self.luggage.view.terminal {
            terminals.update(cx, |terminals, cx| terminals.fill(cx));
        }
        cx.observe_in(&terminals, window, |this, _, window, cx| {
            this.on_terminals(window, cx);
        })
        .detach();
        self.on_terminals(window, cx);
    }

    fn on_terminals(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.terminals(cx);
        let (visible, full) = {
            let terminals = terminals.read(cx);
            (terminals.is_visible(), terminals.is_full())
        };
        let was_full = std::mem::replace(&mut self.terminal_full, full);
        if !full {
            self.state.update(cx, |state, cx| state.want_history(cx));
        }
        if visible {
            if self.terminal.is_none() {
                self.terminal = Some(cx.new(|cx| TerminalPanel::new(terminals, window, cx)));
                cx.notify();
            }
        } else if let Some(panel) = self.terminal.take() {
            if panel.read(cx).has_focus(window, cx) {
                self.focus(window, cx);
            }
            cx.notify();
        }
        if was_full != full {
            cx.notify();
        }
    }

    /// Whether the terminals are shown instead of the repository.
    pub fn is_terminal(&self, cx: &App) -> bool {
        self.terminals(cx).read(cx).is_full()
    }

    /// Whether the keyboard belongs to the terminals.
    pub fn is_in_terminal(&self, window: &Window, cx: &App) -> bool {
        let panel = self.terminal.as_ref();
        panel.is_some_and(|panel| panel.read(cx).has_focus(window, cx))
    }

    /// Goes on in the terminal in front when the one that had the keyboard is gone. `false` when it was elsewhere or
    /// none is left. A frame without the closed one may be drawn before the panel hears of it.
    pub fn stay_in_terminal(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(panel) = &self.terminal else {
            return false;
        };
        let lost_here = window
            .focus_lost_restore_target(cx)
            .is_some_and(|around| panel.read(cx).is_around(&around));
        lost_here && panel.update(cx, |panel, cx| panel.focus(window, cx))
    }

    /// Shows the terminal, gives it the keyboard, or hides it when it has that already.
    pub fn toggle_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_in_terminal(window, cx) {
            self.terminals(cx).update(cx, |terminals, cx| terminals.hide(cx));
        } else {
            self.show_terminal(window, cx);
        }
    }

    /// Changes between the terminals and the repository. What runs in the terminals goes on.
    pub fn toggle_full_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_terminal(cx) {
            self.show_repository(cx);
            self.focus(window, cx);
        } else {
            self.fill_with_terminal(window, cx);
        }
    }

    pub fn fill_with_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_terminals(window, cx, |terminals, cx| terminals.fill(cx));
    }

    pub fn show_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_terminals(window, cx, |terminals, cx| terminals.show(cx));
    }

    pub fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_terminals(window, cx, Terminals::open);
    }

    pub fn split_terminal(&mut self, axis: Axis, window: &mut Window, cx: &mut Context<Self>) {
        let mut fits = true;
        self.with_terminals(window, cx, |terminals, cx| {
            // Without any terminal there is nothing to divide
            let any = terminals.active().is_some();
            terminals.show(cx);
            if any {
                fits = terminals.split(axis, cx);
            }
        });
        if !fits {
            windows::refuse(t!("desktop.reason.too_many_panes"), window, cx);
        }
    }

    pub fn step_terminal(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.with_terminals(window, cx, |terminals, cx| {
            terminals.show(cx);
            terminals.step(forward, cx);
        });
    }

    pub fn focus_terminal(&mut self, toward: Toward, window: &mut Window, cx: &mut Context<Self>) {
        self.with_terminals(window, cx, |terminals, cx| {
            terminals.show(cx);
            terminals.step_pane(toward, cx);
        });
    }

    /// Changes the terminals, shows them and gives them the keyboard.
    fn with_terminals(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut Terminals, &mut Context<Terminals>),
    ) {
        // What fills the window would hide them, and a shell would get the keyboard without being seen
        self.leave_full(cx);
        if self.preview.take().is_some() {
            cx.notify();
        }
        self.terminals(cx).update(cx, run);
        self.on_terminals(window, cx);
        if let Some(panel) = &self.terminal {
            panel.update(cx, |panel, cx| {
                panel.follow(window, cx);
                panel.focus(window, cx);
            });
        }
    }

    pub fn close_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.terminals(cx);
        let pane = terminals.read(cx).active_pane().map(|pane| pane.id);
        match pane.filter(|_| terminals.read(cx).is_visible()) {
            Some(pane) => request_close(&terminals, Part::Pane(pane), window, cx),
            None => windows::refuse(t!("desktop.reason.no_terminal"), window, cx),
        }
    }

    pub fn clear_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.terminals(cx);
        let session = terminals.read(cx).active_pane().and_then(|pane| pane.session());
        match session {
            Some(session) => session.clear(),
            None => windows::refuse(t!("desktop.reason.no_terminal"), window, cx),
        }
        terminals.update(cx, |_, cx| cx.notify());
    }

    /// Makes the text of all terminals larger or smaller by one step.
    pub fn scale_terminal(&mut self, larger: bool, _: &mut Window, cx: &mut Context<Self>) {
        let size = f32::from(text_size(cx)).round() + if larger { 1. } else { -1. };
        let size = size.clamp(*TEXT_SIZES.start(), *TEXT_SIZES.end());
        update_settings(cx, |settings| settings.desktop.terminal.text_size = Some(size));
    }

    /// Leads to a terminal in the worktree that has this branch or commit checked out, or is this one. A commit that
    /// is checked out nowhere belongs here.
    pub fn terminal_for(&mut self, object: &Object, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let here = state.path();
        let place = match object {
            Object::Ref { info, .. } => info.worktree.clone(),
            Object::Worktree(worktree) => Some(worktree.path.clone()),
            Object::Submodule(module) => Some(here.join(&module.path)),
            Object::Commit(id) => {
                let is_here = state
                    .status()
                    .is_some_and(|status| status.head.as_ref() == Some(id));
                let all = state.worktrees.value.iter().flat_map(|all| all.iter());
                all.filter(|worktree| !is_here && !worktree.prunable)
                    .find(|worktree| worktree.head.as_ref() == Some(id))
                    .map(|worktree| worktree.path.clone())
            }
            _ => None,
        };
        match place.filter(|place| *place != here) {
            Some(place) => {
                let target = Target::outside(Object::Project(place));
                perform(&registry::PROJECT_TERMINAL, Some(target), window, cx);
            }
            None => self.show_terminal(window, cx),
        }
    }

    /// Puts the repository back in the place of its terminals.
    pub(super) fn show_repository(&mut self, cx: &mut Context<Self>) {
        self.terminals(cx)
            .update(cx, |terminals, cx| terminals.give_way(cx));
        // The observer comes later, and what is opened now may already need it
        self.state.update(cx, |state, cx| state.want_history(cx));
    }

    /// The terminals, while they are shown instead of the repository.
    pub(super) fn full_terminal(&self, cx: &App) -> Option<&Entity<TerminalPanel>> {
        self.terminal.as_ref().filter(|_| self.is_terminal(cx))
    }

    /// Searches the terminal if that is where the user is.
    pub(super) fn search_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let panel = self.terminal.as_ref();
        let Some(panel) = panel.filter(|panel| panel.read(cx).has_focus(window, cx)) else {
            return false;
        };
        panel.update(cx, |panel, cx| panel.search(window, cx));
        true
    }

    #[cfg(all(test, unix))]
    pub fn terminal_panel(&self) -> Option<Entity<TerminalPanel>> {
        self.terminal.clone()
    }

    pub(super) fn render_full_terminal(&self, panel: Entity<TerminalPanel>, cx: &App) -> AnyElement {
        v_flex()
            .id("full-terminal")
            .test_support()
            .size_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .child(surface::solid_sheet(cx).child(panel)),
            )
            .child(toolbar::status_bar(&self.state, cx))
            .into_any_element()
    }

    pub(super) fn render_with_terminal(&self, body: AnyElement, cx: &App) -> AnyElement {
        let place = div().flex_1().min_h_0();
        let Some(panel) = &self.terminal else {
            return place.child(body).into_any_element();
        };
        let split = v_resizable("terminal-split")
            .with_handle_appearance(surface::seam())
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
                    .child(
                        div()
                            .size_full()
                            .px_2()
                            .pt_2()
                            .child(surface::solid_sheet(cx).child(panel.clone())),
                    ),
            );
        place.child(split).into_any_element()
    }
}
