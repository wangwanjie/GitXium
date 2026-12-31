//! The color behind something that can be pressed: it fades in below the pointer, grows stronger while the button is
//! held, and fades out again. GPUI's own hover styles change from one frame to the next.

use std::{cell::RefCell, panic::Location, rc::Rc};

use gpui_kit::{
    App, Bounds, ElementId, Hitbox, HitboxBehavior, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, RenderOnce, Styled as _,
    Window,
    base::motion::{Transition, TransitionState},
    canvas,
    component::{
        ActiveTheme as _,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
    },
    div, fill, transparent_black,
};

use crate::motion;

#[derive(Default)]
struct State {
    is_over: bool,
    is_held: bool,
    over: TransitionState<f32>,
    held: TransitionState<f32>,
}

/// Goes into a positioned element as its first child, so that it is painted below the others.
#[derive(IntoElement)]
pub struct Wash {
    id: ElementId,
    color: Hsla,
    held: Hsla,
    radius: Pixels,
}

impl Wash {
    /// The element around it needs an ID, which tells it from others.
    #[track_caller]
    pub fn new(color: Hsla, radius: Pixels) -> Self {
        Self {
            id: ElementId::CodeLocation(*Location::caller()),
            color,
            held: color,
            radius,
        }
    }

    /// The color while the button of the mouse is held.
    pub fn held(mut self, color: Hsla) -> Self {
        self.held = color;
        self
    }
}

impl RenderOnce for Wash {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_keyed_state(self.id.clone(), cx, |_, _| {
            Rc::new(RefCell::new(State::default()))
        });
        let state = state.read(cx).clone();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| self.paint(&state, bounds, &hitbox, window, cx),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }
}

impl Wash {
    fn paint(
        self,
        state: &Rc<RefCell<State>>,
        bounds: Bounds<Pixels>,
        hitbox: &Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        {
            let mut state = state.borrow_mut();
            state.is_over = hitbox.is_hovered(window);
            let fade = || Transition::new(motion::FADE);
            let share = |is_on: bool| if is_on { 1. } else { 0. };
            let over = state.over.sample(share(state.is_over), fade(), window, cx).value;
            let held = state
                .held
                .sample(share(state.is_over && state.is_held), fade(), window, cx)
                .value;
            if over > 0. {
                let color = crate::surface::blend(self.color, self.held, held);
                window.paint_quad(fill(bounds, color.opacity(over)).corner_radii(self.radius));
            }
        }
        let view = window.current_view();
        let (moved, area) = (state.clone(), hitbox.clone());
        window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
            if phase.bubble() && area.is_hovered(window) != moved.borrow().is_over {
                cx.notify(view);
            }
        });
        // Before the element itself, which may keep the event to itself
        let (pressed, area) = (state.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.capture() && event.button == MouseButton::Left && area.is_hovered(window) {
                pressed.borrow_mut().is_held = true;
                cx.notify(view);
            }
        });
        let released = state.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
            if phase.capture() && std::mem::take(&mut released.borrow_mut().is_held) {
                cx.notify(view);
            }
        });
    }
}

/// A quiet button whose color fades. Goes around it once it is complete. A button that is disabled or pressed in stays
/// as it is.
pub fn soft(button: Button, is_enabled: bool) -> Soft {
    Soft { button, is_enabled }
}

#[derive(IntoElement)]
pub struct Soft {
    button: Button,
    is_enabled: bool,
}

impl RenderOnce for Soft {
    fn render(mut self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let (color, held, radius) = (theme.accent, theme.button_active, theme.radius);
        // The components take half of it in the dark
        let color = if theme.mode.is_dark() {
            color.opacity(0.5)
        } else {
            color
        };
        let none = transparent_black();
        let id = self.button.interactivity().element_id.clone();
        let id = ElementId::NamedChild(id.unwrap_or_else(|| "button".into()).into(), "soft".into());
        let button = if self.is_enabled {
            let quiet = ButtonCustomVariant::new(cx)
                .color(none)
                .foreground(theme.secondary_foreground)
                .hover_foreground(theme.accent_foreground)
                .hover(none)
                .active(none);
            self.button.custom(quiet)
        } else {
            self.button
        };
        div()
            .relative()
            .flex_none()
            .children(self.is_enabled.then_some(Wash {
                id,
                color,
                held,
                radius,
            }))
            .child(button)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{Context, Modifiers, Render, TestAppContext, point, px};

    use super::*;

    struct Buttons(usize);

    impl Render for Buttons {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.0 += 1;
            div()
                .id("button")
                .relative()
                .m(px(4.))
                .size(px(16.))
                .child(Wash::new(gpui_kit::white(), px(4.)).held(gpui_kit::black()))
        }
    }

    #[gpui_kit::test]
    fn fades_below_the_pointer_and_rests(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Buttons(0));
        let point_at = |cx: &mut gpui_kit::VisualTestContext, x: f32| {
            cx.simulate_mouse_move(point(px(x), px(5.)), None, Modifiers::none());
            cx.run_until_parked();
        };
        // How many frames it takes until nothing asks for another one
        let settle = |cx: &mut gpui_kit::VisualTestContext| {
            for frames in 0..100 {
                cx.executor().advance_clock(Duration::from_millis(10));
                let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
                if asked == 0 {
                    return frames;
                }
            }
            panic!("never rests");
        };
        assert_eq!(settle(cx), 0);
        point_at(cx, 5.);
        let frames = settle(cx);
        assert!((5..=16).contains(&frames), "{frames}");
        // Moving within it changes nothing
        let renders = view.update(cx, |view, _| view.0);
        point_at(cx, 9.);
        assert_eq!(view.update(cx, |view, _| view.0), renders);
        cx.simulate_mouse_down(point(px(9.), px(5.)), MouseButton::Left, Modifiers::none());
        assert!(settle(cx) > 0);
        cx.simulate_mouse_up(point(px(9.), px(5.)), MouseButton::Left, Modifiers::none());
        assert!(settle(cx) > 0);
        point_at(cx, 50.);
        assert!(settle(cx) > 0);

        cx.update(|_, cx| cx.set_reduce_motion(true));
        point_at(cx, 5.);
        assert_eq!(settle(cx), 0);
    }
}
