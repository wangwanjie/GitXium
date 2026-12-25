//! Lines as programs wrote them. The screen breaks long ones, but searching and finding links needs the whole text.

use std::ops::Range;

use alacritty_terminal::{
    grid::{Dimensions as _, Grid},
    index::{Column, Line, Point},
    term::cell::{Cell, Flags},
};

/// Rows taken as one line at most. Output without any line end would otherwise be a single line as long as the
/// whole history.
pub(crate) const MAX_ROWS: i32 = 256;

/// Characters of one line with the cell each of them is in.
#[derive(Debug, Default)]
pub(crate) struct Written {
    pub chars: Vec<char>,
    cells: Vec<Point>,
    /// The first and the last row.
    pub first: Line,
    pub last: Line,
}

fn goes_on(grid: &Grid<Cell>, line: Line) -> bool {
    grid[line][grid.last_column()].flags.contains(Flags::WRAPLINE)
}

impl Written {
    /// Reads the line that begins in this row.
    pub fn from(grid: &Grid<Cell>, first: Line) -> Self {
        let mut written = Self {
            first,
            last: first,
            ..Self::default()
        };
        let mut line = first;
        loop {
            let row = &grid[line];
            for column in 0..grid.columns() {
                let cell = &row[Column(column)];
                let spacer = Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER;
                if !cell.flags.intersects(spacer) {
                    // What is hidden must not be found either
                    let hidden = cell.flags.contains(Flags::HIDDEN) || cell.c == '\t';
                    written.chars.push(if hidden { ' ' } else { cell.c });
                    written.cells.push(Point::new(line, Column(column)));
                }
            }
            written.last = line;
            if !goes_on(grid, line) || line >= grid.bottommost_line() || line.0 - first.0 + 1 >= MAX_ROWS {
                break;
            }
            line += 1;
        }
        let length = written
            .chars
            .iter()
            .rposition(|c| *c != ' ')
            .map_or(0, |ix| ix + 1);
        written.chars.truncate(length);
        written.cells.truncate(length);
        written
    }

    /// Reads the line that this row is a part of.
    pub fn around(grid: &Grid<Cell>, line: Line) -> Self {
        let mut first = line;
        while first > grid.topmost_line() && line.0 - first.0 + 1 < MAX_ROWS / 2 && goes_on(grid, first - 1) {
            first -= 1;
        }
        Self::from(grid, first)
    }

    /// The character in a cell. Both halves of a wide one count.
    pub fn at(&self, point: Point) -> Option<usize> {
        let next = self.cells.partition_point(|cell| *cell <= point);
        let ix = next.checked_sub(1)?;
        let cell = self.cells[ix];
        (cell.line == point.line && point.column.0 - cell.column.0 < 2).then_some(ix)
    }

    /// The cells of the first and the last character of a range that is not empty.
    pub fn ends(&self, range: &Range<usize>) -> (Point, Point) {
        (self.cells[range.start], self.cells[range.end - 1])
    }

    pub fn cells(&self, range: Range<usize>) -> &[Point] {
        &self.cells[range]
    }
}
