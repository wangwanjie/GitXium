//! Dragging tabs: within their window, onto the tab bar of another one, and out of it into a window of their own.
//!
//! The window where the button was pressed hears about the pointer wherever it goes. Which other window is below it
//! is worked out from the places of the windows on the screen. Wayland tells no program where its windows are, so
//! there a tab that leaves its window always gets one of its own.

use std::path::PathBuf;

use gpui_kit::{
    App, Bounds, Context, DisplayId, Entity, Global, IntoElement, MouseButton, MouseUpEvent,
    ParentElement as _, Pixels, Point, Render, SharedString, Styled as _, Subscription, Window, WindowId,
    component::ActiveTheme as _, div, point, px, rems,
};

use super::Shell;
use crate::{
    session::{Extent, Place},
    windows::{self, Destination},
};

/// Where the pointer holds the tab in the window that is made for it, roughly.
const HELD_AT: (f32, f32) = (120., 20.);
/// Half the height of the title bar, all of which takes tabs.
const HALF_BAR: f32 = 1.25;

/// A tab under the pointer, drawn by itself while it moves.
pub(super) struct DraggedTab {
    pub path: PathBuf,
    pub name: SharedString,
    pub pinned: bool,
}

pub(super) struct DragImage(SharedString);

impl Render for DragImage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(rems(14.))
            .px_3()
            .py_1()
            .truncate()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(cx.theme().drag_border)
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .text_sm()
            .child(self.0.clone())
    }
}

struct Held {
    path: PathBuf,
    pinned: bool,
    /// The window the tab still belongs to.
    from: WindowId,
    _escape: Subscription,
}

/// The one drag that can be going on.
#[derive(Default)]
pub(super) struct TabDrag {
    held: Option<Held>,
    /// The window that would take the tab, and how many tabs would be before it.
    mark: Option<(WindowId, usize)>,
}

impl Global for TabDrag {}

#[derive(Debug, PartialEq)]
enum Spot {
    /// Before the tab with this number, or behind the last one.
    Bar(WindowId, usize),
    /// Below the title bar of its own window, where nothing happens.
    Nowhere,
    Outside,
}

/// Where the coordinates of a screen begin. Only macOS counts from each screen anew.
#[cfg(target_os = "macos")]
fn origin(screen: DisplayId) -> Point<Pixels> {
    let Ok(id) = u32::try_from(u64::from(screen)) else {
        return Point::default();
    };
    let start = objc2_core_graphics::CGDisplayBounds(id).origin;
    if start.x.is_finite() && start.y.is_finite() {
        point(px(start.x as f32), px(start.y as f32))
    } else {
        // A screen that has just been unplugged
        Point::default()
    }
}

#[cfg(not(target_os = "macos"))]
fn origin(_: DisplayId) -> Point<Pixels> {
    Point::default()
}

/// The contents of a window in coordinates that all windows share.
fn frame(window: &Window, cx: &App) -> Bounds<Pixels> {
    let screen = window.display(cx).map(|display| origin(display.id()));
    Bounds::new(
        window.bounds().origin + screen.unwrap_or_default(),
        window.viewport_size(),
    )
}

/// Whether the system tells where windows are.
fn knows_places(cx: &App) -> bool {
    cx.compositor_name() != "Wayland"
}

fn find_spot(at: Point<Pixels>, pinned: bool, window: &mut Window, cx: &mut App) -> Spot {
    let own = window.window_handle().window_id();
    let rem = window.rem_size();
    let bar = |id: WindowId, at: Point<Pixels>, cx: &App| {
        let shell = windows::shell_of(id, cx)?;
        let slot = shell.read(cx).slot_at(at, pinned, rem)?;
        Some(Spot::Bar(id, slot))
    };
    if !knows_places(cx) {
        let inside = Bounds::new(Point::default(), window.viewport_size()).contains(&at);
        return match inside {
            true => bar(own, at, cx).unwrap_or(Spot::Nowhere),
            false => Spot::Outside,
        };
    }
    let own_frame = frame(window, cx);
    let shared = own_frame.origin + at;
    for (id, handle) in windows::front_to_back(own, cx) {
        let bounds = if id == own {
            own_frame
        } else {
            match handle.update(cx, |_, window, cx| frame(window, cx)) {
                Ok(bounds) => bounds,
                Err(_) => continue,
            }
        };
        if bounds.contains(&shared) {
            let elsewhere = if id == own { Spot::Nowhere } else { Spot::Outside };
            return bar(id, shared - bounds.origin, cx).unwrap_or(elsewhere);
        }
    }
    Spot::Outside
}

/// The place for a window whose tab is dropped here.
fn place_at(at: Point<Pixels>, window: &Window, cx: &App) -> Option<Place> {
    if !knows_places(cx) {
        return None;
    }
    let shared = frame(window, cx).origin + at;
    let screen = cx.displays().into_iter().find(|display| {
        let bounds = display.bounds();
        Bounds::new(bounds.origin + origin(display.id()), bounds.size).contains(&shared)
    })?;
    let corner = shared - origin(screen.id()) - point(px(HELD_AT.0), px(HELD_AT.1));
    let size = window.window_bounds().get_bounds().size;
    Some(Place {
        x: corner.x.into(),
        // Not under the menu bar, where the window could not be reached
        y: f32::from(corner.y).max(screen.visible_bounds().origin.y.into()),
        width: size.width.into(),
        height: size.height.into(),
        extent: Extent::Normal,
        screen: screen.uuid().ok().map(|name| name.to_string()),
    })
}

fn set_mark(mark: Option<(WindowId, usize)>, cx: &mut App) {
    if cx.default_global::<TabDrag>().mark != mark {
        cx.global_mut::<TabDrag>().mark = mark;
    }
}

/// Begins a drag, and returns what is drawn at the pointer.
pub(super) fn begin(tab: &DraggedTab, window: &Window, cx: &mut App) -> DragImage {
    // Before the key bindings, or Esc would close the page below as well
    let escape = cx.intercept_keystrokes(|event, window, cx| {
        if event.keystroke.key == "escape" && cx.has_active_drag() {
            cx.stop_active_drag(window);
            cx.stop_propagation();
            // Not from within the interceptor, which is dropped with it
            cx.defer(|cx| cx.set_global(TabDrag::default()));
        }
    });
    cx.set_global(TabDrag {
        held: Some(Held {
            path: tab.path.clone(),
            pinned: tab.pinned,
            from: window.window_handle().window_id(),
            _escape: escape,
        }),
        mark: None,
    });
    DragImage(tab.name.clone())
}

/// Shows where the tab would go.
fn follow(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let Some(pinned) = cx
        .try_global::<TabDrag>()
        .and_then(|drag| Some(drag.held.as_ref()?.pinned))
    else {
        return;
    };
    let mark = match find_spot(at, pinned, window, cx) {
        Spot::Bar(id, slot) => Some((id, slot)),
        _ => None,
    };
    set_mark(mark, cx);
}

fn finish(shell: &Entity<Shell>, event: &MouseUpEvent, window: &mut Window, cx: &mut App) {
    if cx.try_global::<TabDrag>().is_none_or(|drag| drag.held.is_none()) {
        return;
    }
    let held = std::mem::take(cx.global_mut::<TabDrag>()).held;
    let Some(held) = held.filter(|_| event.button == MouseButton::Left && cx.has_active_drag()) else {
        return;
    };
    let own = window.window_handle().window_id();
    if held.from != own {
        return;
    }
    let spot = find_spot(event.position, held.pinned, window, cx);
    let place = place_at(event.position, window, cx);
    cx.stop_active_drag(window);
    shell.update(cx, |shell, cx| match spot {
        Spot::Bar(id, slot) if id == own => shell.move_to_slot(&held.path, slot, window, cx),
        Spot::Bar(id, slot) => {
            shell.move_path(&held.path, Destination::Window(id, Some(slot)), window, cx);
        }
        Spot::Nowhere => {}
        Spot::Outside => shell.move_path(&held.path, Destination::New(place), window, cx),
    });
}

/// Follows a drag that began in this window, inside and outside of it.
pub(super) fn attach<E: gpui_kit::InteractiveElement>(shell: &Entity<Shell>, root: E) -> E {
    let (inside, outside) = (shell.clone(), shell.clone());
    root.on_drag_move::<DraggedTab>(|drag, window, cx| follow(drag.event.position, window, cx))
        .capture_any_mouse_up(move |event, window, cx| finish(&inside, event, window, cx))
        .on_mouse_up_out(MouseButton::Left, move |event, window, cx| {
            finish(&outside, event, window, cx)
        })
}

impl Shell {
    /// How many tabs are before this point of the title bar, as far as pinned tabs stay together.
    fn slot_at(&self, at: Point<Pixels>, pinned: bool, rem: Pixels) -> Option<usize> {
        let strip = self.tab_scroll.bounds();
        if (at.y - strip.center().y).abs() > rem * HALF_BAR {
            return None;
        }
        let scrolled = self.tab_scroll.offset().x;
        let before = (0..self.tabs.len()).take_while(|ix| {
            let tab = self.tab_scroll.bounds_for_item(*ix);
            tab.is_some_and(|tab| tab.center().x + scrolled < at.x)
        });
        let (slot, first) = (before.count(), self.tabs.iter().filter(|tab| tab.pinned).count());
        Some(if pinned { slot.min(first) } else { slot.max(first) })
    }

    /// Where a dragged tab would go in this window.
    pub(super) fn drop_mark(&self, cx: &App) -> Option<usize> {
        let (id, slot) = cx.try_global::<TabDrag>()?.mark?;
        (id == self.window).then_some(slot)
    }
}
