//! Converts core diffs for display and maps line selections back to core indices.

use std::{collections::HashSet, sync::Arc};

use gitxium_core::{
    GitError, Result,
    model::{DiffLine, FileDiff, Hunk, LineKind, LineSelection},
    view::FileView,
};
use gpui_kit::{
    SharedString,
    component::diff::{DiffFile, DiffLinePosition, DiffLineRange, DiffSide},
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

/// More stretches than this could not be told apart on screen.
const MAX_MARKS: usize = 500;

impl PreparedDiff {
    /// The diff with the default options, which is what `index` works with.
    pub fn file(&self) -> &FileDiff {
        &self.read.diff
    }

    /// All lines at hand, also those folded away.
    pub fn lines(&self) -> impl Iterator<Item = &DiffLine> {
        self.read.hunks().iter().flat_map(|hunk| &hunk.lines)
    }

    pub fn new(read: FileView) -> Result<Arc<Self>> {
        let file = &read.diff;
        let name = display_name(&file.change.path);
        let view = if file.hunks.is_empty() {
            None
        } else {
            let parsed = DiffFile::parse(&patch(read.hunks(), &name))
                .map_err(|error| GitError::invalid(error.to_string()))?;
            parsed.into_iter().next()
        };
        let path = view.as_ref().map(|view| view.path().clone()).unwrap_or_default();
        let anchors = file
            .hunks
            .iter()
            .filter_map(|hunk| {
                let line = hunk.lines.iter().find(|line| line.kind != LineKind::Context)?;
                Some(match (line.kind, line.old_line, line.new_line) {
                    (LineKind::Removed, Some(old), _) => {
                        DiffLinePosition::new(path.clone(), DiffSide::Original, old as usize)
                    }
                    (_, _, new) => DiffLinePosition::new(path.clone(), DiffSide::Modified, new? as usize),
                })
            })
            .collect();
        let (changes, marks) = overview(read.hunks(), &path);
        Ok(Arc::new(Self {
            read,
            view,
            anchors,
            changes,
            marks,
        }))
    }
}

fn overview(hunks: &[Hunk], path: &SharedString) -> (Vec<Change>, Vec<Mark>) {
    let total = hunks.iter().map(|hunk| hunk.lines.len()).sum::<usize>().max(1);
    let place = |row: usize| row as f32 / total as f32;
    let (mut changes, mut marks): (Vec<Change>, Vec<Mark>) = (vec![], vec![]);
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
                // Rounded outwards to what can be told apart, so that a single line stays visible
                let step = (row * MAX_MARKS / total) as f32 / MAX_MARKS as f32;
                let end = place(row + 1).max(step + 1. / MAX_MARKS as f32);
                match marks.last_mut().filter(|last| last.to >= step) {
                    Some(last) => {
                        last.to = last.to.max(end);
                        last.added |= added;
                        last.removed |= removed;
                    }
                    None => marks.push(Mark {
                        from: step,
                        to: end,
                        added,
                        removed,
                    }),
                }
            }
            inside = changed;
            row += 1;
        }
    }
    (changes, marks)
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

/// The text of the lines a selection covers, unchanged ones included. With numbers it can be quoted in a review.
pub fn copy_lines(read: &FileView, range: &DiffLineRange, numbers: bool) -> String {
    let single = range.side() == range.end_side();
    let number = |side: DiffSide, line: &gitxium_core::model::DiffLine| match side {
        DiffSide::Original => line.old_line,
        _ => line.new_line,
    };
    let all: Vec<_> = read.hunks().iter().flat_map(|hunk| &hunk.lines).collect();
    let find = |side, wanted: usize| {
        all.iter()
            .position(|line| number(side, line).is_some_and(|line| line as usize == wanted))
    };
    let (Some(a), Some(b)) = (
        find(range.side(), range.start()),
        find(range.end_side(), range.end()),
    ) else {
        return String::new();
    };
    let lines = all[a.min(b)..=a.max(b)]
        .iter()
        // On one side the lines of the other are not selected, even in between
        .filter(|line| !single || number(range.side(), line).is_some());
    let mut out = String::new();
    if numbers {
        out.push_str(&read.diff.change.path);
        out.push('\n');
    }
    for line in lines {
        if numbers {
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

/// The changed lines a selection covers, as core's `(hunk, line)` indices.
/// A range on one side covers only that side; a range across sides covers everything in between.
/// `shown` are the lines on screen, which may be more than the hunks have.
pub fn select_lines(hunks: &[Hunk], shown: &[Hunk], range: &DiffLineRange) -> LineSelection {
    let number = |side: DiffSide, line: &gitxium_core::model::DiffLine| match side {
        DiffSide::Original => line.old_line,
        _ => line.new_line,
    };
    let lines = || {
        hunks.iter().enumerate().flat_map(|(hunk_ix, hunk)| {
            hunk.lines
                .iter()
                .enumerate()
                .map(move |(line_ix, line)| ((hunk_ix, line_ix), line))
        })
    };
    let changed = |line: &gitxium_core::model::DiffLine| line.kind != LineKind::Context;
    if range.side() == range.end_side() {
        let (low, high) = (range.start().min(range.end()), range.start().max(range.end()));
        return LineSelection::Lines(
            lines()
                .filter(|(_, line)| {
                    changed(line)
                        && number(range.side(), line)
                            .is_some_and(|line| (low..=high).contains(&(line as usize)))
                })
                .map(|(at, _)| at)
                .collect(),
        );
    }
    // The ends may be unchanged lines that no hunk has, so everything on screen decides about the order
    let all: Vec<_> = shown.iter().flat_map(|hunk| &hunk.lines).collect();
    let find = |side, wanted: usize| {
        all.iter()
            .position(|line| number(side, line).is_some_and(|line| line as usize == wanted))
    };
    let (Some(a), Some(b)) = (
        find(range.side(), range.start()),
        find(range.end_side(), range.end()),
    ) else {
        return LineSelection::Lines(Vec::new());
    };
    let covered: HashSet<_> = all[a.min(b)..=a.max(b)]
        .iter()
        .filter(|line| changed(line))
        .map(|line| (line.old_line, line.new_line))
        .collect();
    LineSelection::Lines(
        lines()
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
        assert!(prepared.marks.len() <= MAX_MARKS);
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
