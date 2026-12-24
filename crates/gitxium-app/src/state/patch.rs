//! Converts core diffs for display and maps line selections back to core indices.

use std::sync::Arc;

use gitxium_core::{
    GitError, Result,
    model::{FileDiff, Hunk, LineKind, LineSelection},
};
use gpui_kit::component::diff::{DiffFile, DiffLinePosition, DiffLineRange, DiffSide};

/// A diff ready for display. Built in the background because parsing is linear in its size.
pub struct PreparedDiff {
    pub file: FileDiff,
    /// `None` when there is no text to show: binary files, mode changes and submodules.
    pub view: Option<DiffFile>,
    /// First changed line of each hunk, where its action button sits.
    pub anchors: Vec<DiffLinePosition>,
}

impl PreparedDiff {
    pub fn new(file: FileDiff) -> Result<Arc<Self>> {
        let name = display_name(&file.change.path);
        let view = if file.hunks.is_empty() {
            None
        } else {
            let parsed = DiffFile::parse(&patch(&file.hunks, &name))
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
        Ok(Arc::new(Self { file, view, anchors }))
    }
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
pub fn copy_lines(file: &FileDiff, range: &DiffLineRange, numbers: bool) -> String {
    let single = range.side() == range.end_side();
    let number = |side: DiffSide, line: &gitxium_core::model::DiffLine| match side {
        DiffSide::Original => line.old_line,
        _ => line.new_line,
    };
    let all: Vec<_> = file.hunks.iter().flat_map(|hunk| &hunk.lines).collect();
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
        out.push_str(&file.change.path);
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
pub fn select_lines(hunks: &[Hunk], range: &DiffLineRange) -> LineSelection {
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
    let find = |side, wanted| {
        lines()
            .find(|(_, line)| number(side, line).is_some_and(|line| line as usize == wanted))
            .map(|(at, _)| at)
    };
    let (Some(a), Some(b)) = (
        find(range.side(), range.start()),
        find(range.end_side(), range.end()),
    ) else {
        return LineSelection::Lines(Vec::new());
    };
    let (low, high) = (a.min(b), a.max(b));
    LineSelection::Lines(
        lines()
            .filter(|(at, line)| changed(line) && (low..=high).contains(at))
            .map(|(at, _)| at)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use gitxium_core::model::{ChangeKind, DiffLine, FileChange};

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

    fn diff(path: &str, lines: Vec<DiffLine>) -> FileDiff {
        FileDiff {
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
        }
    }

    fn sample() -> FileDiff {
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
            select_lines(&file.hunks, &one_side),
            LineSelection::Lines(vec![(0, 2), (0, 3)])
        );
        let across =
            DiffLineRange::new("file.rs", DiffSide::Original, 2, 2).with_end_side(DiffSide::Modified);
        assert_eq!(
            select_lines(&file.hunks, &across),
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
