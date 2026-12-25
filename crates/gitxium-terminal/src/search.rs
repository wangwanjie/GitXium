//! Looking for text in everything that can be scrolled back to. That can be a hundred thousand lines, so it runs
//! outside the UI thread and lets go of the screen again and again.

use std::{ops::Range, sync::atomic::Ordering};

use alacritty_terminal::{
    event::EventListener,
    grid::{Dimensions as _, Scroll},
    index::{Line, Point, Side},
    selection::{Selection, SelectionType},
    term::Term,
};

use crate::{
    lines::{MAX_ROWS, Written},
    session::Background,
};

/// Rows looked through before others get the screen for a moment.
const ROWS_AT_ONCE: i32 = 1000;

/// What is searched for. Capital letters only count when there are any in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Needle {
    chars: Vec<char>,
    exact: bool,
}

fn fold(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

impl Needle {
    pub fn new(text: &str) -> Option<Self> {
        let chars: Vec<char> = text.chars().collect();
        let exact = chars.iter().any(|c| c.is_uppercase());
        (!chars.is_empty()).then_some(Self { chars, exact })
    }

    /// Places in a line, which do not overlap.
    pub fn places(&self, line: &[char]) -> Vec<Range<usize>> {
        let length = self.chars.len();
        let same = |shown: &char, wanted: &char| *shown == *wanted || !self.exact && fold(*shown) == *wanted;
        let mut found = Vec::new();
        let mut at = 0;
        while at + length <= line.len() {
            if line[at..at + length]
                .iter()
                .zip(&self.chars)
                .all(|(a, b)| same(a, b))
            {
                found.push(at..at + length);
                at += length;
            } else {
                at += 1;
            }
        }
        found
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The match that is shown, while it still is one, or else the next older one. For text that is being typed.
    Stay,
    Older,
    Newer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// It is selected and in view.
    Shown,
    Nothing,
    /// Another search has begun, so this one stopped.
    Outdated,
}

impl Background {
    /// Selects the next match and scrolls to it. Goes on at the other end when there is none on the way.
    ///
    /// The match is the selection, because that moves along with the text while a program goes on writing.
    pub fn find(&self, text: &str, step: Step) -> Found {
        let turn = self.0.search.fetch_add(1, Ordering::AcqRel) + 1;
        let Some(needle) = Needle::new(text) else {
            return Found::Nothing;
        };
        let mut place = None;
        let mut rows = 0;
        loop {
            if self.0.search.load(Ordering::Acquire) != turn {
                return Found::Outdated;
            }
            let mut term = self.0.term.lock();
            let mut place_now = place.unwrap_or_else(|| Place::first(&term, step));
            let until = rows + ROWS_AT_ONCE;
            while rows < until {
                let total = term.grid().total_lines() as i32;
                let line = place_now.line(&term);
                place_now.line = line;
                let written = Written::around(term.grid(), line);
                if let Some((start, end)) = place_now.pick(&needle, &written, step) {
                    show(&mut term, start, end);
                    return Found::Shown;
                }
                // Of an endless line only this much is new
                rows += match step {
                    Step::Newer => written.last.0 - line.0 + 1,
                    Step::Older | Step::Stay => line.0 - written.first.0 + 1,
                };
                // The line where it began comes twice: its other half is the last to be looked at
                if rows > total + MAX_ROWS {
                    return Found::Nothing;
                }
                place_now = place_now.next(&term, &written, step);
            }
            place = Some(place_now);
        }
    }
}

/// Where a search has got to.
#[derive(Debug, Clone, Copy)]
struct Place {
    line: Line,
    /// Only matches beyond this one count, in the line where the search began.
    beyond: Option<Point>,
}

impl Place {
    fn first<T: EventListener>(term: &Term<T>, step: Step) -> Self {
        let selected = term
            .selection
            .as_ref()
            .and_then(|selection| selection.to_range(term));
        let shown = -(term.grid().display_offset() as i32);
        match selected {
            Some(range) => Self {
                line: range.start.line,
                beyond: Some(range.start),
            },
            None if step == Step::Newer => Self {
                line: Line(shown),
                beyond: None,
            },
            None => Self {
                line: Line(shown + term.grid().screen_lines() as i32 - 1),
                beyond: None,
            },
        }
    }

    /// The history may have been cleared since.
    fn line<T>(&self, term: &Term<T>) -> Line {
        self.line
            .clamp(term.grid().topmost_line(), term.grid().bottommost_line())
    }

    fn pick(&self, needle: &Needle, written: &Written, step: Step) -> Option<(Point, Point)> {
        let places = needle.places(&written.chars);
        let ahead = |(start, _): &(Point, Point)| match step {
            Step::Newer => start.line >= self.line,
            Step::Older | Step::Stay => start.line <= self.line,
        };
        let mut ends = places.iter().map(|range| written.ends(range)).filter(ahead);
        let beyond = self.beyond;
        match step {
            Step::Newer => ends.find(|(start, _)| beyond.is_none_or(|beyond| *start > beyond)),
            Step::Older => ends.rfind(|(start, _)| beyond.is_none_or(|beyond| *start < beyond)),
            Step::Stay => ends.rfind(|(start, _)| beyond.is_none_or(|beyond| *start <= beyond)),
        }
    }

    fn next<T>(&self, term: &Term<T>, written: &Written, step: Step) -> Self {
        let (top, bottom) = (term.grid().topmost_line(), term.grid().bottommost_line());
        let line = match step {
            Step::Newer if written.last >= bottom => top,
            Step::Newer => written.last + 1,
            _ if written.first <= top => bottom,
            _ => written.first - 1,
        };
        Self { line, beyond: None }
    }
}

fn show<T: EventListener>(term: &mut Term<T>, start: Point, end: Point) {
    let mut selection = Selection::new(SelectionType::Simple, start, Side::Left);
    selection.update(end, Side::Right);
    term.selection = Some(selection);
    let rows = term.grid().screen_lines() as i32;
    let offset = term.grid().display_offset() as i32;
    let row = start.line.0 + offset;
    if row < 0 || end.line.0 + offset >= rows {
        // In the middle, so that the lines around it can be read as well
        term.scroll_display(Scroll::Delta(rows / 2 - row));
    }
}

/// The cells of all matches that are in view, in order.
pub(crate) fn visible<T>(term: &Term<T>, needle: &Needle) -> Vec<Point> {
    let grid = term.grid();
    let mut line = Line(-(grid.display_offset() as i32));
    let end = line + grid.screen_lines();
    let mut cells = Vec::new();
    while line < end {
        let written = Written::around(grid, line);
        for range in needle.places(&written.chars) {
            cells.extend(written.cells(range).iter().copied());
        }
        // Behind an endless line, which is only read in part, the next part begins
        line = written.last.max(line) + 1;
    }
    cells.sort_unstable();
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(needle: &str, line: &str) -> Vec<Range<usize>> {
        let line: Vec<char> = line.chars().collect();
        Needle::new(needle).unwrap().places(&line)
    }

    #[test]
    fn capital_letters_count_only_when_asked_for() {
        assert_eq!(places("err", "Error err ERR"), [0..3, 6..9, 10..13]);
        assert_eq!(places("Err", "Error err Err"), [0..3, 10..13]);
        assert_eq!(places("文", "中文 文"), [1..2, 3..4]);
        assert_eq!(places("aa", "aaaaa"), [0..2, 2..4]);
        assert!(places("long", "lon").is_empty());
        assert!(Needle::new("").is_none());
    }
}
