//! The fill of the one item that is chosen among several, such as the open tab. It slides to the next one instead of
//! jumping there.
//!
//! The chosen item carries `Mark::spot`, and `Mark::layer` goes behind all of them. The item reports where it is while
//! the window is laid out, so the mark keeps to it while it is scrolled or changes its width.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, BorderStyle, Bounds, BoxShadow, ContentMask, Corners, Edges, ElementId, Hsla, IntoElement, Pixels,
    Styled as _, Window, base::motion::Interpolate as _, canvas, px, quad, transparent_black,
};

use crate::motion::{self, Run};

#[derive(Clone)]
struct Spot {
    key: ElementId,
    bounds: Bounds<Pixels>,
    /// What of the window the item may be seen in.
    mask: Bounds<Pixels>,
}

struct State {
    /// The chosen item of the frame being drawn.
    spot: Option<Spot>,
    /// What the mark is on, or on its way to.
    current: Option<ElementId>,
    /// Where it started from.
    from: Option<Spot>,
    /// Where it was painted last.
    shown: Option<Spot>,
    run: Run,
}

impl Default for State {
    fn default() -> Self {
        Self {
            spot: None,
            current: None,
            from: None,
            shown: None,
            run: Run::finished(),
        }
    }
}

/// What the mark looks like.
pub struct Look {
    pub fill: Hsla,
    pub border: Option<Hsla>,
    pub shadows: Vec<BoxShadow>,
    pub radius: Pixels,
}

/// Belongs to one group of items. Clones share the mark.
#[derive(Clone, Default)]
pub struct Mark(Rc<RefCell<State>>);

impl Mark {
    /// A child for the chosen item, which must be positioned.
    pub fn spot<K: Into<ElementId>>(&self, key: K) -> impl IntoElement + use<K> {
        let (state, key) = (self.0.clone(), key.into());
        canvas(
            move |bounds, window, _| {
                let mask = window.content_mask().bounds;
                state.borrow_mut().spot = Some(Spot { key, bounds, mask });
            },
            |_, _, _, _| {},
        )
        .absolute()
        // Over the border of the item as well
        .top(px(-1.))
        .left(px(-1.))
        .right(px(-1.))
        .bottom(px(-1.))
    }

    /// The mark itself. Goes into the parent of the items, in front of them in the order of children, so that it is
    /// painted below them.
    pub fn layer(&self, look: Look) -> impl IntoElement + use<> {
        let (laid_out, painted) = (self.0.clone(), self.0.clone());
        canvas(
            // Before the items, which come later in the order of children
            move |_, _, _| laid_out.borrow_mut().spot = None,
            move |_, _, window, cx| paint(&mut painted.borrow_mut(), look, window, cx),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Where the mark was painted last, for tests.
    #[cfg(test)]
    pub fn shown(&self) -> Option<Bounds<Pixels>> {
        self.0.borrow().shown.as_ref().map(|spot| spot.bounds)
    }
}

fn paint(state: &mut State, look: Look, window: &mut Window, cx: &mut App) {
    let Some(spot) = state.spot.take() else {
        // Nothing is chosen, so the next one does not have to be reached from here
        *state = State::default();
        return;
    };
    if state.current.as_ref() != Some(&spot.key) {
        state.current = Some(spot.key.clone());
        state.from = state.shown.take();
        if state.from.is_some() {
            state.run = Run::default();
        }
    }
    let progress = state.run.sample(motion::SLIDE, window, cx);
    if progress >= 1. {
        state.from = None;
    }
    let (bounds, mask) = match &state.from {
        // On the way it may leave the part that is scrolled and enter it again
        Some(from) => (
            from.bounds.interpolate(&spot.bounds, progress),
            from.mask.union(&spot.mask),
        ),
        None => (spot.bounds, spot.mask),
    };
    state.shown = Some(Spot { bounds, ..spot });
    let corners = Corners::all(look.radius);
    let border = look.border.map_or(px(0.), |_| px(1.));
    window.with_content_mask(Some(ContentMask { bounds: mask }), |window| {
        window.paint_drop_shadows(bounds, corners, &look.shadows);
        window.paint_quad(quad(
            bounds,
            corners,
            look.fill,
            Edges::all(border),
            look.border.unwrap_or(transparent_black()),
            BorderStyle::Solid,
        ));
    });
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gpui_kit::{Context, ParentElement as _, Render, TestAppContext, div, prelude::FluentBuilder as _};

    use super::*;

    struct Items {
        mark: Mark,
        chosen: Option<usize>,
        renders: usize,
    }

    impl Render for Items {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let look = Look {
                fill: gpui_kit::black(),
                border: None,
                shadows: Vec::new(),
                radius: px(4.),
            };
            div()
                .relative()
                .child(self.mark.layer(look))
                .children((0..3).map(|ix| {
                    div()
                        .relative()
                        .h(px(20.))
                        .w(px(100.))
                        .when(self.chosen == Some(ix), |this| this.child(self.mark.spot(ix)))
                }))
        }
    }

    #[gpui_kit::test]
    fn slides_to_the_next_item_and_rests_there(cx: &mut TestAppContext) {
        let mark = Mark::default();
        let (view, cx) = cx.add_window_view(|_, _| Items {
            mark: mark.clone(),
            chosen: Some(0),
            renders: 0,
        });
        let top = || f32::from(mark.shown().unwrap().top());
        assert_eq!(top(), -1.);
        let step = |cx: &mut gpui_kit::VisualTestContext, millis: u64| {
            cx.executor().advance_clock(Duration::from_millis(millis));
            let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
            cx.run_until_parked();
            asked
        };
        let choose = |cx: &mut gpui_kit::VisualTestContext, ix: Option<usize>| {
            view.update(cx, |view, cx| {
                view.chosen = ix;
                cx.notify();
            });
            cx.run_until_parked();
        };
        assert_eq!(step(cx, 1000), 0);

        choose(cx, Some(2));
        assert!(step(cx, 40) > 0);
        let halfway = top();
        assert!(halfway > 0. && halfway < 39., "{halfway}");
        // Turns around from where it is
        choose(cx, Some(0));
        assert!((top() - halfway).abs() < 8., "{} {halfway}", top());
        while step(cx, 20) > 0 {}
        assert_eq!(top(), -1.);
        // Nothing is drawn any more once it has arrived
        let renders = view.update(cx, |view, _| view.renders);
        for _ in 0..5 {
            assert_eq!(step(cx, 100), 0);
        }
        assert_eq!(view.update(cx, |view, _| view.renders), renders);

        cx.update(|_, cx| cx.set_reduce_motion(true));
        choose(cx, Some(1));
        assert_eq!(top(), 19.);
        assert_eq!(step(cx, 20), 0);

        // From nothing it does not slide
        cx.update(|_, cx| cx.set_reduce_motion(false));
        choose(cx, None);
        assert!(mark.shown().is_none());
        choose(cx, Some(2));
        assert_eq!(top(), 39.);
    }
}
