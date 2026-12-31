//! What moves when something is opened or closed in a list: the arrow turns, and the rows that were hidden come in.

use std::{cell::Cell, f32::consts::FRAC_PI_2, ops::Range};

use gpui_kit::{
    AnyElement, App, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window,
    base::motion::{Transition, TransitionState, transition},
    component::{Icon, Sizable as _},
    div, px, radians,
};

use crate::{icons::IconName, motion};

/// How far below the row above it a row starts.
const RISE: f32 = 6.;

/// The arrow in front of something that opens. `key` names it in its list, so that it goes on turning when the rows
/// above it change.
pub fn arrow(key: &str, open: bool, window: &mut Window, cx: &mut App) -> Icon {
    let id = SharedString::from(format!("arrow:{key}"));
    let target = if open { FRAC_PI_2 } else { 0. };
    let angle = transition(id, target, Transition::new(motion::SLIDE), window, cx);
    Icon::new(IconName::ChevronRight).xsmall().rotate(radians(angle))
}

/// The rows that are new in a list where something was opened. They are in one piece.
pub fn added(before: usize, after: usize, is_same: impl Fn(usize, usize) -> bool) -> Range<usize> {
    if after <= before {
        return 0..0;
    }
    let start = (0..before).take_while(|ix| is_same(*ix, *ix)).count();
    start..start + (after - before)
}

/// Rows on their way in.
#[derive(Default)]
pub struct Entrance {
    rows: Range<usize>,
    progress: TransitionState<f32>,
    begun: Cell<bool>,
}

impl Entrance {
    pub fn of(rows: Range<usize>) -> Self {
        Self {
            rows,
            ..Self::default()
        }
    }

    /// Lets a row fade in at its place if it is one of the new ones.
    pub fn apply(&self, ix: usize, row: AnyElement, window: &mut Window, cx: &mut App) -> AnyElement {
        if !self.rows.contains(&ix) {
            return row;
        }
        let policy = || Transition::new(motion::SLIDE);
        if !self.begun.replace(true) {
            self.progress.sample(0., policy(), window, cx);
        }
        let progress = self.progress.sample(1., policy(), window, cx).value;
        if progress >= 1. {
            return row;
        }
        div()
            .relative()
            .w_full()
            .top(px(-RISE * (1. - progress)))
            .opacity(progress)
            .child(row)
            .into_any_element()
    }

    #[cfg(test)]
    pub fn rows(&self) -> Range<usize> {
        self.rows.clone()
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{
        AppContext as _, Context, IntoElement, Render, TestAppContext, point, size, test::TestWindowExt as _,
    };

    use super::*;

    #[test]
    fn finds_the_rows_that_were_opened() {
        let compare = |before: &str, after: &str| {
            let (one, two) = (before.as_bytes(), after.as_bytes());
            added(one.len(), two.len(), |ix, other| one[ix] == two[other])
        };
        assert_eq!(compare("abc", "abxyc"), 2..4);
        assert_eq!(compare("abc", "abcxy"), 3..5);
        assert_eq!(compare("", "ab"), 0..2);
        assert!(compare("abxyc", "abc").is_empty());
        assert!(compare("abc", "abc").is_empty());
    }

    struct List(Entrance);

    impl Render for List {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            use gpui_kit::{InteractiveElement as _, TestSupportExt as _};
            let row = div().id("row").test_support().h(px(20.)).into_any_element();
            div().size(px(100.)).child(self.0.apply(0, row, window, cx))
        }
    }

    fn top_of_first_frame(reduced: bool, cx: &mut TestAppContext) -> gpui_kit::Pixels {
        cx.update(|cx| cx.set_reduce_motion(reduced));
        let window = cx.open_window(size(px(100.), px(100.)), |_, _| List(Entrance::of(0..1)));
        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);
            window.find("row").bounds().origin
        })
        .unwrap()
        .y - point(px(0.), px(0.)).y
    }

    #[gpui_kit::test]
    fn rows_rise_into_place_unless_motion_is_reduced(cx: &mut TestAppContext) {
        assert!(top_of_first_frame(false, cx) < px(0.));
        assert_eq!(top_of_first_frame(true, cx), px(0.));
    }
}
