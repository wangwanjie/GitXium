//! What it takes to look around in one version: the files its commit changed, compared with either parent or by the
//! merge itself, the lines to mark in a file, and who wrote its functions and types.

use std::{collections::BTreeSet, ops::Range, sync::LazyLock};

use regex::Regex;
use serde::Serialize;

use crate::{
    Repository, Result,
    blame::unquote,
    model::{
        BlameLine, ChangeKind, CommitDetail, DiffOptions, DiffSource, FileChange, FileDiff, LineKind, Oid,
    },
    runner::Cancel,
};

/// What a version is compared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// The first parent, or nothing at all for the first commit.
    #[default]
    First,
    /// Another parent of a merge, counted from 1 for the second one.
    Parent(usize),
    /// All parents at once: what the merge itself decided.
    Merge,
}

impl Basis {
    /// What there is to choose from.
    pub fn all(parents: usize) -> Vec<Self> {
        let mut all = vec![Self::First];
        all.extend((1..parents).map(Self::Parent));
        if parents > 1 {
            all.push(Self::Merge);
        }
        all
    }

    /// The diff to show. That of a merge itself has two old sides, so the first parent stands for them.
    pub fn source(self, commit: &str, parents: &[Oid]) -> DiffSource {
        let other = match self {
            Self::Parent(ix) => parents.get(ix),
            Self::First | Self::Merge => None,
        };
        match other {
            Some(parent) => DiffSource::Range {
                from: parent.clone(),
                to: commit.to_owned(),
                three_dot: false,
            },
            None => DiffSource::Commit {
                id: commit.to_owned(),
            },
        }
    }
}

/// Where a file differs, in lines of the version looked at, counted from 0.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LineMarks {
    /// New lines, in order.
    pub added: Vec<Range<usize>>,
    /// Lines in front of which others are gone, where nothing came in their place.
    pub removed: Vec<usize>,
}

impl LineMarks {
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.removed.is_empty()
    }

    fn of(diff: &FileDiff) -> Self {
        let mut marks = Self::default();
        for hunk in &diff.hunks {
            // Without lines the start names the line before the place
            let mut next = hunk.new_start as usize - usize::from(hunk.new_count > 0 && hunk.new_start > 0);
            let mut gone = false;
            for line in &hunk.lines {
                match line.kind {
                    LineKind::Removed => {
                        gone = true;
                        continue;
                    }
                    LineKind::Added => match marks.added.last_mut() {
                        Some(last) if last.end == next => last.end += 1,
                        _ => marks.added.push(next..next + 1),
                    },
                    LineKind::Context => {
                        if gone && marks.added.last().is_none_or(|last| last.end != next) {
                            marks.removed.push(next);
                        }
                    }
                }
                gone = gone && line.kind == LineKind::Added;
                next += 1;
            }
            if gone && marks.added.last().is_none_or(|last| last.end != next) {
                marks.removed.push(next);
            }
        }
        marks
    }

    /// Only what is marked in both.
    fn common(&self, other: &Self) -> Self {
        let mut added: Vec<Range<usize>> = vec![];
        let (mut one, mut two) = (self.added.iter().peekable(), other.added.iter().peekable());
        while let (Some(a), Some(b)) = (one.peek(), two.peek()) {
            let both = a.start.max(b.start)..a.end.min(b.end);
            if a.end <= b.end {
                one.next();
            } else {
                two.next();
            }
            if !both.is_empty() {
                added.push(both);
            }
        }
        let removed = self.removed.iter().filter(|line| other.removed.contains(line));
        Self {
            added,
            removed: removed.copied().collect(),
        }
    }
}

impl Repository {
    /// The files a version changed, going by `basis`. Counts of lines are missing for what a merge itself did.
    pub fn changes_against(
        &self,
        detail: &CommitDetail,
        basis: Basis,
        cancel: &Cancel,
    ) -> Result<Vec<FileChange>> {
        match basis {
            Basis::First => Ok(detail.files.clone()),
            Basis::Parent(_) => self.changed_files(&basis.source(&detail.id, &detail.parents)),
            Basis::Merge => self.merge_changes(&detail.id, cancel),
        }
    }

    /// Files whose content in a merge comes from none of its parents alone, such as those with a conflict.
    fn merge_changes(&self, commit: &str, cancel: &Cancel) -> Result<Vec<FileChange>> {
        let repo = self.offline();
        let commit = repo.resolve(commit)?;
        let mut files: Vec<FileChange> = vec![];
        repo.git()
            .args(["-c", "core.quotePath=false"])
            .args(["diff-tree", "--cc", "-p", "-U0", "-r", "--no-commit-id"])
            .args(["--no-color", "--no-ext-diff", "--no-textconv", &commit, "--"])
            .cancel(cancel)
            .stream(b'\n', |line| {
                // Lines of files begin with a sign or a space, so that only heads look like this
                if let Some(name) = line.strip_prefix(b"diff --cc ") {
                    files.push(FileChange {
                        path: unquote(&String::from_utf8_lossy(name)),
                        old_path: None,
                        kind: ChangeKind::Modified,
                        additions: None,
                        deletions: None,
                        is_submodule: false,
                    });
                } else if let Some(file) = files.last_mut() {
                    if line.starts_with(b"new file mode ") {
                        file.kind = ChangeKind::Added;
                    } else if line.starts_with(b"deleted file mode ") {
                        file.kind = ChangeKind::Deleted;
                    }
                }
                true
            })?;
        Ok(files)
    }

    /// The lines of a file to mark. A file the version did not change has none.
    pub fn line_marks(&self, commit: &str, parents: &[Oid], basis: Basis, path: &str) -> Result<LineMarks> {
        let repo = self.offline();
        let marks = |basis: Basis| {
            let options = DiffOptions {
                context: 0,
                ..DiffOptions::default()
            };
            match repo.file_diff(&basis.source(commit, parents), path, options) {
                Ok(diff) => Ok(LineMarks::of(&diff)),
                Err(error) if error.code == crate::ErrorCode::NotFound => Ok(LineMarks::default()),
                Err(error) => Err(error),
            }
        };
        if basis != Basis::Merge {
            return marks(basis);
        }
        let mut common = marks(Basis::First)?;
        for ix in 1..parents.len() {
            if common.is_empty() {
                break;
            }
            common = common.common(&marks(Basis::Parent(ix))?);
        }
        Ok(common)
    }
}

/// A function or type in a text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Landmark {
    /// Its first line with the comments and attributes that belong to it, counted from 0.
    pub top: usize,
    /// The line with its name.
    pub line: usize,
    /// After its last line.
    pub end: usize,
}

/// Who wrote a landmark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Story {
    pub landmark: Landmark,
    /// Who changed it last, and when.
    pub author: String,
    pub time: i64,
    pub commit: Oid,
    pub authors: usize,
    pub commits: usize,
}

/// Files where a line that begins like a definition is one, and not a sentence.
const CODE: &[&str] = &[
    "rs", "go", "py", "pyi", "js", "jsx", "mjs", "cjs", "ts", "tsx", "vue", "svelte", "java", "kt", "kts",
    "swift", "c", "h", "cc", "cpp", "cxx", "hpp", "m", "mm", "cs", "rb", "php", "scala", "dart", "lua",
    "zig", "ex", "exs",
];

static DEFINITION: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"^\s*(?:(?:pub(?:\([^)]*\))?|export|default|declare|async|static|public|private|fileprivate|protected|",
        r#"internal|final|abstract|open|override|virtual|inline|const|unsafe|extern(?:\s+"[^"]*")?|sealed|partial|"#,
        r"data|suspend|local)\s+)*",
        r"(?:(?:fn|func|function\*?|fun|def|defp|class|struct|enum|union|trait|interface|protocol|extension|impl|",
        r"object|module|defmodule|namespace|record|actor|type)\b[\s<(*]*[A-Za-z_$~]|macro_rules!|@(?:interface|implementation)\b)",
    ))
    .ok()
});

fn indent(line: &str) -> usize {
    let blank = line.len() - line.trim_start().len();
    line[..blank].chars().map(|c| if c == '\t' { 4 } else { 1 }).sum()
}

/// Finds functions and types by how their lines begin. This knows no grammar, so it misses some rather than guess.
pub fn landmarks(path: &str, text: &str) -> Vec<Landmark> {
    let extension = path
        .rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase());
    let (Some(extension), Some(definition)) = (extension, DEFINITION.as_ref()) else {
        return vec![];
    };
    if !CODE.contains(&extension.as_str()) {
        return vec![];
    }
    let lines: Vec<&str> = text.lines().collect();
    let belongs = |line: &str| {
        let line = line.trim_start();
        ["//", "#[", "@", "/*", "*"]
            .iter()
            .any(|start| line.starts_with(start))
            || (line.starts_with('#') && matches!(extension.as_str(), "py" | "pyi" | "rb" | "ex" | "exs"))
    };
    let mut found = vec![];
    for (line, text) in lines.iter().enumerate() {
        // A minified file has no lines worth looking at
        if text.len() > 400 || belongs(text) || !definition.is_match(text) {
            continue;
        }
        let mut top = line;
        while top > 0 && belongs(lines[top - 1]) {
            top -= 1;
        }
        let depth = indent(text);
        let mut end = line + 1;
        while end < lines.len() {
            let below = lines[end];
            if !below.trim().is_empty() && indent(below) <= depth {
                // What only closes it still is part of it
                let closing = below.trim_start().starts_with(['}', ')', ']', '{']) || below.trim() == "end";
                if !closing {
                    break;
                }
                end += 1;
                if !below.trim_start().starts_with([')', '{']) {
                    break;
                }
                continue;
            }
            end += 1;
        }
        while end > line + 1 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        found.push(Landmark { top, line, end });
    }
    found
}

/// Tells who wrote each landmark, from the blame of the same text.
pub fn stories(landmarks: Vec<Landmark>, blame: &[BlameLine]) -> Vec<Story> {
    landmarks
        .into_iter()
        .filter_map(|landmark| {
            let lines = blame.get(landmark.line..landmark.end.min(blame.len()))?;
            let last = lines.iter().max_by_key(|line| line.time)?;
            let authors: BTreeSet<&str> = lines.iter().map(|line| line.author.as_str()).collect();
            let commits: BTreeSet<&str> = lines.iter().map(|line| line.commit.as_str()).collect();
            Some(Story {
                author: last.author.clone(),
                time: last.time,
                commit: last.commit.clone(),
                authors: authors.len(),
                commits: commits.len(),
                landmark,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn open(repo: &TestRepo) -> Repository {
        Repository::open(repo.path()).unwrap()
    }

    #[test]
    fn marks_new_lines_and_places_where_lines_are_gone() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n2\n3\n4\n5\n6\n", "One");
        let two = repo.commit("a", "0\n1\n3\nfour\n5\n", "Two");
        let core = open(&repo);
        let detail = core.commit_detail(&two).unwrap();
        let marks = core.line_marks(&two, &detail.parents, Basis::First, "a").unwrap();
        // 0 is new, 2 is gone before 3, 4 was replaced, and 6 is gone at the end
        assert_eq!(marks.added, [0..1, 3..4]);
        assert_eq!(marks.removed, [2, 5]);
        // The first commit is all new, and what was not changed has no marks
        let first = &detail.parents[0];
        let marks = core.line_marks(first, &[], Basis::First, "a").unwrap();
        assert_eq!(marks.added.first(), Some(&(0..6)));
        assert_eq!((marks.added.len(), marks.removed.len()), (1, 0));
        repo.commit("b", "b\n", "Three");
        let three = core.commit_detail("HEAD").unwrap();
        assert!(
            core.line_marks(&three.id, &three.parents, Basis::First, "a")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn a_merge_is_compared_with_each_parent_and_with_both() {
        let repo = TestRepo::new();
        repo.commit("both", "a\nb\nc\nd\ne\n", "Base");
        repo.git(&["checkout", "-qb", "side"]);
        repo.commit("both", "side\nb\nc\nd\ne\n", "Side");
        repo.commit("only side", "s\n", "Side file");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("both", "main\nb\nc\nd\ne\n", "Main");
        repo.commit("only-main", "m\n", "Main file");
        // It conflicts, and is decided by hand
        let _ = std::process::Command::new("git")
            .args(["merge", "-q", "side"])
            .current_dir(repo.path())
            .output();
        repo.write("both", "by hand\nb\nc\nd\ne\n");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "Merge"]);
        let core = open(&repo);
        let detail = core.commit_detail("HEAD").unwrap();
        assert_eq!(
            Basis::all(detail.parents.len()),
            [Basis::First, Basis::Parent(1), Basis::Merge]
        );
        assert_eq!(Basis::all(1), [Basis::First]);
        assert_eq!(Basis::all(0), [Basis::First]);
        let names = |basis| {
            let mut names: Vec<String> = core
                .changes_against(&detail, basis, &Cancel::new())
                .unwrap()
                .into_iter()
                .map(|file| file.path)
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(Basis::First), ["both", "only side"]);
        assert_eq!(names(Basis::Parent(1)), ["both", "only-main"]);
        assert_eq!(names(Basis::Merge), ["both"]);
        let marks = |basis, path| core.line_marks(&detail.id, &detail.parents, basis, path).unwrap();
        assert_eq!(marks(Basis::Merge, "both").added.first(), Some(&(0..1)));
        // New to one parent only, so the merge did not decide about it
        assert_eq!(marks(Basis::First, "only side").added.first(), Some(&(0..1)));
        assert!(marks(Basis::Merge, "only side").is_empty());
    }

    #[test]
    fn marks_common_to_two_sides() {
        let marks = |added: &[Range<usize>], removed: &[usize]| LineMarks {
            added: added.to_vec(),
            removed: removed.to_vec(),
        };
        let one = marks(&[0..4, 6..9], &[5, 11]);
        let two = marks(&[2..3, 3..7, 8..20], &[11]);
        assert_eq!(one.common(&two), marks(&[2..3, 3..4, 6..7, 8..9], &[11]));
        assert!(one.common(&LineMarks::default()).is_empty());
    }

    #[test]
    fn finds_functions_and_types_with_what_belongs_to_them() {
        let text = "use a;\n\n/// Says\n#[derive(Debug)]\npub enum Word {\n    A,\n}\n\nimpl Word {\n    \
                    pub(crate) fn say(\n        &self,\n    ) -> u8 {\n        1\n    }\n}\n// type of thing\nlet function = 1;\n";
        let found: Vec<_> = landmarks("src/word.rs", text)
            .into_iter()
            .map(|mark| (mark.top, mark.line, mark.end))
            .collect();
        assert_eq!(found, [(2, 4, 7), (8, 8, 15), (9, 9, 14)]);
        let python = "# About\ndef one():\n    return 1\n\n\nclass Two:\n    x = 1\n";
        let found: Vec<_> = landmarks("a.py", python)
            .into_iter()
            .map(|mark| (mark.top, mark.line, mark.end))
            .collect();
        assert_eq!(found, [(0, 1, 3), (5, 5, 7)]);
        // Prose is not code
        assert!(landmarks("notes.md", "class of its own\n").is_empty());
        assert!(landmarks("Makefile", "function a\n").is_empty());
    }

    #[test]
    fn tells_who_wrote_a_function() {
        let repo = TestRepo::new();
        repo.commit("a.rs", "fn one() {\n    1\n}\n\nfn two() {\n    2\n}\n", "One");
        repo.write("a.rs", "fn one() {\n    11\n}\n\nfn two() {\n    2\n}\n");
        repo.git(&["add", "-A"]);
        repo.git(&["-c", "user.name=Somebody", "commit", "-qm", "Two"]);
        let core = open(&repo);
        let blame = core.blame("a.rs", Some("HEAD")).unwrap();
        let text = repo.read("a.rs");
        let found = stories(landmarks("a.rs", &text), &blame);
        let counts: Vec<_> = found.iter().map(|story| (story.authors, story.commits)).collect();
        assert_eq!(counts, [(2, 2), (1, 1)]);
        // A blame of something shorter must not lead outside of it
        assert!(stories(landmarks("a.rs", &text), &blame[..2]).len() < 2);
    }
}
