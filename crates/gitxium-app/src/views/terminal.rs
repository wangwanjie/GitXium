//! The terminals of a repository in its window: the tabs, how their screens share the area, and the search.

mod colors;
mod keyboard;
mod links;
mod pane;
mod screen;
mod strip;

use std::collections::HashMap;

use gitxium_terminal::{Found, Step};
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, MouseButton, MouseMoveEvent, ParentElement as _, Pixels, Render, ScrollHandle, Styled as _,
    Subscription, TestSupportExt as _, Window, canvas,
    component::{ActiveTheme as _, v_flex},
    div,
    prelude::FluentBuilder as _,
    px, relative,
};

use self::pane::FindRequested;
pub use self::{
    pane::PaneView,
    screen::{TEXT_SIZES, text_size},
};
use super::find::{self, FindBar, FindEvent, FindStep, Finder};
use crate::terminal::{
    Tab, Terminals,
    layout::{Axis, Divider, Rect},
};

/// Width of the area around a divider that can be grabbed.
const GRIP: Pixels = px(6.);

pub struct TerminalPanel {
    state: Entity<Terminals>,
    /// Around everything here, to tell whether the keyboard is anywhere in it.
    focus: FocusHandle,
    /// Views of the panes that have been shown.
    panes: HashMap<u64, Entity<PaneView>>,
    /// Scrolls the tabs above the screens.
    strip: ScrollHandle,
    /// The tab in front that was last brought into view, with its position.
    revealed: Option<(u64, usize)>,
    find: Finder,
    _steps: Option<Subscription>,
    /// The pane whose matches are marked.
    searched: Option<u64>,
    /// The divider being dragged, with its tab.
    dragged: Option<(u64, Divider)>,
    /// Where the screens are, for dragging dividers.
    area: Bounds<Pixels>,
    _subscription: Subscription,
}

impl TerminalPanel {
    pub fn new(state: Entity<Terminals>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe_in(&state, window, |this, _, window, cx| this.follow(window, cx));
        let mut this = Self {
            state,
            focus: cx.focus_handle(),
            panes: HashMap::new(),
            strip: ScrollHandle::new(),
            revealed: None,
            find: None,
            _steps: None,
            searched: None,
            dragged: None,
            area: Bounds::default(),
            _subscription: subscription,
        };
        this.follow(window, cx);
        this
    }

    /// Makes views for new panes and drops those of closed ones.
    pub fn follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let ids: Vec<u64> = state
            .tabs()
            .iter()
            .flat_map(Tab::panes)
            .map(|pane| pane.id)
            .collect();
        // Only when it changes, or a title set by a shell would undo scrolling by hand
        let front = state
            .active()
            .and_then(|front| Some((front.id, state.tabs().iter().position(|tab| tab.id == front.id)?)));
        if self.revealed != front {
            self.revealed = front;
            if let Some((_, ix)) = front {
                self.strip.scroll_to_item(ix);
            }
        }
        let gone = |pane: &Entity<PaneView>| !ids.contains(&pane.read(cx).id());
        // Its successor gets the keyboard, or it would go to the repository in the middle of typing
        let orphaned = self
            .panes
            .values()
            .any(|pane| gone(pane) && pane.read(cx).is_focused(window));
        self.panes.retain(|id, _| ids.contains(id));
        for id in ids {
            if !self.panes.contains_key(&id) {
                let state = self.state.clone();
                let pane = cx.new(|cx| PaneView::new(state, id, window, cx));
                cx.subscribe_in(&pane, window, |this, _, _: &FindRequested, window, cx| {
                    this.search(window, cx);
                })
                .detach();
                self.panes.insert(id, pane);
            }
        }
        if self.state.update(cx, |state, _| state.take_regain()) || orphaned {
            self.focus(window, cx);
        }
        cx.notify();
    }

    fn active_pane(&self, cx: &App) -> Option<&Entity<PaneView>> {
        self.panes.get(&self.state.read(cx).active_pane()?.id)
    }

    /// Gives the keyboard to the shell in front. `false` when there is none.
    pub fn focus(&self, window: &mut Window, cx: &mut App) -> bool {
        let Some(pane) = self.active_pane(cx) else {
            return false;
        };
        let focus = pane.read(cx).focus_handle().clone();
        focus.focus(window, cx);
        true
    }

    /// Whether this is the focus of the panel as a whole.
    pub fn is_around(&self, focus: &FocusHandle) -> bool {
        self.focus == *focus
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    #[cfg(all(test, unix))]
    pub fn front(&self, cx: &App) -> Option<Entity<PaneView>> {
        self.active_pane(cx).cloned()
    }

    // ---- Searching ----

    /// Searches everything the shell in front has written.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        find::show(|this: &mut Self| &mut this.find, self, Self::on_find, window, cx);
        if let Some((bar, _)) = &self.find
            && self._steps.is_none()
        {
            let bar = bar.clone();
            bar.update(cx, |bar, cx| bar.leave_counting(cx));
            self._steps = Some(cx.subscribe(&bar, |this, bar, event: &FindStep, cx| match event {
                FindStep::Go(true) => this.look(&bar, Step::Newer, cx),
                FindStep::Go(false) => this.look(&bar, Step::Older, cx),
                FindStep::Cleared => this.mark(None, "", cx),
            }));
        }
    }

    fn on_find(
        &mut self,
        bar: Entity<FindBar>,
        event: &FindEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FindEvent::Query(_) => self.look(&bar, Step::Stay, cx),
            FindEvent::Go(_) => {}
            FindEvent::Close => {
                self.mark(None, "", cx);
                self.focus(window, cx);
            }
        }
    }

    /// Marks a text in one pane, and nothing in any other.
    fn mark(&mut self, pane: Option<u64>, text: &str, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let session = |id: Option<u64>| state.pane(id?)?.session().cloned();
        if self.searched != pane
            && let Some(session) = session(self.searched)
        {
            session.mark("");
        }
        if let Some(session) = session(pane) {
            session.mark(text);
        }
        self.searched = pane;
        cx.notify();
    }

    fn look(&mut self, bar: &Entity<FindBar>, step: Step, cx: &mut Context<Self>) {
        let state = self.state.read(cx);
        let front = state.active_pane().map(|pane| pane.id);
        let Some(session) = state.active_pane().and_then(|pane| pane.session()).cloned() else {
            return;
        };
        let text = bar.read(cx).text(cx);
        self.mark(front, &text, cx);
        let background = session.background();
        let work = cx.background_spawn(async move { background.find(&text, step) });
        let bar = bar.downgrade();
        cx.spawn(async move |this, cx| {
            let found = work.await;
            if found != Found::Outdated {
                let _ = bar.update(cx, |bar, cx| bar.set_found(found == Found::Shown, cx));
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
    }

    // ---- Rendering ----

    fn drag_divider(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some((tab, divider)) = self.dragged else {
            return;
        };
        if event.pressed_button != Some(MouseButton::Left) {
            self.dragged = None;
            return;
        }
        let place = event.position - self.area.origin;
        let share = match divider.axis {
            Axis::Row => (place.x / self.area.size.width - divider.area.x) / divider.area.width,
            Axis::Column => (place.y / self.area.size.height - divider.area.y) / divider.area.height,
        };
        cx.stop_propagation();
        self.state
            .update(cx, |state, cx| state.set_share(tab, divider.number, share, cx));
    }

    fn render_divider(tab: u64, divider: Divider, cx: &mut Context<Self>) -> AnyElement {
        let area = divider.area;
        let grip = div()
            .id(("terminal-divider", divider.number))
            .test_support()
            .absolute()
            .flex()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.dragged = Some((tab, divider));
                }),
            );
        let line = div().bg(cx.theme().border);
        match divider.axis {
            Axis::Row => grip
                .cursor_col_resize()
                .left(relative(area.x + area.width * divider.share))
                .ml(-GRIP / 2.)
                .top(relative(area.y))
                .h(relative(area.height))
                .w(GRIP)
                .child(line.w(px(1.)).h_full()),
            Axis::Column => grip
                .cursor_row_resize()
                .flex_col()
                .top(relative(area.y + area.height * divider.share))
                .mt(-GRIP / 2.)
                .left(relative(area.x))
                .w(relative(area.width))
                .h(GRIP)
                .child(line.h(px(1.)).w_full()),
        }
        .into_any_element()
    }

    /// The screens of the tab in front, side by side as its layout says.
    fn render_screens(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(tab) = self.state.read(cx).active() else {
            return div().flex_1().into_any_element();
        };
        let (id, places, dividers) = (tab.id, tab.layout.places(), tab.layout.dividers());
        let front = tab.active_pane().map(|pane| pane.id);
        let several = places.len() > 1;
        let owner = cx.entity();
        let veil = cx.theme().background.opacity(0.35);
        let place = |(pane, area): (u64, Rect)| {
            let view = self.panes.get(&pane)?.clone();
            let shown = div()
                .absolute()
                .left(relative(area.x))
                .top(relative(area.y))
                .w(relative(area.width))
                .h(relative(area.height))
                .child(view)
                // Tells where typing goes
                .when(several && front != Some(pane), |this| {
                    this.child(div().absolute().size_full().top_0().left_0().bg(veil))
                });
            Some(shown)
        };
        let screens: Vec<_> = places.into_iter().filter_map(place).collect();
        let dividers: Vec<AnyElement> = dividers
            .into_iter()
            .map(|divider| Self::render_divider(id, divider, cx))
            .collect();
        div()
            .id("terminal-screens")
            .test_support()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .child(
                canvas(
                    move |bounds, _, cx| owner.update(cx, |this, _| this.area = bounds),
                    |_, (), _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(screens)
            .children(dividers)
            .into_any_element()
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let full = self.state.read(cx).is_full();
        v_flex()
            .id("terminal-panel")
            .test_support()
            .track_focus(&self.focus)
            .size_full()
            // Goes on while the pointer is ahead of the divider
            .on_mouse_move(cx.listener(Self::drag_divider))
            .child(self.render_strip(full, cx))
            .children(self.find.as_ref().map(|(bar, _)| bar.clone()))
            .child(self.render_screens(cx))
    }
}
