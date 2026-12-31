//! The highlight below the pointer in a list. It slides from row to row instead of jumping, fades in where the pointer
//! enters the list and fades out where it leaves.
//!
//! Every row that can be pointed at carries `Glide::row`, and `Glide::layer` goes behind the list. Rows report where
//! they are while the window is laid out, so the layer knows the current frame when it is painted, whatever the height
//! of the rows and however far the list is scrolled.

use std::{cell::RefCell, rc::Rc};

use gpui_kit::{
    App, Bounds, Div, ElementId, Hitbox, HitboxBehavior, Hsla, IntoElement, MouseMoveEvent,
    ParentElement as _, Pixels, Styled as _, Window,
    base::motion::{Transition, TransitionState},
    canvas,
    component::ActiveTheme as _,
    div, fill, point, px,
};

use crate::motion;

#[derive(Clone)]
struct Row {
    key: ElementId,
    bounds: Bounds<Pixels>,
}

#[derive(Default)]
struct State {
    /// The rows of the frame being drawn.
    rows: Vec<Row>,
    /// What the highlight is on, or was on last while it fades out.
    current: Option<Row>,
    /// Whether the pointer is on a row, as of the last frame.
    is_over: bool,
    top: TransitionState<Pixels>,
    height: TransitionState<Pixels>,
    strength: TransitionState<f32>,
}

impl State {
    fn row_at(&self, y: Pixels) -> Option<Row> {
        self.rows
            .iter()
            .find(|row| row.bounds.top() <= y && y < row.bounds.bottom())
            .cloned()
    }

    /// Decides where the highlight goes. It starts over in place, without sliding, where it was not visible before and
    /// where the row itself has moved, as when scrolling.
    fn aim(&mut self, over: Option<Row>) {
        self.is_over = over.is_some();
        let Some(next) = over else {
            // Fades out with its row, unless that has left the screen
            if let Some(current) = &mut self.current
                && let Some(row) = self.rows.iter().find(|row| row.key == current.key)
                && row.bounds != current.bounds
            {
                *current = row.clone();
                self.restart();
            }
            return;
        };
        let stays = self.current.as_ref().is_some_and(|current| {
            let before = self.rows.iter().find(|row| row.key == current.key);
            before.is_some_and(|row| row.bounds == current.bounds)
        });
        if !stays {
            self.restart();
        }
        self.current = Some(next);
    }

    /// The next sample is taken as it is.
    fn restart(&mut self) {
        self.top = TransitionState::default();
        self.height = TransitionState::default();
    }
}

/// Belongs to one list. Clones share the highlight.
#[derive(Clone, Default)]
pub struct Glide(Rc<RefCell<State>>);

impl Glide {
    /// A child for a row, which must be positioned. Leave it out where nothing should light up, such as a heading or a
    /// row that is selected.
    pub fn row(&self, key: ElementId) -> impl IntoElement + use<> {
        let state = self.0.clone();
        canvas(
            move |bounds, _, _| state.borrow_mut().rows.push(Row { key, bounds }),
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The highlight itself. Goes into a positioned parent, in front of the list in the order of children, so that it
    /// is painted below the rows.
    pub fn layer(&self, color: Hsla, radius: Pixels) -> impl IntoElement + use<> {
        let state = self.0.clone();
        let laid_out = self.0.clone();
        canvas(
            move |bounds, window, _| {
                // Before the rows, which come later in the order of children
                laid_out.borrow_mut().rows.clear();
                window.insert_hitbox(bounds, HitboxBehavior::Normal)
            },
            move |area, hitbox, window, cx| paint(&state, area, &hitbox, color, radius, window, cx),
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// The highlight behind a list that fills its place, in the color of the theme.
    pub fn behind(&self, list: impl IntoElement, radius: Pixels, cx: &App) -> Div {
        div()
            .relative()
            .size_full()
            .child(self.layer(cx.theme().list_hover, radius))
            .child(list.into_any_element())
    }

    /// Where the highlight is going, for tests.
    #[cfg(test)]
    pub fn target(&self) -> Option<ElementId> {
        let state = self.0.borrow();
        state
            .current
            .as_ref()
            .filter(|_| state.is_over)
            .map(|row| row.key.clone())
    }
}

fn paint(
    state: &Rc<RefCell<State>>,
    area: Bounds<Pixels>,
    hitbox: &Hitbox,
    color: Hsla,
    radius: Pixels,
    window: &mut Window,
    cx: &mut App,
) {
    let over = |state: &State, window: &Window| {
        let y = window.mouse_position().y;
        hitbox.is_hovered(window).then(|| state.row_at(y)).flatten()
    };
    {
        let mut state = state.borrow_mut();
        let was_visible = state.is_over;
        let row = over(&state, window);
        state.aim(row);
        let strength = state
            .strength
            .sample(if state.is_over { 1. } else { 0. }, fade(), window, cx)
            .value;
        if !was_visible && state.is_over && strength <= 0. {
            // Nothing was to be seen, so it appears where the pointer is
            state.restart();
        }
        if let Some(row) = state.current.clone() {
            let top = state.top.sample(row.bounds.top(), slide(), window, cx).value;
            let height = state
                .height
                .sample(row.bounds.size.height, slide(), window, cx)
                .value;
            if strength > 0. {
                let bounds = Bounds::new(
                    point(row.bounds.left(), top),
                    gpui_kit::size(row.bounds.size.width, height.max(px(0.))),
                );
                window.with_content_mask(Some(gpui_kit::ContentMask { bounds: area }), |window| {
                    window.paint_quad(fill(bounds, color.opacity(strength)).corner_radii(radius));
                });
            }
            if strength <= 0. && !state.is_over {
                state.current = None;
            }
        }
    }
    let (state, hitbox) = (state.clone(), hitbox.clone());
    let view = window.current_view();
    window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
        if !phase.bubble() {
            return;
        }
        let y = window.mouse_position().y;
        let state = state.borrow();
        let over = hitbox.is_hovered(window).then(|| state.row_at(y)).flatten();
        let lit = state.current.as_ref().filter(|_| state.is_over);
        if over.as_ref().map(|row| &row.key) != lit.map(|row| &row.key) {
            cx.notify(view);
        }
    });
}

fn slide() -> Transition {
    Transition::new(motion::SLIDE)
}

fn fade() -> Transition {
    Transition::new(motion::FADE)
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Context, Modifiers, Render, TestAppContext};

    use super::*;

    fn row(key: usize, top: f32) -> Row {
        Row {
            key: key.into(),
            bounds: Bounds::new(point(px(0.), px(top)), gpui_kit::size(px(100.), px(20.))),
        }
    }

    fn state(rows: &[Row]) -> State {
        State {
            rows: rows.to_vec(),
            ..State::default()
        }
    }

    #[test]
    fn finds_the_row_below_the_pointer() {
        let state = state(&[row(0, 0.), row(1, 20.), row(3, 60.)]);
        assert_eq!(state.row_at(px(19.)).unwrap().key, 0.into());
        assert_eq!(state.row_at(px(20.)).unwrap().key, 1.into());
        // A heading in between does not light up, neither does what is outside
        assert!(state.row_at(px(45.)).is_none());
        assert!(state.row_at(px(80.)).is_none());
    }

    #[test]
    fn stays_on_the_last_row_to_fade_out() {
        let mut state = state(&[row(0, 0.), row(1, 20.)]);
        state.aim(Some(row(1, 20.)));
        assert!(state.is_over);
        state.aim(None);
        assert!(!state.is_over);
        assert_eq!(state.current.unwrap().key, 1.into());
    }

    #[test]
    fn follows_its_row_when_the_list_scrolls_while_fading() {
        let mut state = state(&[row(0, 0.), row(1, 20.)]);
        state.aim(Some(row(1, 20.)));
        state.rows = vec![row(0, -10.), row(1, 10.)];
        state.aim(None);
        assert_eq!(state.current.unwrap().bounds.top(), px(10.));
    }

    struct List(Glide);

    impl Render for List {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let row = |ix: usize| div().relative().h(px(20.)).w_full().child(self.0.row(ix.into()));
            div()
                .size_full()
                .relative()
                .child(self.0.layer(gpui_kit::black(), px(4.)))
                .child(row(0))
                // Without a mark, as a heading would be
                .child(div().h(px(20.)).w_full())
                .child(row(2))
        }
    }

    #[gpui_kit::test]
    fn follows_the_pointer_in_a_window(cx: &mut TestAppContext) {
        let glide = Glide::default();
        let (_, cx) = cx.add_window_view(|_, _| List(glide.clone()));
        let mut point_at = |y: f32| {
            cx.simulate_mouse_move(point(px(10.), px(y)), None, Modifiers::none());
            cx.run_until_parked();
            glide.target()
        };
        assert_eq!(point_at(10.), Some(0.into()));
        assert_eq!(point_at(30.), None);
        assert_eq!(point_at(50.), Some(2.into()));
        assert_eq!(point_at(500.), None);
    }
}
