//! What all lists share for the keyboard: which key belongs to the list, and the menu of the current row.

use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    App, Bounds, FocusHandle, InputEvent as _, IntoElement, Modifiers, MouseButton, MouseDownEvent,
    MouseUpEvent, Pixels, ScrollHandle, Styled as _, Window, canvas, point, px,
};

use crate::actions::{
    keymap, perform,
    registry::{self, Command},
    target::Target,
};

/// Whether Space, Enter and the like are meant for the list. A focused check box or button inside keeps them.
pub fn owns_key(focus: &FocusHandle, window: &Window, cx: &mut App) -> bool {
    let owns = focus.is_focused(window);
    if !owns {
        cx.propagate();
    }
    owns
}

/// Like `owns_key`, for switches: a key held down flips them only once.
pub fn flips(command: &Command, focus: &FocusHandle, window: &Window, cx: &mut App) -> bool {
    owns_key(focus, window, cx) && !keymap::is_repeat(command, cx)
}

/// Opens the preview of `target`, or of what is selected on the page, when the key is meant for the list.
pub fn preview(
    command: &'static Command,
    target: Option<Target>,
    focus: &FocusHandle,
    window: &mut Window,
    cx: &mut App,
) {
    // The same command for every list: a key held down must not close the preview it has just opened
    if flips(&registry::PREVIEW, focus, window, cx) {
        perform(command, target, window, cx);
    }
}

/// Where the current row is on screen, so that the keyboard can open its menu.
#[derive(Clone, Default)]
pub struct RowAnchor {
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Where the row has to be scrolled into view.
    wanted: Rc<Cell<Option<ScrollHandle>>>,
}

impl RowAnchor {
    /// Call before the rows are laid out: a row that is scrolled away does not report itself.
    pub fn clear(&self) {
        self.bounds.set(None);
    }

    /// A child for the current row, which must be positioned.
    pub fn mark(&self) -> impl IntoElement + use<> {
        let (bounds, wanted) = (self.bounds.clone(), self.wanted.clone());
        let place = move |area: Bounds<Pixels>, window: &mut Window, _: &mut App| {
            bounds.set(Some(area));
            if let Some(scroll) = wanted.take() {
                show(area, &scroll, window);
            }
        };
        canvas(place, |_, _, _, _| {})
            .absolute()
            .size_full()
            .top_0()
            .left_0()
    }

    /// Scrolls the current row into view once it is laid out, for lists that lay out all their rows.
    pub fn reveal(&self, scroll: &ScrollHandle) {
        self.wanted.set(Some(scroll.clone()));
    }

    /// Opens the menu a right click on the row opens. The caller has scrolled to the row.
    pub fn open_menu(&self, window: &mut Window, cx: &mut App) {
        if let Some(area) = self.bounds.get() {
            window.defer(cx, move |window, cx| right_click(area, window, cx));
        } else {
            let bounds = self.bounds.clone();
            window.on_next_frame(move |window, cx| {
                if let Some(area) = bounds.get() {
                    right_click(area, window, cx);
                }
            });
            window.refresh();
        }
    }
}

/// Moves the content just as far as needed. Called while the row is laid out, so it is drawn in the next frame.
fn show(row: Bounds<Pixels>, scroll: &ScrollHandle, window: &Window) {
    let area = scroll.bounds();
    let above = (area.top() - row.top()).max(px(0.));
    let below = (row.bottom() - area.bottom()).max(px(0.));
    if above > px(0.) || below > px(0.) {
        let offset = scroll.offset();
        scroll.set_offset(point(offset.x, offset.y + above - below));
        window.on_next_frame(|window, _| window.refresh());
    }
}

fn right_click(area: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let position = point(area.left() + px(24.).min(area.size.width / 2.), area.center().y);
    let down = MouseDownEvent {
        button: MouseButton::Right,
        position,
        modifiers: Modifiers::none(),
        click_count: 1,
        ..MouseDownEvent::default()
    };
    let up = MouseUpEvent {
        button: MouseButton::Right,
        position,
        modifiers: Modifiers::none(),
        click_count: 1,
    };
    window.dispatch_event(down.to_platform_input(), cx);
    window.dispatch_event(up.to_platform_input(), cx);
}
