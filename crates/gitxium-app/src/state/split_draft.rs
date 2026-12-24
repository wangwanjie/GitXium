//! The unsaved division of a commit in the "split commit" dialog. Nothing here touches the repository.

use std::{collections::HashSet, ops::RangeInclusive};

use gitxium_core::{
    edit_commit::{SplitPart, SplitPiece, has_header, is_divisible},
    model::{FileDiff, LineKind},
};

/// A row of the list of changes. Files and blocks stand for everything below them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Row {
    File(usize),
    /// Another name or mode, as a change of its own.
    Header(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
}

impl Row {
    pub fn file(self) -> usize {
        match self {
            Self::File(file) | Self::Header(file) | Self::Hunk(file, _) | Self::Line(file, ..) => file,
        }
    }
}

/// Which of the new commits a row goes into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Goes {
    To(usize),
    /// Some of it goes here, some there.
    Divided,
    /// An unchanged line.
    Nowhere,
}

impl Goes {
    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nowhere, one) | (one, Self::Nowhere) => one,
            (Self::To(a), Self::To(b)) if a == b => self,
            _ => Self::Divided,
        }
    }
}

/// Why the draft cannot be carried out as it is. The number is the position of the new commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitProblem {
    EmptyPart(usize),
    NoMessage(usize),
}

/// Steps that can be taken back. Each one keeps only the files it changed.
const MAX_STEPS: usize = 100;

type Step = Vec<(usize, FileGoes)>;

/// Where the changes of one file go, with sums that are kept up to date.
#[derive(Clone)]
struct FileGoes {
    header: Option<usize>,
    /// By block and line; `None` for unchanged lines.
    lines: Vec<Vec<Option<usize>>>,
    hunks: Vec<Goes>,
    all: Goes,
}

impl FileGoes {
    fn sum_up(&mut self) {
        let goes = |part: &Option<usize>| part.map_or(Goes::Nowhere, Goes::To);
        self.hunks = self
            .lines
            .iter()
            .map(|lines| lines.iter().map(goes).fold(Goes::Nowhere, Goes::and))
            .collect();
        self.all = self.hunks.iter().copied().fold(goes(&self.header), Goes::and);
    }

    fn each(&mut self) -> impl Iterator<Item = &mut usize> {
        self.header
            .iter_mut()
            .chain(self.lines.iter_mut().flatten().flatten())
    }
}

pub struct SplitDraft {
    files: Vec<FileDiff>,
    goes: Vec<FileGoes>,
    folded: HashSet<usize>,
    rows: Vec<Row>,
    /// Oldest first. Whatever is not assigned goes into the last one.
    messages: Vec<String>,
    original: String,
    past: Vec<Step>,
    future: Vec<Step>,
}

impl SplitDraft {
    pub fn new(files: Vec<FileDiff>, message: String) -> Self {
        let goes = files
            .iter()
            .map(|file| {
                let hunks = if is_divisible(file) {
                    file.hunks.as_slice()
                } else {
                    &[]
                };
                let mut goes = FileGoes {
                    header: has_header(file).then_some(1),
                    lines: hunks
                        .iter()
                        .map(|hunk| {
                            let lines = hunk.lines.iter();
                            lines
                                .map(|line| (line.kind != LineKind::Context).then_some(1))
                                .collect()
                        })
                        .collect(),
                    hunks: vec![],
                    all: Goes::Nowhere,
                };
                goes.sum_up();
                goes
            })
            .collect();
        let mut this = Self {
            files,
            goes,
            folded: HashSet::new(),
            rows: vec![],
            messages: vec![String::new(), message.clone()],
            original: message,
            past: vec![],
            future: vec![],
        };
        this.arrange();
        this
    }

    pub fn file(&self, ix: usize) -> &FileDiff {
        &self.files[ix]
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn is_folded(&self, file: usize) -> bool {
        self.folded.contains(&file)
    }

    /// Hides or shows what is below a file.
    pub fn fold(&mut self, file: usize, folded: bool) {
        let changed = if folded {
            self.folded.insert(file)
        } else {
            self.folded.remove(&file)
        };
        if changed {
            self.arrange();
        }
    }

    fn arrange(&mut self) {
        self.rows.clear();
        for (ix, goes) in self.goes.iter().enumerate() {
            self.rows.push(Row::File(ix));
            if self.folded.contains(&ix) || goes.lines.is_empty() {
                continue;
            }
            if goes.header.is_some() {
                self.rows.push(Row::Header(ix));
            }
            for (hunk, lines) in goes.lines.iter().enumerate() {
                self.rows.push(Row::Hunk(ix, hunk));
                self.rows
                    .extend((0..lines.len()).map(|line| Row::Line(ix, hunk, line)));
            }
        }
    }

    pub fn goes(&self, row: Row) -> Goes {
        let part = |part: Option<usize>| part.map_or(Goes::Nowhere, Goes::To);
        match row {
            Row::File(file) => self.goes[file].all,
            Row::Header(file) => part(self.goes[file].header),
            Row::Hunk(file, hunk) => self.goes[file].hunks[hunk],
            Row::Line(file, hunk, line) => part(self.goes[file].lines[hunk][line]),
        }
    }

    /// Whether everything in these rows goes into `part` already.
    pub fn is_in(&self, rows: RangeInclusive<usize>, part: usize) -> bool {
        let rows = self.meant(rows).into_iter();
        rows.map(|row| self.goes(row)).fold(Goes::Nowhere, Goes::and) == Goes::To(part)
    }

    /// A file or block stands for everything below it, unless the selection goes on into just that.
    fn meant(&self, rows: RangeInclusive<usize>) -> Vec<Row> {
        let rows = self.rows.get(rows).unwrap_or_default();
        let goes_on = |row: Row, next: Row| match row {
            Row::File(file) => next.file() == file,
            Row::Hunk(..) => matches!(next, Row::Line(..)),
            _ => false,
        };
        rows.iter()
            .enumerate()
            .filter(|(ix, row)| !rows.get(ix + 1).is_some_and(|next| goes_on(**row, *next)))
            .map(|(_, row)| *row)
            .collect()
    }

    /// Puts everything in these rows into one of the new commits.
    pub fn assign(&mut self, rows: RangeInclusive<usize>, part: usize) {
        if part >= self.messages.len() {
            return;
        }
        let rows = self.meant(rows);
        let touched: HashSet<usize> = rows.iter().map(|row| row.file()).collect();
        self.past.push(
            touched
                .iter()
                .map(|file| (*file, self.goes[*file].clone()))
                .collect(),
        );
        if self.past.len() > MAX_STEPS {
            self.past.remove(0);
        }
        self.future.clear();
        for row in rows {
            let goes = &mut self.goes[row.file()];
            match row {
                Row::File(_) => goes.each().for_each(|own| *own = part),
                Row::Header(_) => goes.header = goes.header.map(|_| part),
                Row::Hunk(_, hunk) => goes.lines[hunk].iter_mut().flatten().for_each(|own| *own = part),
                Row::Line(_, hunk, line) => {
                    if let Some(own) = &mut goes.lines[hunk][line] {
                        *own = part;
                    }
                }
            }
        }
        for file in touched {
            self.goes[file].sum_up();
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }

    /// Takes back the last assignment. Messages have an undo of their own in the editor.
    pub fn undo(&mut self) {
        if let Some(step) = self.past.pop() {
            let step = self.exchange(step);
            self.future.push(step);
        }
    }

    pub fn redo(&mut self) {
        if let Some(step) = self.future.pop() {
            let step = self.exchange(step);
            self.past.push(step);
        }
    }

    fn exchange(&mut self, mut step: Step) -> Step {
        for (file, goes) in &mut step {
            std::mem::swap(&mut self.goes[*file], goes);
        }
        step
    }

    pub fn messages(&self) -> &[String] {
        &self.messages
    }

    pub fn set_message(&mut self, part: usize, text: &str) {
        if let Some(message) = self.messages.get_mut(part) {
            text.clone_into(message);
        }
    }

    /// The commit that gets whatever is not assigned.
    pub fn last(&self) -> usize {
        self.messages.len() - 1
    }

    /// Adds a commit before the last one and returns its position.
    pub fn add_part(&mut self) -> usize {
        let new = self.last();
        self.messages.insert(new, String::new());
        self.renumber(|part| if part >= new { part + 1 } else { part });
        new
    }

    /// Removes a commit; what it had goes into the last one, which cannot be removed.
    pub fn remove_part(&mut self, part: usize) {
        if part >= self.last() || self.messages.len() <= 2 {
            return;
        }
        self.messages.remove(part);
        let last = self.last();
        self.renumber(|own| match own.cmp(&part) {
            std::cmp::Ordering::Less => own,
            std::cmp::Ordering::Equal => last,
            std::cmp::Ordering::Greater => own - 1,
        });
    }

    fn renumber(&mut self, new: impl Fn(usize) -> usize) {
        // Earlier steps speak of commits with other numbers
        self.past.clear();
        self.future.clear();
        for goes in &mut self.goes {
            goes.each().for_each(|part| *part = new(*part));
            goes.sum_up();
        }
    }

    pub fn is_changed(&self) -> bool {
        self.messages.len() > 2
            || !self.messages[0].is_empty()
            || self.messages[1] != self.original
            || self.goes.iter().any(|goes| goes.all != Goes::To(1))
    }

    /// The number of files that each new commit changes.
    pub fn file_counts(&self) -> Vec<usize> {
        let mut counts = vec![0; self.messages.len()];
        for goes in &self.goes {
            match goes.all {
                Goes::To(part) => counts[part] += 1,
                Goes::Nowhere => {}
                Goes::Divided => {
                    let all = goes.header.iter().chain(goes.lines.iter().flatten().flatten());
                    for part in all.copied().collect::<HashSet<_>>() {
                        counts[part] += 1;
                    }
                }
            }
        }
        counts
    }

    pub fn problem(&self, counts: &[usize]) -> Option<SplitProblem> {
        if let Some(part) = counts.iter().position(|count| *count == 0) {
            return Some(SplitProblem::EmptyPart(part));
        }
        let empty = self.messages.iter().position(|message| message.trim().is_empty());
        empty.map(SplitProblem::NoMessage)
    }

    /// The parts as the core expects them, and the message of the last commit.
    pub fn plan(&self) -> (Vec<SplitPart>, String) {
        let last = self.last();
        let mut parts: Vec<SplitPart> = self.messages[..last]
            .iter()
            .map(|message| SplitPart {
                message: message.clone(),
                pieces: vec![],
            })
            .collect();
        for (file, goes) in self.goes.iter().enumerate() {
            for (ix, part) in parts.iter_mut().enumerate() {
                let header = goes.header == Some(ix);
                let lines: Vec<(usize, usize)> = goes
                    .lines
                    .iter()
                    .enumerate()
                    .flat_map(|(hunk, lines)| {
                        let own = lines.iter().enumerate();
                        own.filter(|(_, own)| **own == Some(ix))
                            .map(move |(line, _)| (hunk, line))
                    })
                    .collect();
                if header || !lines.is_empty() {
                    part.pieces.push(SplitPiece { file, header, lines });
                }
            }
        }
        (parts, self.messages[last].clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gitxium_core::model::{ChangeKind, DiffLine, FileChange, Hunk};

    fn file(path: &str, kind: ChangeKind, hunks: usize) -> FileDiff {
        let line = |kind| DiffLine {
            kind,
            old_line: Some(1),
            new_line: Some(1),
            text: String::new(),
            no_newline: false,
        };
        let hunk = Hunk {
            old_start: 1,
            old_count: 2,
            new_start: 1,
            new_count: 2,
            section: String::new(),
            lines: vec![
                line(LineKind::Context),
                line(LineKind::Removed),
                line(LineKind::Added),
            ],
        };
        FileDiff {
            change: FileChange {
                path: path.into(),
                old_path: (kind == ChangeKind::Renamed).then(|| "old".into()),
                kind,
                additions: None,
                deletions: None,
                is_submodule: false,
            },
            old_mode: Some("100644".into()),
            new_mode: Some("100644".into()),
            binary: hunks == 0,
            truncated: false,
            lossy: false,
            hunks: vec![hunk; hunks],
        }
    }

    fn draft() -> SplitDraft {
        let files = vec![
            file("text", ChangeKind::Modified, 2),
            file("moved", ChangeKind::Renamed, 1),
            file("picture", ChangeKind::Modified, 0),
        ];
        SplitDraft::new(files, "both".into())
    }

    fn row(draft: &SplitDraft, row: Row) -> usize {
        draft.rows().iter().position(|own| *own == row).unwrap()
    }

    #[test]
    fn files_blocks_and_lines_are_assigned() {
        let mut draft = draft();
        assert!(!draft.is_changed());
        assert_eq!(draft.file_counts(), [0, 3]);
        assert_eq!(draft.problem(&[0, 3]), Some(SplitProblem::EmptyPart(0)));
        let line = row(&draft, Row::Line(0, 0, 2));
        draft.assign(line..=line, 0);
        assert_eq!(draft.goes(Row::Line(0, 0, 2)), Goes::To(0));
        assert_eq!(draft.goes(Row::Hunk(0, 0)), Goes::Divided);
        assert_eq!(draft.goes(Row::Hunk(0, 1)), Goes::To(1));
        assert_eq!(draft.goes(Row::Line(0, 0, 0)), Goes::Nowhere);
        let hunk = row(&draft, Row::Hunk(0, 0));
        draft.assign(hunk..=hunk, 0);
        assert!(draft.is_in(hunk..=hunk + 3, 0));
        // From the name of the file to the first block, not the second one
        draft.assign(0..=hunk + 3, 1);
        draft.assign(0..=hunk + 3, 0);
        assert_eq!(draft.goes(Row::Hunk(0, 1)), Goes::To(1));
        let picture = row(&draft, Row::File(2));
        draft.assign(picture..=picture, 0);
        let header = row(&draft, Row::Header(1));
        draft.assign(header..=header, 0);
        assert_eq!(draft.file_counts(), [3, 2]);
        assert_eq!(
            draft.problem(&draft.file_counts()),
            Some(SplitProblem::NoMessage(0))
        );
        draft.set_message(0, "first");
        assert_eq!(draft.problem(&draft.file_counts()), None);
        let (parts, rest) = draft.plan();
        assert_eq!((parts.len(), rest.as_str()), (1, "both"));
        let piece = |file, header, lines: &[(usize, usize)]| SplitPiece {
            file,
            header,
            lines: lines.to_vec(),
        };
        assert_eq!(
            parts[0].pieces,
            [
                piece(0, false, &[(0, 1), (0, 2)]),
                piece(1, true, &[]),
                piece(2, true, &[])
            ]
        );
    }

    #[test]
    fn commits_are_added_and_removed_without_losing_changes() {
        let mut draft = draft();
        let picture = row(&draft, Row::File(2));
        draft.assign(picture..=picture, 0);
        let new = draft.add_part();
        assert_eq!((new, draft.last()), (1, 2));
        assert_eq!(draft.goes(Row::File(0)), Goes::To(2));
        draft.assign(0..=0, new);
        assert_eq!(draft.file_counts(), [1, 1, 1]);
        draft.remove_part(0);
        assert_eq!(draft.file_counts(), [1, 2]);
        assert_eq!(draft.goes(Row::File(0)), Goes::To(0));
        // Two are the least, and the last one always stays
        draft.remove_part(0);
        draft.remove_part(1);
        assert_eq!(draft.messages().len(), 2);
        draft.assign(0..=draft.rows().len() - 1, 1);
        assert!(!draft.is_changed());
    }

    #[test]
    fn assignments_are_taken_back_one_by_one() {
        let mut draft = draft();
        draft.assign(0..=0, 0);
        let picture = row(&draft, Row::File(2));
        draft.assign(picture..=picture, 0);
        draft.undo();
        assert_eq!(draft.file_counts(), [1, 2]);
        draft.undo();
        assert!(!draft.is_changed() && !draft.can_undo());
        draft.redo();
        assert_eq!(draft.goes(Row::File(0)), Goes::To(0));
        draft.redo();
        assert_eq!(draft.file_counts(), [2, 1]);
        assert!(!draft.can_redo());
        draft.add_part();
        assert!(!draft.can_undo(), "the numbers mean other commits now");
    }

    #[test]
    fn a_folded_file_still_stands_for_its_lines() {
        let mut draft = draft();
        let count = draft.rows().len();
        draft.fold(0, true);
        assert_eq!(draft.rows().len(), count - 8);
        draft.assign(0..=0, 0);
        draft.fold(0, false);
        assert_eq!(draft.goes(Row::Line(0, 1, 1)), Goes::To(0));
        // Outside of the list nothing happens
        draft.assign(999..=1000, 0);
        assert!(!draft.is_in(999..=1000, 0));
    }
}
