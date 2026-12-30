//! What is on the screen now, as runs of equally styled text.

use std::ops::Range;

use alacritty_terminal::{
    event::EventListener,
    grid::Dimensions as _,
    index::{Column, Line, Point},
    selection::SelectionRange,
    term::{Term, cell::Flags},
    vte::ansi::{self, CursorShape, NamedColor, Rgb},
};

use crate::search::{Needle, visible};

/// Marks put on one character that are shown. More would only make a tower of ink, and output made of nothing else
/// would keep whoever paints it busy.
const MAX_MARKS: usize = 8;

/// The colors a program can name; the theme decides what they look like.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Named {
    Foreground,
    Background,
    /// The sixteen classic colors: black, red, green, yellow, blue, magenta, cyan, white, then the bright ones.
    Classic(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Color {
    Named(Named),
    /// One of the 256 colors beyond the classic ones. Usually [`fixed`], but made for dark terminals.
    Indexed(u8),
    Exact(Rgb),
}

/// Text of one style. Wide characters and unusual ones get a run of their own, so that a font whose glyphs have
/// another width cannot push the rest of the line out of its columns.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    /// Columns covered.
    pub columns: Range<usize>,
    pub text: String,
    pub color: Color,
    pub background: Color,
    pub bold: bool,
    pub italic: bool,
    pub dim: bool,
    pub underline: bool,
    pub strikeout: bool,
    pub selected: bool,
    /// Part of a match of the search.
    pub found: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Cursor {
    pub row: usize,
    pub column: usize,
    /// Over a wide character it covers two columns.
    pub wide: bool,
    pub shape: CursorShape,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    pub columns: usize,
    pub lines: Vec<Vec<Run>>,
    /// `None` while hidden or scrolled out of view.
    pub cursor: Option<Cursor>,
    /// Lines scrolled back, and lines there are to scroll back to.
    pub offset: usize,
    pub history: usize,
    /// Anywhere, not only in view.
    pub has_selection: bool,
}

impl Frame {
    /// The text of one line without trailing blanks.
    pub fn text(&self, row: usize) -> String {
        let Some(runs) = self.lines.get(row) else {
            return String::new();
        };
        let mut text = String::new();
        let mut column = 0;
        for run in runs {
            text.extend(std::iter::repeat_n(' ', run.columns.start.saturating_sub(column)));
            text.push_str(&run.text);
            column = run.columns.end;
        }
        text.trim_end().to_owned()
    }

    pub fn screen(&self) -> String {
        let lines: Vec<String> = (0..self.lines.len()).map(|row| self.text(row)).collect();
        lines.join("\n").trim_end().to_owned()
    }
}

/// The usual value of one of the 256 colors after the classic ones: a cube of six steps per channel, then shades of
/// gray.
pub fn fixed(index: u8) -> Rgb {
    let step = |value: u8| if value == 0 { 0 } else { 55 + value * 40 };
    if index >= 232 {
        let shade = 8 + (index - 232) * 10;
        return Rgb {
            r: shade,
            g: shade,
            b: shade,
        };
    }
    let index = index.saturating_sub(16);
    Rgb {
        r: step(index / 36),
        g: step(index / 6 % 6),
        b: step(index % 6),
    }
}

fn color(color: ansi::Color, bright: bool) -> Color {
    let classic = |index: u8| Color::Named(Named::Classic(index));
    match color {
        ansi::Color::Spec(rgb) => Color::Exact(rgb),
        // Bold text in one of the first eight colors is bright by convention
        ansi::Color::Indexed(index) if index < 8 && bright => classic(index + 8),
        ansi::Color::Indexed(index) if index < 16 => classic(index),
        ansi::Color::Indexed(index) => Color::Indexed(index),
        ansi::Color::Named(name) => match name {
            NamedColor::Background => Color::Named(Named::Background),
            name if (name as usize) < 8 && bright => classic(name as u8 + 8),
            name if (name as usize) < 16 => classic(name as u8),
            name if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize)
                .contains(&(name as usize)) =>
            {
                classic((name as usize - NamedColor::DimBlack as usize) as u8)
            }
            _ => Color::Named(Named::Foreground),
        },
    }
}

pub(crate) fn frame<T: EventListener>(term: &Term<T>, needle: Option<&Needle>) -> Frame {
    let found = needle.map(|needle| visible(term, needle)).unwrap_or_default();
    let content = term.renderable_content();
    let grid = term.grid();
    let (columns, rows) = (grid.columns(), grid.screen_lines());
    let offset = content.display_offset;
    let selection = content.selection;
    let row_of = |line: Line| {
        usize::try_from(line.0 + offset as i32)
            .ok()
            .filter(|row| *row < rows)
    };

    let mut lines = Vec::with_capacity(rows);
    for row in 0..rows {
        let line = Line(row as i32 - offset as i32);
        lines.push(runs(term, line, selection, &found));
    }
    let cursor = (content.cursor.shape != CursorShape::Hidden)
        .then_some(content.cursor)
        .and_then(|cursor| {
            Some(Cursor {
                row: row_of(cursor.point.line)?,
                column: cursor.point.column.0,
                wide: grid[cursor.point].flags.contains(Flags::WIDE_CHAR),
                shape: cursor.shape,
            })
        });
    Frame {
        columns,
        lines,
        cursor,
        offset,
        history: grid.history_size(),
        has_selection: selection.is_some(),
    }
}

fn runs<T: EventListener>(
    term: &Term<T>,
    line: Line,
    selection: Option<SelectionRange>,
    found: &[Point],
) -> Vec<Run> {
    let row = &term.grid()[line];
    let columns = term.grid().columns();
    let mut runs: Vec<Run> = Vec::new();
    // Whether the last run may grow: runs of a single unusual character may not
    let mut open = false;
    for column in 0..columns {
        let cell = &row[Column(column)];
        let flags = cell.flags;
        if flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            continue;
        }
        let wide = flags.contains(Flags::WIDE_CHAR);
        let selected = selection.is_some_and(|range| range.contains(Point::new(line, Column(column))));
        let bold = flags.contains(Flags::BOLD);
        let (mut front, mut back) = (color(cell.fg, bold), color(cell.bg, false));
        if flags.contains(Flags::INVERSE) {
            std::mem::swap(&mut front, &mut back);
        }
        let hidden = flags.contains(Flags::HIDDEN);
        let shown = if hidden || cell.c == '\t' { ' ' } else { cell.c };
        let mut run = Run {
            columns: column..column + if wide { 2 } else { 1 },
            text: shown.to_string(),
            color: front,
            background: back,
            bold,
            italic: flags.contains(Flags::ITALIC),
            dim: flags.contains(Flags::DIM),
            underline: flags.intersects(Flags::ALL_UNDERLINES),
            strikeout: flags.contains(Flags::STRIKEOUT),
            selected,
            found: found.binary_search(&Point::new(line, Column(column))).is_ok(),
        };
        let marks = cell.zerowidth().filter(|_| !hidden);
        run.text.extend(marks.into_iter().flatten().take(MAX_MARKS));
        let plain = !wide && marks.is_none() && shown.is_ascii();
        match runs.last_mut() {
            Some(last)
                if open
                    && plain
                    && last.columns.end == column
                    && (last.color, last.background) == (run.color, run.background)
                    && (last.bold, last.italic, last.dim) == (run.bold, run.italic, run.dim)
                    && (last.underline, last.strikeout) == (run.underline, run.strikeout)
                    && (last.selected, last.found) == (run.selected, run.found) =>
            {
                last.columns.end = run.columns.end;
                last.text.push_str(&run.text);
            }
            _ => runs.push(run),
        }
        open = plain;
    }
    // Most of a screen is empty, and nothing has to be painted there
    let blank = |run: &Run| {
        run.background == Color::Named(Named::Background)
            && !(run.selected || run.found || run.underline || run.strikeout)
            && run.text.bytes().all(|byte| byte == b' ')
    };
    runs.retain(|run| !blank(run));
    runs
}
