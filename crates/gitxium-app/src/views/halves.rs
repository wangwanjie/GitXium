//! Two versions side by side with a divider that can be dragged. Their share of the width is kept, not the width, so
//! that it holds for places of any size.
//!
//! The share is limited before the content is laid out, in the frame that needs it, so no side ever gets too narrow,
//! however small the window becomes.

use crate::scrolling;
use std::{cell::RefCell, rc::Rc};

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Axis, CursorStyle, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, RenderOnce,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, canvas,
    component::{
        diff::{Diff, DiffFileStatus, DiffMode, DiffState},
        scroll::ScrollbarMode,
    },
    div,
    prelude::FluentBuilder as _,
    px,
};

use super::common::Split;
use crate::surface;

/// What a side needs at least: the line numbers and a few words.
const LEAST: gpui_kit::Rems = gpui_kit::Rems(10.);
/// The component for diffs does not go beyond these.
const LIMITS: (f32, f32) = (0.1, 0.9);
/// How far from the line the pointer finds it, as at the other dividers.
const REACH: Pixels = px(4.);

/// The share of the left side that leaves enough for both, or halves where there is not enough.
fn fit(share: f32, width: Pixels, least: Pixels) -> f32 {
    if width <= least * 2. {
        return 0.5;
    }
    let least = (least / width).max(LIMITS.0);
    share.clamp(least, (1. - least).min(LIMITS.1))
}

/// A divider that is being dragged.
#[derive(Clone, Copy)]
struct Drag {
    share: f32,
    /// How far the pointer is from the line.
    grip: Pixels,
    has_moved: bool,
}

type Dragging = Rc<RefCell<Option<Drag>>>;
type Build = Box<dyn FnOnce(f32, &mut Window, &mut App) -> AnyElement>;

/// Lays out `build` for the share of its left side, with the divider over it.
#[derive(IntoElement)]
pub struct Halves {
    id: ElementId,
    split: Split,
    /// Around both sides.
    edge: Pixels,
    /// What lies between them and belongs to neither. The divider is on its left.
    between: Pixels,
    build: Build,
}

impl Halves {
    pub fn new(
        id: impl Into<ElementId>,
        split: Split,
        build: impl FnOnce(f32, &mut Window, &mut App) -> AnyElement + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            split,
            edge: px(0.),
            between: px(0.),
            build: Box::new(build),
        }
    }

    /// Something of this width is between the sides and may have clicks of its own.
    pub fn between(mut self, width: Pixels) -> Self {
        self.between = width;
        self
    }
}

/// A diff whose sides can be resized while it shows them next to each other.
pub fn diff(diff: Diff, state: &Entity<DiffState>, cx: &App) -> AnyElement {
    // There is no room below the last line, so this bar only shows up while it is used
    let diff = diff.horizontal_scrollbar_mode(ScrollbarMode::Scrolling);
    let shown = state.read(cx);
    // Files with only one version have one column in every mode
    let has_sides = shown.mode() == DiffMode::Split
        && shown.files().iter().any(|file| {
            !matches!(
                file.status(),
                DiffFileStatus::Unchanged | DiffFileStatus::Conflicted
            )
        });
    if !has_sides {
        return scrolling::diff(diff).into_any_element();
    }
    let halves = Halves::new("diff-divider", Split::Diff, |share, _, _| {
        diff.split_ratio(share).into_any_element()
    });
    scrolling::diff(Halves {
        // The border of the component
        edge: px(1.),
        ..halves
    })
    .into_any_element()
}

impl RenderOnce for Halves {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let key = ElementId::NamedChild(self.id.clone().into(), "drag".into());
        let dragging = window.use_keyed_state(key, cx, |_, _| Dragging::default());
        let dragging = dragging.read(cx).clone();
        let Self {
            id,
            split,
            edge,
            between,
            build,
        } = self;
        canvas(
            move |place, window, cx| {
                let width = (place.size.width - edge * 2. - between).max(px(0.));
                let least = LEAST.to_pixels(window.rem_size());
                let wanted = dragging
                    .borrow()
                    .map_or_else(|| split.share(cx), |drag| drag.share);
                let share = fit(wanted, width, least);
                let content = build(share, window, cx);
                let sides = Place {
                    left: place.left() + edge,
                    width,
                    share,
                };
                let mut both = div()
                    .relative()
                    .size_full()
                    .child(content)
                    .child(divider(id, split, sides, edge, between, &dragging, window, cx))
                    .into_any_element();
                both.layout_as_root(place.size.into(), window, cx);
                both.prepaint_at(place.origin, window, cx);
                (both, sides, dragging)
            },
            move |_, (mut both, sides, dragging), window, cx| {
                both.paint(window, cx);
                follow(split, sides, &dragging, window);
            },
        )
        .size_full()
    }
}

/// Where the sides are in the window.
#[derive(Clone, Copy)]
struct Place {
    left: Pixels,
    /// Of both together.
    width: Pixels,
    share: f32,
}

impl Place {
    fn line(&self) -> Pixels {
        self.left + self.width * self.share
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "only called from one place, with what that has at hand"
)]
fn divider(
    id: ElementId,
    split: Split,
    sides: Place,
    edge: Pixels,
    between: Pixels,
    dragging: &Dragging,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let is_dragged = dragging.borrow().is_some();
    let (dragging, view) = (dragging.clone(), window.current_view());
    let line = edge + sides.width * sides.share;
    div()
        .id(id)
        .test_support()
        .group("divider")
        .role(gpui_kit::Role::Splitter)
        .aria_label(t!("diff.divider"))
        .absolute()
        .top_0()
        .bottom_0()
        // The text on the left may have its scrollbar there, so what is between the sides gives the room
        .left(if between > px(0.) {
            line
        } else {
            line - REACH - px(1.)
        })
        .w(REACH * 2. + px(1.))
        .flex()
        .items_center()
        .justify_center()
        .cursor(CursorStyle::ResizeLeftRight)
        // What is below must not take the press, but still scroll
        .block_mouse_except_scroll()
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
            *dragging.borrow_mut() = if event.click_count == 2 {
                split.keep_share(0.5, cx);
                None
            } else {
                Some(Drag {
                    share: sides.share,
                    grip: event.position.x - sides.line(),
                    has_moved: false,
                })
            };
            cx.notify(view);
        })
        .child(
            surface::grip(Axis::Horizontal, cx)
                .when(!is_dragged, |this| this.invisible())
                .group_hover("divider", |this| this.visible()),
        )
}

/// Follows the pointer wherever it goes while the divider is held. The share is written down at the end only.
fn follow(split: Split, sides: Place, dragging: &Dragging, window: &mut Window) {
    if dragging.borrow().is_some() {
        window.set_window_cursor_style(CursorStyle::ResizeLeftRight);
    }
    let view = window.current_view();
    let held = dragging.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        let Some(drag) = held.borrow().filter(|_| phase.capture()) else {
            return;
        };
        // Selecting text and highlighting lines have to wait
        cx.stop_propagation();
        if event.pressed_button != Some(MouseButton::Left) {
            // It went up outside of the window
            held.borrow_mut().take();
            if drag.has_moved {
                split.keep_share(sides.share, cx);
            }
        } else {
            let share = (event.position.x - drag.grip - sides.left) / sides.width.max(px(1.));
            *held.borrow_mut() = Some(Drag {
                share,
                has_moved: true,
                ..drag
            });
        }
        cx.notify(view);
    });
    let held = dragging.clone();
    window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
        if !phase.capture() || event.button != MouseButton::Left {
            return;
        }
        let Some(drag) = held.borrow_mut().take() else {
            return;
        };
        cx.stop_propagation();
        // A click that did not move it chooses nothing, even where the window limits what was chosen before
        if drag.has_moved {
            split.keep_share(sides.share, cx);
        }
        cx.notify(view);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_keep_a_least_width() {
        let least = px(150.);
        assert_eq!(fit(0.5, px(1000.), least), 0.5);
        assert_eq!(fit(0.05, px(1000.), least), 0.15);
        assert_eq!(fit(0.97, px(1000.), least), 0.85);
        // Beyond what the component draws
        assert_eq!(fit(0.02, px(5000.), least), 0.1);
        assert_eq!(fit(0.98, px(5000.), least), 0.9);
        // Not enough for two, and nothing at all
        assert_eq!(fit(0.8, px(290.), least), 0.5);
        assert_eq!(fit(0.8, px(0.), least), 0.5);
    }
}
