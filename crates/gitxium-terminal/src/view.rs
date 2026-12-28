//! What is seen of a session: the frame, scrolling, the selection and links.

use std::sync::atomic::Ordering;

use alacritty_terminal::{
    grid::{Dimensions as _, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{Term, TermMode, cell::Flags},
};

use crate::{
    frame::{self, Frame},
    links::{self, Link},
    news::{Listener, lock},
    search::Needle,
    session::{Background, Session},
};

/// Rows copied before others get the screen for a moment.
const ROWS_AT_ONCE: i32 = 1000;

/// What is left to copy. Output moves the text up meanwhile and the selection along with it, so places are kept as
/// their distance from its end.
struct Copying {
    start: Column,
    end: Point,
    /// Rows from the next one to the last.
    left: i32,
}

impl Background {
    /// All of it, which may be the whole history.
    pub fn selected_text(&self) -> Option<String> {
        self.copy_by(ROWS_AT_ONCE)
    }

    fn copy_by(&self, rows: i32) -> Option<String> {
        let mut text = String::new();
        let mut copying: Option<Copying> = None;
        loop {
            let term = self.0.term.lock();
            let selection = term.selection.as_ref();
            let range = selection.and_then(|selection| selection.to_range(&term));
            let now = match (&mut copying, range) {
                (None, None) => return None,
                (None, Some(range)) => copying.insert(Copying {
                    start: range.start.column,
                    end: range.end,
                    left: (range.end.line - range.start.line).0,
                }),
                (Some(copying), range) => {
                    // Without the selection, for example because the user types already, the last place has to do
                    if let Some(range) = range.filter(|range| range.end.column == copying.end.column) {
                        copying.end = range.end;
                    }
                    copying
                }
            };
            let grid = term.grid();
            // The history may have become shorter or been cleared
            let end = Point::new(
                now.end.line.clamp(grid.topmost_line(), grid.bottommost_line()),
                now.end.column.min(grid.last_column()),
            );
            let first = (end.line - now.left).max(grid.topmost_line());
            let start = Point::new(first, now.start.min(grid.last_column()));
            let last = first + (rows - 1);
            if last >= end.line {
                if start <= end {
                    text += &term.bounds_to_string(start, end);
                }
                if matches!(&term.selection, Some(selection) if selection.ty == SelectionType::Lines) {
                    text.push('\n');
                }
                break;
            }
            let edge = &grid[last][grid.last_column()].flags;
            // The library adds the character of the next row to one that ends in such a gap
            let gap = usize::from(edge.contains(Flags::LEADING_WIDE_CHAR_SPACER));
            text += &term.bounds_to_string(start, Point::new(last, grid.last_column() - gap));
            if !edge.contains(Flags::WRAPLINE) {
                text.push('\n');
            }
            now.start = Column(0);
            now.left = (end.line - last).0 - 1;
        }
        Some(text).filter(|text| !text.is_empty())
    }
}

/// How a selection grows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grab {
    Characters,
    Words,
    Lines,
}

/// A place on the screen: a cell and which half of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spot {
    pub column: usize,
    pub row: usize,
    pub right_half: bool,
}

impl Session {
    // ---- The screen ----

    pub fn frame(&self) -> Frame {
        // Before reading: what arrives meanwhile has to be reported again
        self.0.shared.changed.store(false, Ordering::Release);
        let needle = lock(&self.0.needle).clone();
        frame::frame(&self.0.term.lock(), needle.as_ref())
    }

    /// The same without ever waiting long: `None` while many lines are being fitted to another width.
    pub fn frame_now(&self) -> Option<Frame> {
        (!self.is_fitting()).then(|| self.frame())
    }

    pub fn mode(&self) -> TermMode {
        *self.0.term.lock().mode()
    }

    /// Scrolls towards older lines with a positive number.
    pub fn scroll(&self, lines: i32) {
        self.0.term.lock().scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_end(&self, bottom: bool) {
        let scroll = if bottom { Scroll::Bottom } else { Scroll::Top };
        self.0.term.lock().scroll_display(scroll);
    }

    pub fn scroll_page(&self, up: bool) {
        let scroll = if up { Scroll::PageUp } else { Scroll::PageDown };
        self.0.term.lock().scroll_display(scroll);
    }

    /// Forgets everything but the line with the prompt, which moves to the top. A program that fills the screen is
    /// asked to draw it again instead.
    pub fn clear(&self) {
        {
            let mut term = self.0.term.lock();
            term.selection = None;
            if !term.mode().contains(TermMode::ALT_SCREEN) {
                let grid = term.grid_mut();
                let above = grid.cursor.point.line;
                let all = Line(0)..Line(grid.screen_lines() as i32);
                // Clearing by the shell would put the screen into the history
                grid.scroll_up(&all, above.0.max(0) as usize);
                grid.cursor.point.line = Line(0);
                grid.clear_history();
                return;
            }
        }
        self.write(&b"\x0c"[..]);
    }

    // ---- Selection ----

    fn point(term: &Term<Listener>, spot: Spot) -> (Point, Side) {
        let grid = term.grid();
        let row = spot.row.min(grid.screen_lines().saturating_sub(1));
        let line = Line(row as i32 - grid.display_offset() as i32);
        let column = Column(spot.column.min(grid.columns().saturating_sub(1)));
        let side = if spot.right_half { Side::Right } else { Side::Left };
        (Point::new(line, column), side)
    }

    pub fn select(&self, from: Spot, grab: Grab) {
        let mut term = self.0.term.lock();
        let (point, side) = Self::point(&term, from);
        let kind = match grab {
            Grab::Characters => SelectionType::Simple,
            Grab::Words => SelectionType::Semantic,
            Grab::Lines => SelectionType::Lines,
        };
        term.selection = Some(Selection::new(kind, point, side));
    }

    pub fn extend_selection(&self, to: Spot) {
        let mut term = self.0.term.lock();
        let (point, side) = Self::point(&term, to);
        if let Some(selection) = &mut term.selection {
            selection.update(point, side);
        }
    }

    pub fn select_all(&self) {
        let mut term = self.0.term.lock();
        let first = Point::new(Line(-(term.grid().history_size() as i32)), Column(0));
        let last = Point::new(
            Line(term.grid().screen_lines() as i32 - 1),
            Column(term.grid().columns() - 1),
        );
        let mut selection = Selection::new(SelectionType::Simple, first, Side::Left);
        selection.update(last, Side::Right);
        term.selection = Some(selection);
    }

    /// For painting, [`Frame::has_selection`] tells it without waiting.
    pub fn has_selection(&self) -> bool {
        let term = self.0.term.lock();
        let selection = term.selection.as_ref();
        selection.is_some_and(|selection| !selection.is_empty())
    }

    // ---- Searching and links ----

    /// Marks this text wherever it is in view. [`Background::find`] leads from one place to the next.
    pub fn mark(&self, text: &str) {
        *lock(&self.0.needle) = Needle::new(text);
    }

    /// `None` as well while the screen is being fitted to another width, which moves everything.
    pub fn link_at(&self, spot: Spot) -> Option<Link> {
        if self.is_fitting() {
            return None;
        }
        let term = self.0.term.lock();
        let (point, _) = Self::point(&term, spot);
        links::at(&term, point)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::{
        sync::{atomic::Ordering, mpsc::channel},
        time::{Duration, Instant},
    };

    use alacritty_terminal::grid::Dimensions as _;

    use crate::{Options, Session, Size, Spot};

    fn showing(text: &str, columns: u16) -> (Session, tempfile::TempDir) {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join("text"), text).unwrap();
        let mut options = Options::new(folder.path());
        options.size = Size {
            columns,
            ..Size::default()
        };
        options.program = Some((
            "/bin/sh".into(),
            vec!["-c".into(), "cat text; printf Fin; sleep 60".into()],
        ));
        let session = Session::open(options, |_| {}).unwrap();
        let start = Instant::now();
        while !session.frame().screen().replace('\n', "").ends_with("Fin") {
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(5));
        }
        (session, folder)
    }

    #[test]
    fn painting_does_not_wait_while_lines_are_fitted() {
        let (session, _folder) = showing("https://a.example/ ", 80);
        let term = session.0.term.clone();
        session.0.fitting.fetch_add(1, Ordering::AcqRel);
        let held = term.lock();
        let (sender, done) = channel();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let spot = Spot {
                    column: 0,
                    row: 0,
                    right_half: false,
                };
                let _ = sender.send((session.frame_now(), session.link_at(spot)));
            });
            let answer = done.recv_timeout(Duration::from_secs(2));
            drop(held);
            assert_eq!(answer, Ok((None, None)));
        });
    }

    #[test]
    fn copying_in_pieces_gives_the_same_text() {
        let mut text = String::new();
        for ix in 0..700 {
            text.push_str(&format!("{ix} 中文 e\u{301} {}\n", "宽x".repeat(ix % 40)));
            if ix % 7 == 0 {
                text.push_str("\n\n   \n");
            }
        }
        text.push_str(&"长".repeat(9000));
        // Wide characters leave a gap at the end of every row
        let (session, _folder) = showing(&text, 41);
        session.select_all();
        let whole = session.0.term.lock().selection_to_string();
        assert!(session.0.term.lock().grid().total_lines() > 1000);
        for rows in [1, 2, 3, 100, 100_000] {
            assert_eq!(session.background().copy_by(rows), whole, "{rows}");
        }
        session.0.term.lock().selection = None;
        assert_eq!(session.background().selected_text(), None);
    }
}
