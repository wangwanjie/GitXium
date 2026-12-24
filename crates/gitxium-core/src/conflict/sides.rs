//! Both versions of a conflicted file as a whole, with the lines that matter in each.

use std::ops::Range;

use super::words::{Edit, edits};
use crate::{
    error::Result,
    model::{ConflictFile, ConflictPart},
    repo::Repository,
};

/// One version of the file. Lines count from 0.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictSide {
    pub text: String,
    /// Where each conflict of the file is in this version, in order. Empty ranges mark lines the side removed.
    pub conflicts: Vec<Range<usize>>,
    /// Lines only this side changed. The result has them already.
    pub taken: Vec<Range<usize>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConflictSides {
    pub ours: ConflictSide,
    pub theirs: ConflictSide,
}

impl ConflictSides {
    /// How many places were combined without asking.
    pub fn taken(&self) -> usize {
        self.ours.taken.len() + self.theirs.taken.len()
    }
}

fn lines(text: &str) -> Vec<&str> {
    text.lines().collect()
}

/// Where a range of the old lines went. What was inserted right before or after it does not belong to it.
fn follow(range: &Range<usize>, edits: &[Edit]) -> Range<usize> {
    let shift = |at: usize, is_before: &dyn Fn(&Edit) -> bool| match edits
        .iter()
        .rev()
        .find(|edit| is_before(edit))
    {
        Some((old, new)) => new.end + at.saturating_sub(old.end),
        None => at,
    };
    let start = shift(range.start, &|(old, _)| old.end <= range.start);
    let end = shift(range.end, &|(old, _)| {
        old.start < range.end && old.end <= range.end
    });
    start..end.max(start)
}

/// Finds the conflicts of `file` in one version. `own` picks that version's text of a conflict.
fn locate<'a>(
    file: &'a ConflictFile,
    base: Option<&str>,
    text: String,
    own: impl Fn(&'a ConflictPart) -> &'a str,
) -> ConflictSide {
    // The merged file with this side chosen everywhere differs from the version only by what the other side added
    let mut chosen = String::new();
    let mut places = vec![];
    for part in &file.parts {
        let start = lines(&chosen).len();
        chosen.push_str(own(part));
        if matches!(part, ConflictPart::Conflict { .. }) {
            places.push(start..lines(&chosen).len());
        }
    }
    let whole = |old: &[&str], new: &[&str]| vec![(0..old.len(), 0..new.len())];
    let now = lines(&text);
    let merged = lines(&chosen);
    let others = edits(&merged, &now).unwrap_or_else(|| whole(&merged, &now));
    let conflicts: Vec<Range<usize>> = places
        .iter()
        .map(|range| follow(range, &others))
        .map(|range| range.start.min(now.len())..range.end.min(now.len()))
        .collect();
    let base = lines(base.unwrap_or_default());
    let taken = edits(&base, &now)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, new)| new)
        .filter(|new| {
            !new.is_empty()
                && !conflicts
                    .iter()
                    .any(|range| new.start < range.end && range.start < new.end)
        })
        .collect();
    ConflictSide {
        text,
        conflicts,
        taken,
    }
}

impl Repository {
    /// Reads both versions of a file that is merged as text; empty for all other kinds of conflicts.
    pub fn conflict_sides(&self, file: &ConflictFile) -> Result<ConflictSides> {
        if file.binary || file.ours_deleted || file.theirs_deleted {
            return Ok(ConflictSides::default());
        }
        let mut texts = [None, None, None];
        for (text, stage) in texts.iter_mut().zip(self.stages(&file.path)?) {
            if let Some(stage) = stage {
                *text = Some(self.git().args(["cat-file", "blob", &stage.oid]).run()?.text());
            }
        }
        let [base, ours, theirs] = texts;
        Ok(ConflictSides {
            ours: locate(
                file,
                base.as_deref(),
                ours.unwrap_or_default(),
                |part| match part {
                    ConflictPart::Common { text } => text,
                    ConflictPart::Conflict { ours, .. } => ours,
                },
            ),
            theirs: locate(
                file,
                base.as_deref(),
                theirs.unwrap_or_default(),
                |part| match part {
                    ConflictPart::Common { text } => text,
                    ConflictPart::Conflict { theirs, .. } => theirs,
                },
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{integrate::MergeMode, testing::TestRepo};

    fn pairs(ranges: &[std::ops::Range<usize>]) -> Vec<(usize, usize)> {
        ranges.iter().map(|range| (range.start, range.end)).collect()
    }

    fn merged(base: &str, ours: &str, theirs: &str) -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("f", base, "base");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("f", theirs, "theirs");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("f", ours, "ours");
        repo.repo.merge("topic", MergeMode::Auto).unwrap_err();
        repo
    }

    #[test]
    fn conflicts_and_one_sided_changes_are_found_in_both_versions() {
        let repo = merged(
            "1\n2\n3\n4\n5\n6\n7\n8\n9\n",
            "0\n1\n2\n3\nours\n5\n6\n7\n8\n9\n",
            "1\n2\n3\ntheirs\nmore\n5\n6\n7\n8 changed\n9\n",
        );
        let file = repo.repo.conflict("f").unwrap();
        let sides = repo.repo.conflict_sides(&file).unwrap();
        assert_eq!(pairs(&sides.ours.conflicts), [(4, 5)]);
        assert_eq!(pairs(&sides.theirs.conflicts), [(3, 5)]);
        assert_eq!(pairs(&sides.ours.taken), [(0, 1)]);
        assert_eq!(pairs(&sides.theirs.taken), [(8, 9)]);
        assert_eq!(sides.taken(), 2);
    }

    #[test]
    fn a_removed_part_is_an_empty_place() {
        let repo = merged("a\nb\nc\nd\n", "a\nd\n", "a\nb\nC\nd\n");
        let file = repo.repo.conflict("f").unwrap();
        let sides = repo.repo.conflict_sides(&file).unwrap();
        assert_eq!(pairs(&sides.ours.conflicts), [(1, 1)]);
        assert_eq!(pairs(&sides.theirs.conflicts), [(1, 3)]);
        assert!(
            repo.repo
                .conflict_sides(&repo.repo.conflict("f").unwrap())
                .is_ok()
        );
    }
}
