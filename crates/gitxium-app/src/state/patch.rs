//! Converts core diffs for display and maps line selections back to core indices.

use std::{
    collections::{BTreeSet, HashSet},
    sync::Arc,
};

use gitxium_core::{
    GitError, Result,
    model::{DiffLine, FileDiff, Hunk, LineKind, LineSelection},
    view::FileView,
};
use gpui_kit::{
    SharedString,
    component::diff::{DiffFile, DiffLinePosition, DiffLineRange, DiffSide},
};

use super::{
    language::{self, MAX_COLORED_LINES},
    marks::Marks,
};

/// A diff ready for display. Built in the background because parsing is linear in its size.
pub struct PreparedDiff {
    pub read: FileView,
    /// `None` when there is no text to show: binary files, mode changes and submodules.
    pub view: Option<DiffFile>,
    /// First changed line of each hunk, where its action button sits.
    pub anchors: Vec<DiffLinePosition>,
    /// Runs of changed lines, for going from one to the next.
    pub changes: Vec<Change>,
    /// Where changes are, for the overview next to the text.
    pub marks: Vec<Mark>,
}

/// Where the bar with the commands for a hunk goes.
#[derive(Debug, Clone, PartialEq)]
pub enum HunkBar {
    /// Above the first line of the file with this name.
    Top(SharedString),
    Below(DiffLinePosition),
}

/// Lines that changed together.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub first: DiffLinePosition,
    /// The line of the new version it begins at, or that follows when lines were only removed.
    pub new_line: usize,
    /// How far down it is, from 0 to 1.
    pub place: f32,
}

/// A stretch of the overview, from 0 at the top to 1 at the bottom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub from: f32,
    pub to: f32,
    pub added: bool,
    pub removed: bool,
}

impl PreparedDiff {
    /// The diff with the default options, which is what `index` works with.
    pub fn file(&self) -> &FileDiff {
        &self.read.diff
    }

    /// All lines at hand, also those folded away.
    pub fn lines(&self) -> impl Iterator<Item = &DiffLine> {
        self.read.hunks().iter().flat_map(|hunk| &hunk.lines)
    }

    /// A place for each hunk in their order: right above its first change, or right below its last one if the lines
    /// around changes are not on show.
    pub fn hunk_bars(&self, is_bare: bool) -> Vec<HunkBar> {
        let path = self
            .view
            .as_ref()
            .map(|view| view.path().clone())
            .unwrap_or_default();
        let is_changed = |line: &DiffLine| line.kind != LineKind::Context;
        self.file()
            .hunks
            .iter()
            .filter_map(|hunk| {
                let first = hunk.lines.iter().position(is_changed)?;
                let line = if is_bare {
                    hunk.lines.iter().rfind(|line| is_changed(line))
                } else {
                    first.checked_sub(1).and_then(|above| hunk.lines.get(above))
                };
                Some(match line {
                    Some(line) => HunkBar::Below(position(&path, line)?),
                    // Only at the start of a file nothing is above a change
                    None => HunkBar::Top(path.clone()),
                })
            })
            .collect()
    }

    pub fn new(read: FileView) -> Result<Arc<Self>> {
        let file = &read.diff;
        let name = display_name(&file.change.path);
        // Two commit IDs are not a text; `SubmoduleView` tells what they stand for
        let is_text = !file.change.is_submodule;
        let view = if file.hunks.is_empty() || !is_text {
            None
        } else {
            let parsed = DiffFile::parse(&patch(read.hunks(), &name))
                .map_err(|error| GitError::invalid(error.to_string()))?;
            let is_long = read.hunks().iter().map(|hunk| hunk.lines.len()).sum::<usize>() > MAX_COLORED_LINES;
            parsed.into_iter().next().map(|view| {
                if is_long {
                    view.with_language(language::PLAIN)
                } else {
                    view
                }
            })
        };
        let path = view.as_ref().map(|view| view.path().clone()).unwrap_or_default();
        let anchors = file
            .hunks
            .iter()
            .filter(|_| is_text)
            .filter_map(|hunk| {
                let line = hunk.lines.iter().find(|line| line.kind != LineKind::Context)?;
                position(&path, line)
            })
            .collect();
        let (changes, marks) = overview(if is_text { read.hunks() } else { &[] }, &path);
        Ok(Arc::new(Self {
            read,
            view,
            anchors,
            changes,
            marks,
        }))
    }
}

pub fn position(path: &SharedString, line: &DiffLine) -> Option<DiffLinePosition> {
    let (side, number) = match (line.kind, line.old_line) {
        (LineKind::Removed, Some(old)) => (DiffSide::Original, old),
        _ => (DiffSide::Modified, line.new_line?),
    };
    Some(DiffLinePosition::new(path.clone(), side, number as usize))
}

fn overview(hunks: &[Hunk], path: &SharedString) -> (Vec<Change>, Vec<Mark>) {
    let total = hunks.iter().map(|hunk| hunk.lines.len()).sum::<usize>().max(1);
    let place = |row: usize| row as f32 / total as f32;
    let (mut changes, mut marks): (Vec<Change>, _) = (vec![], Marks::new(total));
    let mut next_new = 1;
    let mut row = 0;
    for hunk in hunks {
        let mut inside = false;
        for line in &hunk.lines {
            if let Some(new) = line.new_line {
                next_new = new as usize + 1;
            }
            let changed = line.kind != LineKind::Context;
            if changed {
                let (added, removed) = (line.kind == LineKind::Added, line.kind == LineKind::Removed);
                if !inside {
                    let first = match (line.old_line, line.new_line) {
                        (_, Some(new)) => {
                            DiffLinePosition::new(path.clone(), DiffSide::Modified, new as usize)
                        }
                        (old, None) => {
                            let old = old.unwrap_or(1) as usize;
                            DiffLinePosition::new(path.clone(), DiffSide::Original, old)
                        }
                    };
                    changes.push(Change {
                        new_line: line.new_line.map_or(next_new, |new| new as usize),
                        place: place(row),
                        first,
                    });
                }
                marks.add(row..row + 1, (added, removed), |all, one| {
                    all.0 |= one.0;
                    all.1 |= one.1;
                });
            }
            inside = changed;
            row += 1;
        }
    }
    let marks = marks.all.into_iter().map(|(place, (added, removed))| Mark {
        from: place.start,
        to: place.end,
        added,
        removed,
    });
    (changes, marks.collect())
}

/// The viewer only uses the name to detect the language, so unusual characters are dropped
/// instead of quoted.
fn display_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let safe = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
    if !name.is_empty() && name.chars().all(safe) {
        return name.to_owned();
    }
    match name.rsplit_once('.') {
        Some((_, extension)) if !extension.is_empty() && extension.chars().all(safe) => {
            format!("file.{extension}")
        }
        _ => "file".to_owned(),
    }
}

fn patch(hunks: &[Hunk], name: &str) -> String {
    let size: usize = hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .map(|line| line.text.len() + 2)
        .sum();
    let mut out = String::with_capacity(size + hunks.len() * 48 + 64);
    out.push_str(&format!("--- a/{name}\n+++ b/{name}\n"));
    for hunk in hunks {
        // Counts come from the lines present, because a truncated diff has fewer than declared
        let count = |skip: LineKind| hunk.lines.iter().filter(|line| line.kind != skip).count();
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@",
            hunk.old_start,
            count(LineKind::Added),
            hunk.new_start,
            count(LineKind::Removed)
        ));
        if !hunk.section.is_empty() {
            out.push(' ');
            out.push_str(&hunk.section);
        }
        out.push('\n');
        for line in &hunk.lines {
            out.push(match line.kind {
                LineKind::Context => ' ',
                LineKind::Added => '+',
                LineKind::Removed => '-',
            });
            out.push_str(&line.text);
            out.push('\n');
            if line.no_newline {
                out.push_str("\\ No newline at end of file\n");
            }
        }
    }
    out
}

fn number(side: DiffSide, line: &DiffLine) -> Option<usize> {
    let number = match side {
        DiffSide::Original => line.old_line,
        _ => line.new_line,
    };
    number.map(|number| number as usize)
}

/// Rows count all lines at hand from 0, whether or not they are folded away.
pub fn row_of(shown: &[Hunk], side: DiffSide, wanted: usize) -> Option<usize> {
    let mut lines = shown.iter().flat_map(|hunk| &hunk.lines);
    lines.position(|line| number(side, line) == Some(wanted))
}

/// The rows a range covers. On one side the lines of the other are not selected, even in between; across sides
/// everything in between is.
pub fn covered_rows(shown: &[Hunk], range: &DiffLineRange) -> BTreeSet<usize> {
    let lines = || shown.iter().flat_map(|hunk| &hunk.lines).enumerate();
    if range.side() == range.end_side() {
        let (low, high) = (range.start().min(range.end()), range.start().max(range.end()));
        return lines()
            .filter(|(_, line)| number(range.side(), line).is_some_and(|line| (low..=high).contains(&line)))
            .map(|(row, _)| row)
            .collect();
    }
    let (Some(a), Some(b)) = (
        row_of(shown, range.side(), range.start()),
        row_of(shown, range.end_side(), range.end()),
    ) else {
        return BTreeSet::new();
    };
    (a.min(b)..=a.max(b)).collect()
}

/// The range that covers exactly these rows, if there is one. Only the unified view has ranges across sides.
pub fn range_of(
    shown: &[Hunk],
    path: &SharedString,
    rows: &BTreeSet<usize>,
    across: bool,
) -> Option<DiffLineRange> {
    let (first, last) = (*rows.first()?, *rows.last()?);
    let line = |row: usize| shown.iter().flat_map(|hunk| &hunk.lines).nth(row);
    let (first, last) = (line(first)?, line(last)?);
    const SIDES: [DiffSide; 2] = [DiffSide::Modified, DiffSide::Original];
    let pairs = SIDES
        .iter()
        .flat_map(|from| SIDES.iter().map(move |to| (*from, *to)));
    pairs
        .filter(|(from, to)| across || from == to)
        .filter_map(|(from, to)| {
            let (start, end) = (number(from, first)?, number(to, last)?);
            Some(DiffLineRange::new(path.clone(), from, start, end).with_end_side(to))
        })
        .find(|range| covered_rows(shown, range) == *rows)
}

/// Stretches of neighbouring lines on one side, for highlighting rows no single range covers.
pub fn stretches(shown: &[Hunk], path: &SharedString, rows: &BTreeSet<usize>) -> Vec<DiffLineRange> {
    let lines = shown.iter().flat_map(|hunk| &hunk.lines).enumerate();
    let places = lines
        .filter(|(row, _)| rows.contains(row))
        .filter_map(|(_, line)| position(path, line));
    let mut all: Vec<(DiffSide, usize, usize)> = Vec::new();
    for place in places {
        match all.last_mut() {
            Some((side, _, end)) if *side == place.side() && *end + 1 == place.line() => *end += 1,
            _ => all.push((place.side(), place.line(), place.line())),
        }
    }
    all.into_iter()
        .map(|(side, start, end)| DiffLineRange::new(path.clone(), side, start, end))
        .collect()
}

/// The row a text selection on one side ends in, found by its text because the component only tells that.
pub fn text_end(shown: &[Hunk], start: usize, side: DiffSide, text: &str) -> usize {
    let further = text.matches('\n').count();
    let lines: Vec<_> = shown
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .enumerate()
        .filter(|(_, line)| number(side, line).is_some())
        .collect();
    let Some(at) = lines.iter().position(|(row, _)| *row == start) else {
        return start;
    };
    let first = text.split('\n').next().unwrap_or_default();
    let down = lines.get(at + further).filter(|(_, end)| {
        let last = text.rsplit('\n').next().unwrap_or_default();
        lines[at].1.text.ends_with(first) && end.text.starts_with(last)
    });
    let end = down.or_else(|| lines.get(at.checked_sub(further)?));
    end.map_or(start, |(row, _)| *row)
}

/// The text of these rows, unchanged ones included. With numbers it can be quoted in a review.
pub fn copy_rows(read: &FileView, rows: &BTreeSet<usize>, numbers: bool) -> String {
    let mut out = String::new();
    let lines = read.hunks().iter().flat_map(|hunk| &hunk.lines).enumerate();
    for (_, line) in lines.filter(|(row, _)| rows.contains(row)) {
        if numbers {
            if out.is_empty() {
                out.push_str(&read.diff.change.path);
                out.push('\n');
            }
            let (sign, number) = match line.kind {
                LineKind::Removed => ('-', line.old_line),
                LineKind::Added => ('+', line.new_line),
                LineKind::Context => (' ', line.new_line),
            };
            let number = number.map(|number| number.to_string()).unwrap_or_default();
            out.push_str(&format!("{number:>5} {sign} "));
        }
        out.push_str(&line.text);
        out.push('\n');
    }
    out
}

pub fn copy_lines(read: &FileView, range: &DiffLineRange, numbers: bool) -> String {
    copy_rows(read, &covered_rows(read.hunks(), range), numbers)
}

/// The changed lines among these rows, as core's `(hunk, line)` indices.
/// `shown` are the lines on screen, which may be more than the hunks have.
pub fn select_rows(hunks: &[Hunk], shown: &[Hunk], rows: &BTreeSet<usize>) -> LineSelection {
    let changed = |line: &DiffLine| line.kind != LineKind::Context;
    let covered: HashSet<_> = shown
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .enumerate()
        .filter(|(row, line)| changed(line) && rows.contains(row))
        .map(|(_, line)| (line.old_line, line.new_line))
        .collect();
    let lines = hunks.iter().enumerate().flat_map(|(hunk_ix, hunk)| {
        let lines = hunk.lines.iter().enumerate();
        lines.map(move |(line_ix, line)| ((hunk_ix, line_ix), line))
    });
    LineSelection::Lines(
        lines
            .filter(|(_, line)| changed(line) && covered.contains(&(line.old_line, line.new_line)))
            .map(|(at, _)| at)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use gitxium_core::{
        model::{ChangeKind, DiffLine, FileChange},
        view::Rest,
    };

    use super::*;

    fn select_lines(hunks: &[Hunk], shown: &[Hunk], range: &DiffLineRange) -> LineSelection {
        select_rows(hunks, shown, &covered_rows(shown, range))
    }

    fn line(kind: LineKind, old: u32, new: u32, text: &str) -> DiffLine {
        DiffLine {
            kind,
            old_line: (kind != LineKind::Added).then_some(old),
            new_line: (kind != LineKind::Removed).then_some(new),
            text: text.into(),
            no_newline: false,
        }
    }

    fn diff(path: &str, lines: Vec<DiffLine>) -> FileView {
        let diff = FileDiff {
            change: FileChange {
                path: path.into(),
                old_path: None,
                kind: ChangeKind::Modified,
                additions: None,
                deletions: None,
                is_submodule: false,
            },
            old_mode: None,
            new_mode: None,
            binary: false,
            truncated: false,
            lossy: false,
            hunks: vec![Hunk {
                old_start: 1,
                old_count: 0,
                new_start: 1,
                new_count: 0,
                section: String::new(),
                lines,
            }],
        };
        FileView {
            diff,
            whole: None,
            rest: Rest::Nothing,
            encoding: None,
            guessed: false,
        }
    }

    fn sample() -> FileView {
        use LineKind::{Added, Context, Removed};
        diff(
            "源码/主 文件.rs",
            vec![
                line(Context, 1, 1, "fn main() {"),
                line(Removed, 2, 0, "    old();\r"),
                line(Added, 0, 2, "    new();"),
                line(Added, 0, 3, "    more();"),
                line(Context, 3, 4, "}"),
            ],
        )
    }

    #[test]
    fn unusual_names_and_line_endings_still_display() {
        let prepared = PreparedDiff::new(sample()).expect("prepare");
        let view = prepared.view.as_ref().expect("text");
        assert_eq!(view.path().as_ref(), "file.rs");
        assert_eq!((view.additions(), view.deletions()), (2, 1));
        assert_eq!(prepared.anchors[0].side(), DiffSide::Original);
    }

    #[test]
    fn selections_map_to_changed_lines_only() {
        let file = sample();
        let one_side = DiffLineRange::new("file.rs", DiffSide::Modified, 4, 1);
        assert_eq!(
            select_lines(&file.diff.hunks, file.hunks(), &one_side),
            LineSelection::Lines(vec![(0, 2), (0, 3)])
        );
        let across =
            DiffLineRange::new("file.rs", DiffSide::Original, 2, 2).with_end_side(DiffSide::Modified);
        assert_eq!(
            select_lines(&file.diff.hunks, file.hunks(), &across),
            LineSelection::Lines(vec![(0, 1), (0, 2)])
        );
    }

    #[test]
    fn scattered_rows_have_no_range_but_can_be_selected_and_copied() {
        let file = sample();
        let name = SharedString::from("file.rs");
        let rows = |rows: &[usize]| rows.iter().copied().collect::<BTreeSet<_>>();
        let range = |rows: &BTreeSet<usize>, across| range_of(file.hunks(), &name, rows, across);
        for wanted in [&[0][..], &[1], &[1, 2], &[0, 1, 2, 3, 4], &[2, 3]] {
            let wanted = rows(wanted);
            let found = range(&wanted, true).expect("a range");
            assert_eq!(covered_rows(file.hunks(), &found), wanted);
        }
        assert_eq!(range(&rows(&[1, 2]), false), None);
        assert_eq!(range(&rows(&[]), true), None);
        let scattered = rows(&[0, 1, 3]);
        assert_eq!(range(&scattered, true), None);
        assert_eq!(
            select_rows(&file.diff.hunks, file.hunks(), &scattered),
            LineSelection::Lines(vec![(0, 1), (0, 3)])
        );
        assert_eq!(
            copy_rows(&file, &scattered, false),
            "fn main() {\n    old();\r\n    more();\n"
        );
        let places: Vec<_> = stretches(file.hunks(), &name, &rows(&[1, 2, 3]))
            .iter()
            .map(|range| (range.side(), range.start(), range.end()))
            .collect();
        assert_eq!(places, [(DiffSide::Original, 2, 2), (DiffSide::Modified, 2, 3)]);
    }

    #[test]
    fn the_end_of_picked_text_is_found_in_both_directions() {
        let file = sample();
        let end = |start, text| text_end(file.hunks(), start, DiffSide::Modified, text);
        assert_eq!(end(2, "new();\n    mo"), 3);
        assert_eq!(end(3, "main() {\n    new();\n  "), 0);
        assert_eq!(end(2, "new"), 2);
        // A line of the other side
        assert_eq!(end(1, "a\nb"), 1);
    }

    #[test]
    fn copied_lines_leave_out_the_other_side() {
        let file = sample();
        let one_side = DiffLineRange::new("file.rs", DiffSide::Modified, 2, 1);
        assert_eq!(copy_lines(&file, &one_side, false), "fn main() {\n    new();\n");
        let across =
            DiffLineRange::new("file.rs", DiffSide::Original, 2, 2).with_end_side(DiffSide::Modified);
        assert_eq!(
            copy_lines(&file, &across, true),
            "源码/主 文件.rs\n    2 -     old();\r\n    2 +     new();\n"
        );
        let gone = DiffLineRange::new("file.rs", DiffSide::Modified, 9, 9);
        assert_eq!(copy_lines(&file, &gone, false), "");
    }

    /// Three lines around each change in the hunks, but all of them on screen.
    fn unfolded() -> FileView {
        use LineKind::{Added, Context, Removed};
        let all: Vec<DiffLine> = (1..=40)
            .flat_map(|n| match n {
                10 => vec![line(Removed, 10, 0, "old"), line(Added, 0, 10, "new")],
                30 => vec![line(Added, 0, 30, "more")],
                _ if n < 30 => vec![line(Context, n, n, "same")],
                _ => vec![line(Context, n - 1, n, "same")],
            })
            .collect();
        let mut view = diff("f.rs", all.clone());
        view.whole = Some(std::mem::take(&mut view.diff.hunks));
        let hunk = |lines: &[DiffLine]| Hunk {
            old_start: 1,
            old_count: 0,
            new_start: 1,
            new_count: 0,
            section: String::new(),
            lines: lines.to_vec(),
        };
        view.diff.hunks = vec![hunk(&all[6..14]), hunk(&all[27..34])];
        view
    }

    #[test]
    fn selections_from_unfolded_lines_mean_the_hunks() {
        let view = unfolded();
        let across = DiffLineRange::new("f.rs", DiffSide::Original, 2, 35).with_end_side(DiffSide::Modified);
        assert_eq!(
            select_lines(&view.diff.hunks, view.hunks(), &across),
            LineSelection::Lines(vec![(0, 3), (0, 4), (1, 3)])
        );
        let one_side = DiffLineRange::new("f.rs", DiffSide::Modified, 20, 40);
        assert_eq!(
            select_lines(&view.diff.hunks, view.hunks(), &one_side),
            LineSelection::Lines(vec![(1, 3)])
        );
        assert_eq!(copy_lines(&view, &one_side, false).lines().count(), 21);
    }

    #[test]
    fn changes_are_numbered_and_drawn_where_they_are() {
        let prepared = PreparedDiff::new(unfolded()).expect("prepare");
        let starts: Vec<_> = prepared
            .changes
            .iter()
            .map(|change| (change.first.side(), change.first.line(), change.new_line))
            .collect();
        assert_eq!(
            starts,
            [(DiffSide::Original, 10, 10), (DiffSide::Modified, 30, 30)]
        );
        assert_eq!(prepared.marks.len(), 2);
        assert!(prepared.marks[0].added && prepared.marks[0].removed);
        assert!(prepared.marks[1].added && !prepared.marks[1].removed);
        assert!((prepared.marks[0].from - 9. / 41.).abs() < 0.01);
        // As many changes as lines still make a small overview
        let lines = (1..=20_000)
            .flat_map(|n| {
                [
                    line(LineKind::Context, n * 2, n * 2, ""),
                    line(LineKind::Added, 0, n * 2 + 1, ""),
                ]
            })
            .collect();
        let prepared = PreparedDiff::new(diff("f", lines)).expect("prepare");
        assert_eq!(prepared.changes.len(), 20_000);
        assert!(prepared.marks.len() <= crate::state::marks::MAX_MARKS);
    }

    /// Preparing runs in the background, but must still feel instant for large files.
    #[test]
    fn prepares_fifty_thousand_lines() {
        let lines = (1..=50_000)
            .map(|ix| line(LineKind::Added, 0, ix, "let value = compute(1, 2);"))
            .collect();
        let started = std::time::Instant::now();
        let prepared = PreparedDiff::new(diff("a.rs", lines)).expect("prepare");
        assert_eq!(prepared.view.as_ref().map(DiffFile::additions), Some(50_000));
        assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    }
}
