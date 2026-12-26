//! Keeps prompts in one piece when the screen gets narrower.
//!
//! Many prompts have a line above the input that is filled up to the right edge. Narrower, that line would be wrapped
//! and take one more row. Shells do not know: to draw the prompt again they go up by the rows it had before, so every
//! step of making the text larger would leave another row behind and push the prompt down the screen.

use alacritty_terminal::{
    event::EventListener,
    grid::Dimensions as _,
    index::{Column, Line},
    term::{
        Term, TermMode,
        cell::{Cell, Flags},
    },
};

/// Rows above the input that can belong to a prompt.
const MAX_ROWS: usize = 4;
/// Prompts leave some columns free at the right edge, so that nothing wraps.
const FREE: usize = 2;

/// Cuts the filled lines right above the cursor to a smaller width, if a line editor is waiting for input there. It
/// draws them again as soon as it hears about the new width.
pub(crate) fn cut_rules<T: EventListener>(term: &mut Term<T>, columns: usize) {
    let before = term.columns();
    let mode = *term.mode();
    // Line editors turn this on for as long as they wait. Programs that fill the screen draw all of it again
    if columns >= before || !mode.contains(TermMode::BRACKETED_PASTE) || mode.contains(TermMode::ALT_SCREEN) {
        return;
    }
    let grid = term.grid_mut();
    let mut line = grid.cursor.point.line;
    let last = Column(before - 1);
    let wrapped = |line: Line, grid: &alacritty_terminal::grid::Grid<Cell>| {
        grid[line][last].flags.contains(Flags::WRAPLINE)
    };
    // What is typed may already take several rows
    while line > Line(0) && wrapped(line - 1, grid) {
        line -= 1;
    }
    for _ in 0..MAX_ROWS {
        if line <= Line(0) {
            return;
        }
        line -= 1;
        // A line that goes on in the next row is output
        if wrapped(line, grid) {
            return;
        }
        let row = &mut grid[line];
        let is_blank = |cell: &Cell| cell.c == ' ' || cell.c == '\t';
        let used = (0..before)
            .rev()
            .find(|column| !is_blank(&row[Column(*column)]))
            .map_or(0, |column| column + 1);
        if used + FREE < before {
            return;
        }
        // Half of a wide character would be left otherwise
        let end = if row[Column(columns)].flags.contains(Flags::WIDE_CHAR_SPACER) {
            columns - 1
        } else {
            columns
        };
        for column in end..before {
            row[Column(column)] = Cell::default();
        }
    }
}
