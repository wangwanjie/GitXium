//! A narrow map of a whole text: where something is and what part is on screen. A click goes there.

use std::{cell::Cell, ops::Range, rc::Rc};

use gpui_kit::{
    App, Bounds, Hsla, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, ParentElement as _,
    Pixels, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window, canvas,
    component::ActiveTheme as _, div, fill, point, px, size,
};

const WIDTH: f32 = 12.;
/// More stretches than this could not be told apart on screen.
pub const MAX_MARKS: usize = 500;

/// Stretches from 0 at the top to 1 at the bottom, rounded outwards to what can be told apart. Those that would lie on
/// each other become one.
pub struct Marks<T> {
    total: usize,
    pub all: Vec<(Range<f32>, T)>,
}

impl<T> Marks<T> {
    /// `total` is the number of rows.
    pub fn new(total: usize) -> Self {
        Self {
            total: total.max(1),
            all: vec![],
        }
    }

    /// Adds rows below all others. `join` puts it into a mark that covers the same place already.
    pub fn add(&mut self, rows: Range<usize>, mark: T, join: impl FnOnce(&mut T, T)) {
        let step = (rows.start * MAX_MARKS / self.total) as f32 / MAX_MARKS as f32;
        let end = (rows.end as f32 / self.total as f32).max(step + 1. / MAX_MARKS as f32);
        match self.all.last_mut().filter(|(last, _)| last.end >= step) {
            Some((last, known)) => {
                last.end = last.end.max(end);
                join(known, mark);
            }
            None => self.all.push((step..end, mark)),
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_stretches_become_one() {
        let mut marks = Marks::new(100_000);
        for row in 0..1_000 {
            marks.add(row..row + 1, 1, |all, one| *all += one);
        }
        marks.add(50_000..50_001, 1, |all, one| *all += one);
        assert_eq!(marks.all.len(), 2);
        assert_eq!(marks.all[0].1, 1_000);
        // A single line stays visible
        assert!(marks.all[1].0.end - marks.all[1].0.start >= 0.9 / MAX_MARKS as f32);
    }
}
