//! Find within what is on screen: a list or a diff. It moves to the matches and never changes the page.

use std::sync::Arc;

use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, h_flex,
        input::{Input, InputEvent, InputState},
    },
    div,
    prelude::FluentBuilder as _,
};

use super::common;
use crate::{actions::Dismiss, icons::IconName};

pub enum FindEvent {
    /// Look for this text, in lower case, by calling `search`.
    Query(String),
    /// Show the item with this number.
    Go(usize),
    Close,
}

/// What a bar asks for besides when its view does not count the matches.
pub enum FindStep {
    /// Show the next match, or the one before.
    Go(bool),
    /// Nothing is searched for any more.
    Cleared,
}

pub struct FindBar {
    input: Entity<InputState>,
    open: bool,
    matches: Arc<Vec<usize>>,
    at: Option<usize>,
    generation: u64,
    /// The shown content changed, which must not move the user anywhere.
    refreshing: bool,
    /// The view finds one match after the other, as there may be too many to count. Holds whether there was one.
    uncounted: Option<bool>,
}

impl EventEmitter<FindEvent> for FindBar {}
impl EventEmitter<FindStep> for FindBar {}

/// The search field of a view, with what the view does about its events.
pub type Finder = Option<(Entity<FindBar>, Subscription)>;

/// `query` is in lower case already.
pub fn contains(text: &str, query: &str) -> bool {
    text.to_lowercase().contains(query)
}

/// Opens the search field of a view, which is only created when it is first needed.
pub fn show<V: 'static>(
    slot: fn(&mut V) -> &mut Finder,
    view: &mut V,
    on_event: impl Fn(&mut V, Entity<FindBar>, &FindEvent, &mut Window, &mut Context<V>) + 'static,
    window: &mut Window,
    cx: &mut Context<V>,
) {
    if slot(view).is_none() {
        let bar = cx.new(|cx| FindBar::new(window, cx));
        let events = cx.subscribe_in(&bar, window, move |this, bar, event: &FindEvent, window, cx| {
            on_event(this, bar.clone(), event, window, cx);
            cx.notify();
        });
        *slot(view) = Some((bar, events));
    }
    if let Some((bar, _)) = slot(view) {
        bar.clone().update(cx, |bar, cx| bar.open(window, cx));
    }
    cx.notify();
}

impl FindBar {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.ask(false, cx),
            // Without counting the search begins at the latest match, and the others are above it
            InputEvent::PressEnter { shift, .. } => this.step(*shift == this.uncounted.is_some(), cx),
            _ => {}
        })
        .detach();
        Self {
            input,
            open: false,
            matches: Arc::default(),
            at: None,
            generation: 0,
            refreshing: false,
            uncounted: None,
        }
    }

    /// The view answers `FindEvent::Query` and `FindStep` with `set_found`.
    pub fn leave_counting(&mut self, cx: &mut Context<Self>) {
        if self.uncounted.is_none() {
            self.uncounted = Some(true);
            cx.notify();
        }
    }

    pub fn set_found(&mut self, found: bool, cx: &mut Context<Self>) {
        self.uncounted = Some(found);
        cx.notify();
    }

    /// As it was typed.
    pub fn text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
    }

    fn open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(t!("app.find.placeholder"), window, cx);
            input.focus(window, cx);
        });
        if !self.open {
            self.open = true;
            self.ask(false, cx);
        }
    }

    pub fn query(&self, cx: &App) -> String {
        self.input.read(cx).value().to_lowercase()
    }

    /// The content changed: finds the matches again and stays where the user is.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.open {
            self.ask(true, cx);
        }
    }

    fn ask(&mut self, refreshing: bool, cx: &mut Context<Self>) {
        self.generation += 1;
        self.refreshing = refreshing;
        let query = self.query(cx);
        if query.is_empty() {
            self.matches = Arc::default();
            self.at = None;
            if self.uncounted.is_some() {
                cx.emit(FindStep::Cleared);
            }
        } else {
            cx.emit(FindEvent::Query(query));
        }
        cx.notify();
    }

    /// Finds the numbers of the matching items in the background and goes to the first one from `from` on.
    pub fn search(
        &mut self,
        from: usize,
        work: impl FnOnce() -> Vec<usize> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        let (generation, refreshing) = (self.generation, self.refreshing);
        cx.spawn(async move |this, cx| {
            let matches = cx.background_spawn(async move { work() }).await;
            let _ = this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let next = matches.partition_point(|ix| *ix < from);
                this.at = (!matches.is_empty()).then_some(if next < matches.len() { next } else { 0 });
                this.matches = Arc::new(matches);
                if !refreshing {
                    this.go(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn go(&self, cx: &mut Context<Self>) {
        if let Some(ix) = self.at.and_then(|at| self.matches.get(at)) {
            cx.emit(FindEvent::Go(*ix));
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.uncounted.is_some() {
            if !self.query(cx).is_empty() {
                cx.emit(FindStep::Go(forward));
            }
            return;
        }
        let count = self.matches.len();
        if count == 0 {
            return;
        }
        self.at = Some(match self.at {
            Some(at) if forward => (at + 1) % count,
            Some(at) => (at + count - 1) % count,
            None => 0,
        });
        self.go(cx);
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.open = false;
        self.generation += 1;
        cx.emit(FindEvent::Close);
        cx.notify();
    }
}

impl Render for FindBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let empty = self.input.read(cx).value().is_empty();
        let count = match self.uncounted {
            Some(found) => usize::from(found && !empty),
            None => self.matches.len(),
        };
        let text: SharedString = if empty || self.uncounted == Some(true) {
            SharedString::default()
        } else if count == 0 {
            t!("app.find.none").into()
        } else {
            let at = self.at.map_or(0, |at| at + 1);
            t!("app.find.position", at = at, count = count).into()
        };
        h_flex()
            .id("find-bar")
            .h_10()
            .flex_none()
            .px_3()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| this.close(cx)))
            .child(
                div().flex_1().min_w_0().child(
                    Input::new(&self.input)
                        .id("find")
                        .aria_label(t!("app.find.placeholder")),
                ),
            )
            .child(
                div()
                    .id("find-count")
                    .test_support()
                    .aria_label(text.clone())
                    .flex_none()
                    .text_xs()
                    .when(count == 0, |this| this.text_color(cx.theme().muted_foreground))
                    .child(text),
            )
            .child(
                common::icon_button("find-previous", IconName::ArrowUp, t!("app.find.previous"))
                    .disabled(count == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
            )
            .child(
                common::icon_button("find-next", IconName::ArrowDown, t!("app.find.next"))
                    .disabled(count == 0)
                    .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
            )
            .child(
                common::icon_button("find-close", IconName::Close, t!("app.find.close"))
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
            .into_any_element()
    }
}
