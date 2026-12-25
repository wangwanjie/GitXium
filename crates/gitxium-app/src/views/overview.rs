//! A narrow map of a whole text: where something is and what part is on screen. A click goes there.

use std::{cell::Cell, ops::Range, rc::Rc};

use gpui_kit::{
    App, Bounds, Hsla, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _,
    Pixels, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, canvas,
    component::ActiveTheme as _, div, fill, point, px, size,
};

const WIDTH: f32 = 12.;
/// Draws the map. `here` is what is on screen; `go` gets the place of a click from 0 to 1.
pub fn strip<F: Fn(f32, &mut Window, &mut App) + 'static>(
    id: &'static str,
    label: String,
    marks: Vec<(Range<f32>, Hsla)>,
    here: Option<Range<f32>>,
    known: Rc<Cell<Bounds<Pixels>>>,
    go: F,
    cx: &App,
) -> impl IntoElement + use<F> {
    let theme = cx.theme();
    let here_color = theme.muted_foreground.opacity(0.5);
    let measured = known.clone();
    div()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::Navigation)
        .aria_label(label)
        .w(px(WIDTH))
        .h_full()
        .flex_none()
        .border_l_1()
        .border_color(theme.border)
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
            let bounds = known.get();
            if bounds.size.height > px(0.) {
                go(
                    (event.position.y - bounds.origin.y) / bounds.size.height,
                    window,
                    cx,
                );
            }
        })
        .child(
            canvas(
                move |bounds, _, _| measured.set(bounds),
                move |bounds, (), window, _| {
                    let height = bounds.size.height;
                    let here = here.iter().map(|place| (place, here_color));
                    for (place, color) in marks.iter().map(|(place, color)| (place, *color)).chain(here) {
                        let origin = point(bounds.origin.x + px(2.), bounds.origin.y + height * place.start);
                        let size = size(px(WIDTH - 5.), (height * (place.end - place.start)).max(px(2.)));
                        window.paint_quad(fill(Bounds::new(origin, size), color));
                    }
                },
            )
            .size_full(),
        )
}
