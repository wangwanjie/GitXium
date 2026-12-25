//! Where something is in a long text, reduced to what can be told apart on a narrow map of it.

use std::ops::Range;

/// More stretches than this could not be told apart on screen.
pub const MAX_MARKS: usize = 500;

/// Stretches from 0 at the top to 1 at the bottom, rounded outwards to what can be told apart. Those that would lie on
/// each other become one.
pub struct Marks<T> {
    total: usize,
    pub all: Vec<(Range<f32>, T)>,
}

impl<T> Marks<T> {
    /// `total` is the number of rows.
    pub fn new(total: usize) -> Self {
        Self {
            total: total.max(1),
            all: vec![],
        }
    }

    /// Adds rows below all others. `join` puts it into a mark that covers the same place already.
    pub fn add(&mut self, rows: Range<usize>, mark: T, join: impl FnOnce(&mut T, T)) {
        let step = (rows.start * MAX_MARKS / self.total) as f32 / MAX_MARKS as f32;
        let end = (rows.end as f32 / self.total as f32).max(step + 1. / MAX_MARKS as f32);
        match self.all.last_mut().filter(|(last, _)| last.end >= step) {
            Some((last, known)) => {
                last.end = last.end.max(end);
                join(known, mark);
            }
            None => self.all.push((step..end, mark)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_stretches_become_one() {
        let mut marks = Marks::new(100_000);
        for row in 0..1_000 {
            marks.add(row..row + 1, 1, |all, one| *all += one);
        }
        marks.add(50_000..50_001, 1, |all, one| *all += one);
        assert_eq!(marks.all.len(), 2);
        assert_eq!(marks.all[0].1, 1_000);
        // A single line stays visible
        assert!(marks.all[1].0.end - marks.all[1].0.start >= 0.9 / MAX_MARKS as f32);
    }
}
