//! The rows of the timeline: the versions of the current branch, with a heading for each day.

use std::{collections::HashSet, sync::Arc};

use gitxium_core::model::Oid;

use crate::{format, state::CommitList};

/// Versions per block. Blocks this small are reused by allocators, while large ones pile up when a history is read
/// again and again.
const BLOCK: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row<'a> {
    Day(&'a str),
    /// Index in the commit list.
    Version(usize),
}

#[derive(Debug, Clone)]
struct Heading {
    row: usize,
    /// The first version below it, counted without headings.
    place: usize,
    day: Arc<str>,
}

/// Only grows, and full blocks are shared, so a copy for the screen is cheap.
#[derive(Debug, Clone, Default)]
pub struct Days {
    /// Indexes in the commit list, in ascending order.
    blocks: Vec<Arc<Vec<u32>>>,
    headings: Vec<Heading>,
    versions: usize,
}

impl Days {
    /// Number of rows, with the headings.
    pub fn len(&self) -> usize {
        self.versions + self.headings.len()
    }

    /// Number of versions, without the headings.
    pub fn versions(&self) -> usize {
        self.versions
    }

    pub fn row(&self, row: usize) -> Option<Row<'_>> {
        let above = self.headings.partition_point(|heading| heading.row <= row);
        match above.checked_sub(1).map(|last| &self.headings[last]) {
            Some(heading) if heading.row == row => Some(Row::Day(&heading.day)),
            _ => self.version(row - above).map(Row::Version),
        }
    }

    /// Commit index of a version, counted without headings.
    pub fn version(&self, place: usize) -> Option<usize> {
        let block = self.blocks.get(place / BLOCK)?;
        block.get(place % BLOCK).map(|ix| *ix as usize)
    }

    /// The version in this row, or the next one if it is a heading.
    pub fn version_from(&self, row: usize) -> Option<usize> {
        match self.row(row)? {
            Row::Version(ix) => Some(ix),
            Row::Day(_) => self.version_from(row + 1),
        }
    }

    /// Where a commit is among the versions, if it is one.
    pub fn place_of(&self, commit: usize) -> Option<usize> {
        let block = self
            .blocks
            .partition_point(|block| block.first().is_some_and(|first| *first as usize <= commit))
            .checked_sub(1)?;
        let within = self.blocks[block]
            .binary_search(&u32::try_from(commit).ok()?)
            .ok()?;
        Some(block * BLOCK + within)
    }

    pub fn row_of(&self, place: usize) -> usize {
        place + self.headings.partition_point(|heading| heading.place <= place)
    }

    fn push(&mut self, commit: usize, day: &str) {
        if self.headings.last().is_none_or(|heading| *heading.day != *day) {
            self.headings.push(Heading {
                row: self.len(),
                place: self.versions,
                day: day.into(),
            });
        }
        if self.versions.is_multiple_of(BLOCK) {
            self.blocks.push(Arc::new(Vec::with_capacity(BLOCK)));
        }
        if let Some(block) = self.blocks.last_mut() {
            Arc::make_mut(block).push(commit as u32);
            self.versions += 1;
        }
    }
}

/// Groups a history by day while it is read, going on where the last pass ended.
/// Versions of the current branch only: other branches are separate progress and would confuse here.
#[derive(Debug, Default)]
pub struct Grouper {
    head: Option<Oid>,
    /// What has been gone through.
    list: CommitList,
    /// Parents of the versions found so far. They always come later, so one pass finds everything in HEAD.
    wanted: HashSet<Oid>,
    days: Days,
}

impl Grouper {
    pub fn days(&self) -> &Days {
        &self.days
    }

    /// Takes in a list, which starts over unless it continues the last one for the same HEAD.
    pub fn read(&mut self, list: CommitList, head: Option<Oid>) {
        let continues = self.head == head && self.list.is_same_load(&list) && self.list.len() <= list.len();
        if !continues {
            *self = Self {
                wanted: head.iter().cloned().collect(),
                head,
                ..Self::default()
            };
        }
        for ix in self.list.len()..list.len() {
            let Some(row) = list.row(ix) else {
                break;
            };
            if self.head.is_some() {
                if !self.wanted.remove(&row.id()) {
                    continue;
                }
                self.wanted.extend(row.parents());
            }
            self.days.push(ix, &format::day(row.time()));
        }
        self.list = list;
    }
}

#[cfg(test)]
mod tests {
    use gitxium_core::{graph::GraphBuilder, history::Commit};

    use super::*;
    use crate::state::history::layout;

    fn id(ix: usize) -> Oid {
        format!("{ix:040x}")
    }

    /// Two branches that never meet, taking turns; every day has seven commits.
    fn batch(
        builder: &mut GraphBuilder,
        range: std::ops::Range<usize>,
    ) -> Arc<crate::state::history::HistoryChunk> {
        let commits = range.map(|ix| Commit {
            id: id(ix),
            parents: vec![id(ix + 2)],
            author: "Ada".into(),
            email: "a@example.com".into(),
            time: 1_500_000_000 - (ix / 7) as i64 * 86_400,
            subject: String::new(),
        });
        layout(builder, None, commits.collect())
    }

    /// The same rows, put together in the plainest way.
    fn expected(count: usize, is_version: impl Fn(usize) -> bool) -> Vec<(Option<String>, usize)> {
        let mut rows = vec![];
        let mut last = String::new();
        for ix in (0..count).filter(|ix| is_version(*ix)) {
            let day = format::day(1_500_000_000 - (ix / 7) as i64 * 86_400);
            if day != last {
                rows.push((Some(day.clone()), 0));
                last = day;
            }
            rows.push((None, ix));
        }
        rows
    }

    fn rows(days: &Days) -> Vec<(Option<String>, usize)> {
        (0..days.len())
            .map(|row| match days.row(row).expect("row") {
                Row::Day(day) => (Some(day.to_owned()), 0),
                Row::Version(ix) => (None, ix),
            })
            .collect()
    }

    #[test]
    fn reading_in_batches_gives_the_same_rows_as_reading_at_once() {
        let count = 3 * BLOCK;
        for head in [Some(id(1)), None] {
            let (mut builder, mut list, mut grouper) =
                (GraphBuilder::new(), CommitList::default(), Grouper::default());
            let mut early = None;
            for start in (0..count).step_by(700) {
                list.push(batch(&mut builder, start..(start + 700).min(count)));
                grouper.read(list.clone(), head.clone());
                early.get_or_insert_with(|| grouper.days().clone());
            }
            let is_version = |ix: usize| head.is_none() || ix % 2 == 1;
            assert_eq!(rows(grouper.days()), expected(count, is_version));
            // What is on screen does not change below the user
            assert_eq!(rows(&early.expect("first batch")), expected(700, is_version));

            let mut again = Grouper::default();
            again.read(list, head.clone());
            assert_eq!(rows(again.days()), rows(grouper.days()));
        }
    }

    #[test]
    fn another_head_or_another_reading_starts_over() {
        let mut list = CommitList::default();
        list.push(batch(&mut GraphBuilder::new(), 0..100));
        let mut grouper = Grouper::default();
        grouper.read(list.clone(), Some(id(1)));
        assert_eq!(grouper.days().version(0), Some(1));
        grouper.read(list.clone(), Some(id(1)));
        assert_eq!(grouper.days().versions(), 50);
        grouper.read(list, Some(id(0)));
        assert_eq!(
            (grouper.days().version(0), grouper.days().versions()),
            (Some(0), 50)
        );

        let mut other = CommitList::default();
        other.push(batch(&mut GraphBuilder::new(), 0..10));
        grouper.read(other, Some(id(0)));
        assert_eq!(rows(grouper.days()), expected(10, |ix| ix % 2 == 0));
        grouper.read(CommitList::default(), Some(id(0)));
        assert_eq!(grouper.days().len(), 0);
    }

    #[test]
    fn rows_and_versions_lead_to_each_other() {
        let count = 2 * BLOCK + 10;
        let mut list = CommitList::default();
        list.push(batch(&mut GraphBuilder::new(), 0..count));
        let mut grouper = Grouper::default();
        grouper.read(list, Some(id(1)));
        let days = grouper.days();
        for place in 0..days.versions() {
            let commit = days.version(place).expect("version");
            assert_eq!(days.place_of(commit), Some(place));
            assert_eq!(days.row(days.row_of(place)), Some(Row::Version(commit)));
        }
        // Row 0 is a heading; even commits are on the other branch
        assert_eq!((days.version_from(0), days.version_from(1)), (Some(1), Some(1)));
        assert_eq!(
            (days.place_of(0), days.place_of(2), days.place_of(count)),
            (None, None, None)
        );
        assert!(days.row(days.len()).is_none() && days.version_from(days.len()).is_none());

        let none = Days::default();
        assert!(none.row(0).is_none() && none.place_of(0).is_none() && none.version_from(0).is_none());
    }
}
