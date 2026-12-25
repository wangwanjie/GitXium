//! What is seen of a session: the frame, scrolling, the selection and links.

use std::sync::atomic::Ordering;

use alacritty_terminal::{
    grid::{Dimensions as _, Scroll},
    index::{Column, Line, Point, Side},
    selection::{Selection, SelectionType},
    term::{Term, TermMode},
};

use crate::{
    frame::{self, Frame},
    links::{self, Link},
    news::{Listener, lock},
    search::Needle,
    session::{Background, Session},
};

impl Background {
    /// All of it, which may be the whole history.
    pub fn selected_text(&self) -> Option<String> {
        let text = self.0.term.lock().selection_to_string()?;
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

    pub fn link_at(&self, spot: Spot) -> Option<Link> {
        let term = self.0.term.lock();
        let (point, _) = Self::point(&term, spot);
        links::at(&term, point)
    }
}
