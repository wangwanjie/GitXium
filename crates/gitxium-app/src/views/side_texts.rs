//! Texts next to each other that scroll together, with blank rows that keep lines level which belong together.

use std::{cell::RefCell, ops::Range, rc::Rc};

use gpui_kit::{
    App, Entity,
    component::{
        ActiveTheme as _,
        input::{EditorState, Spacer, SpacerProvider},
    },
};

/// Blank rows above a line, in order.
pub type Pads = Rc<RefCell<Vec<(usize, usize)>>>;

/// Shows the blank rows of one text.
pub struct Blank(pub Pads);

impl SpacerProvider for Blank {
    fn spacers(&self, lines: Range<usize>, cx: &App) -> Vec<Spacer> {
        let color = cx.theme().muted.opacity(0.6);
        let pads = self.0.borrow();
        let first = pads.partition_point(|(line, _)| *line < lines.start);
        pads[first..]
            .iter()
            .take_while(|(line, _)| *line < lines.end)
            .map(|(line, rows)| Spacer::above(*line, *rows).with_background(color))
            .collect()
    }
}

/// Where the blank rows go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Level<const N: usize> {
    /// For each text, the blank rows above which line.
    pub pads: [Vec<(usize, usize)>; N],
    /// The row on screen, counted from the top of the texts, on which each place begins in all of them.
    pub tops: Vec<usize>,
}

/// The blank rows each text needs, so that the places begin and end level. The number of lines of all texts is given with
/// the places in them.
pub fn level<const N: usize>(texts: [(&[Range<usize>], usize); N]) -> Level<N> {
    let mut pads: [Vec<(usize, usize)>; N] = std::array::from_fn(|_| vec![]);
    let mut tops = vec![];
    let mut added = [0; N];
    let count = texts.iter().map(|(places, _)| places.len()).min().unwrap_or(0);
    for place in 0..count {
        for at_end in [false, true] {
            let lines = texts.map(|(places, _)| {
                let place = &places[place];
                if at_end { place.end } else { place.start }
            });
            let lowest = (0..N).map(|text| lines[text] + added[text]).max().unwrap_or(0);
            if !at_end {
                tops.push(lowest);
            }
            for text in 0..N {
                let missing = lowest - lines[text] - added[text];
                if missing == 0 {
                    continue;
                }
                added[text] += missing;
                // Past the last line no row would be shown
                let line = lines[text].min(texts[text].1.saturating_sub(1));
                match pads[text].last_mut() {
                    Some((last, rows)) if *last == line => *rows += missing,
                    _ => pads[text].push((line, missing)),
                }
            }
        }
    }
    Level { pads, tops }
}

/// Keeps the scroll position of several texts the same.
#[derive(Debug)]
pub struct Linked<const N: usize> {
    /// Where each text is, or is on its way to.
    scrolled: [f64; N],
    /// Texts that were sent somewhere, and what they told before. They go on telling that until they are laid out again,
    /// which must not be taken for scrolling back.
    leaving: [Option<f64>; N],
}

impl<const N: usize> Default for Linked<N> {
    fn default() -> Self {
        Self {
            scrolled: [0.; N],
            leaving: [None; N],
        }
    }
}

fn is_same(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.5
}

impl<const N: usize> Linked<N> {
    /// One of the texts was notified; the others go where it is. Returns its new position if it was scrolled at all.
    pub fn follow(&mut self, texts: [&Entity<EditorState>; N], moved: usize, cx: &mut App) -> Option<f64> {
        let now = self.arrive(moved, texts[moved].read(cx).scroll_y_f64())?;
        self.scroll_to(texts, now, cx);
        Some(now)
    }

    /// Takes note of a position a text tells. Returns it when the user scrolled there.
    fn arrive(&mut self, text: usize, now: f64) -> Option<f64> {
        if self.leaving[text].is_some_and(|before| is_same(before, now)) {
            return None;
        }
        self.leaving[text] = None;
        if is_same(now, self.scrolled[text]) {
            return None;
        }
        self.scrolled[text] = now;
        Some(now)
    }

    /// Sends all texts that are elsewhere to a position.
    pub fn scroll_to(&mut self, texts: [&Entity<EditorState>; N], y: f64, cx: &mut App) {
        for (ix, text) in texts.into_iter().enumerate() {
            let before = text.read(cx).scroll_y_f64();
            if is_same(self.scrolled[ix], y) && is_same(before, y) {
                continue;
            }
            self.scrolled[ix] = y;
            self.leaving[ix] = (!is_same(before, y)).then_some(before);
            text.update(cx, |editor, cx| editor.set_scroll_y_f64(y, cx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_begin_and_end_on_the_same_row() {
        let ours = [2..3, 6..6];
        let result = [4..9, 13..14];
        let theirs = [1..5, 5..6];
        let Level { pads, tops } = level([(&ours, 8), (&result, 20), (&theirs, 7)]);
        let shown = |line: usize, text: usize| {
            let above: usize = pads[text]
                .iter()
                .filter(|(at, _)| *at <= line)
                .map(|(_, rows)| rows)
                .sum();
            line + above
        };
        // An empty place shares its row with whatever follows, so only places with lines can be compared
        let starts = [
            shown(ours[0].start, 0),
            shown(result[0].start, 1),
            shown(theirs[0].start, 2),
        ];
        assert_eq!(starts, [4, 4, 4]);
        assert_eq!(tops, [4, 13]);
        assert_eq!(shown(14, 1), 14);
        assert_eq!(pads[1], []);
        // Without places nothing is moved
        let none = level([(&ours, 8), (&[], 20), (&theirs, 7)]);
        assert!(none.tops.is_empty() && none.pads.iter().all(Vec::is_empty));
    }

    #[test]
    fn a_text_on_its_way_is_not_taken_for_one_that_was_scrolled() {
        let mut linked = Linked::<2>::default();
        assert_eq!(linked.arrive(0, -100.), Some(-100.));
        // The other one was sent after it and still tells where it was
        linked.scrolled[1] = -100.;
        linked.leaving[1] = Some(0.);
        assert_eq!(linked.arrive(1, 0.), None);
        assert_eq!(linked.arrive(1, -100.), None);
        // Now it is there, so going back is a wish
        assert_eq!(linked.arrive(1, 0.), Some(0.));
    }
}
