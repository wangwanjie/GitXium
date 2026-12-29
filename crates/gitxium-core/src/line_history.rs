//! The history of some lines or of one function, across renames of the file.

use serde::{Deserialize, Serialize};

use crate::{
    blame::unquote,
    diff::check_path,
    error::{ErrorCode, GitError, Result},
    history::Commit,
    model::{ChangeKind, DiffLine, DiffOptions, DiffSource, FileChange, FileDiff, Hunk, LineKind},
    repo::{Repository, check_revision},
    runner::Cancel,
};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LineRange {
    /// One-based, both ends included.
    Lines { start: u32, end: u32 },
    /// The first function whose heading contains this text.
    Function { name: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LineHistoryQuery {
    pub path: String,
    pub range: LineRange,
    /// The version the line numbers belong to. `None` means the file on disk, whose lines are first looked up in the
    /// latest commit.
    pub revision: Option<String>,
    pub limit: Option<usize>,
}

/// One commit that changed the lines, with only this part of its diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LineChange {
    pub commit: Commit,
    pub file: FileDiff,
}

/// Escapes text for the basic expressions `-L` takes. A colon would end the expression.
fn heading(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if r"\.[*^$:".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

impl Repository {
    /// Reports the commits that changed the lines, newest first, until the callback returns `false`.
    pub fn line_history(
        &self,
        query: &LineHistoryQuery,
        cancel: &Cancel,
        on_change: &mut dyn FnMut(LineChange) -> bool,
    ) -> Result<()> {
        check_path(&query.path)?;
        let mut path = query.path.clone();
        let mut range = query.range.clone();
        if let Some(revision) = &query.revision {
            check_revision(revision)?;
        } else {
            (path, range) = self.lines_in_head(path, range)?;
        }
        let range = match &range {
            LineRange::Lines { start, end } if *start == 0 || end < start => {
                return Err(GitError::invalid(format!("invalid lines: {start} to {end}"))
                    .with_hint("Lines count from 1, and the first must not be after the last."));
            }
            LineRange::Lines { start, end } => format!("{start},{end}"),
            LineRange::Function { name } if name.trim().is_empty() || name.contains(['\0', '\n']) => {
                return Err(GitError::invalid("a function needs a name"));
            }
            LineRange::Function { name } => format!(":{}", heading(name.trim())),
        };
        let start = self.resolve(query.revision.as_deref().unwrap_or("HEAD"))?;
        let mut git = self
            .git()
            .args([
                "-c",
                "log.showSignature=false",
                "-c",
                "diff.suppressBlankEmpty=false",
            ])
            .args([
                "log",
                "--encoding=UTF-8",
                "--no-ext-diff",
                "--no-textconv",
                "--no-color",
            ])
            .args(["--src-prefix=a/", "--dst-prefix=b/"])
            .arg("--format=%x00%H %at %P%x00%an%x00%ae%x00%s%x00")
            .arg(format!("-L{range}:{path}"));
        if let Some(limit) = query.limit {
            git = git.arg(format!("--max-count={limit}"));
        }
        let mut reader = Reader::default();
        let mut stopped = false;
        git.arg(start)
            .arg("--")
            .cancel(cancel)
            .stream(0, |record| {
                if let Some(change) = reader.feed(record) {
                    stopped = !on_change(change);
                }
                !stopped
            })
            .map_err(explain)?;
        if let Some(change) = reader.finish().filter(|_| !stopped) {
            on_change(change);
        }
        Ok(())
    }

    /// Finds lines of the file on disk in the latest commit. New lines stand for what they were inserted at.
    fn lines_in_head(&self, path: String, range: LineRange) -> Result<(String, LineRange)> {
        if self.head_commit()?.is_none() {
            return Err(uncommitted(&path));
        }
        let options = DiffOptions {
            context: 0,
            ..DiffOptions::default()
        };
        let diff = match self.file_diff(&DiffSource::Worktree, &path, options) {
            Ok(diff) => diff,
            // Unchanged
            Err(error) if error.code == ErrorCode::NotFound => return Ok((path, range)),
            Err(error) => return Err(error),
        };
        if matches!(diff.change.kind, ChangeKind::Added | ChangeKind::Untracked) {
            return Err(uncommitted(&path));
        }
        let path = diff.change.old_path.clone().unwrap_or(path);
        let LineRange::Lines { start, end } = range else {
            return Ok((path, range));
        };
        let (from, to) = (
            old_line(&diff.hunks, start, false),
            old_line(&diff.hunks, end, true),
        );
        // Lines that were only added have an end before their start, and the lines around them say most about them
        let (start, end) = (from.min(to).max(1), from.max(to).max(1));
        Ok((path, LineRange::Lines { start, end }))
    }
}

/// Where a line of the new version was in the old one. Within a changed block, that is its first or last old line.
fn old_line(hunks: &[Hunk], line: u32, last: bool) -> u32 {
    let mut shift = 0i64;
    for hunk in hunks {
        // A block without new lines sits after the line it names
        let first = hunk.new_start + u32::from(hunk.new_count == 0);
        if line < first {
            break;
        }
        if line < first + hunk.new_count {
            // Likewise for a block without old lines
            return if last && hunk.old_count > 0 {
                hunk.old_start + hunk.old_count - 1
            } else {
                hunk.old_start
            };
        }
        shift += i64::from(hunk.old_count) - i64::from(hunk.new_count);
    }
    u32::try_from(i64::from(line) + shift).unwrap_or(1)
}

fn uncommitted(path: &str) -> GitError {
    GitError::new(ErrorCode::NotFound, format!("{path} has not been committed yet"))
        .with_hint("Its history starts with the first commit that contains it.")
}

fn explain(mut error: GitError) -> GitError {
    if error.message.contains("has only") {
        error.code = ErrorCode::InvalidArgument;
        error.hint = Some("The file has fewer lines in this version.".into());
    } else if error.message.contains("no match") || error.message.contains("There is no path") {
        error.code = ErrorCode::NotFound;
        error.hint = Some("Check the name, and whether the file exists in this version.".into());
    }
    error
}

/// Puts commits together from their NUL-separated fields: ID and parents, name, email, subject and patch.
#[derive(Default)]
struct Reader {
    fields: Vec<String>,
    started: bool,
}

impl Reader {
    fn feed(&mut self, record: &[u8]) -> Option<LineChange> {
        let text = String::from_utf8_lossy(record).into_owned();
        if !self.started {
            // What comes before the first separator
            self.started = true;
            return None;
        }
        if self.fields.len() == 5 {
            let id = text.split(' ').next().unwrap_or_default();
            let is_commit = matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit());
            if !is_commit {
                // The file itself contains the separator
                self.fields[4].push('\0');
                self.fields[4].push_str(&text);
                return None;
            }
            let change = self.finish();
            self.fields.push(text);
            return change;
        }
        self.fields.push(text);
        None
    }

    fn finish(&mut self) -> Option<LineChange> {
        let fields = std::mem::take(&mut self.fields);
        let [head, author, email, subject, patch] = &fields[..] else {
            return None;
        };
        let mut head = head.split(' ').filter(|part| !part.is_empty());
        Some(LineChange {
            commit: Commit {
                id: head.next()?.to_owned(),
                time: head.next()?.parse().unwrap_or(0),
                parents: head.map(str::to_owned).collect(),
                author: author.as_str().into(),
                email: email.as_str().into(),
                subject: subject.clone(),
            },
            file: parse_patch(patch),
        })
    }
}

/// `None` for `/dev/null`, which stands for a file that does not exist on this side.
fn header_path(text: &str) -> Option<String> {
    let name = unquote(text.trim_end_matches('\t'));
    (name != "/dev/null").then(|| {
        name.split_once('/')
            .map_or(name.clone(), |(_, path)| path.to_owned())
    })
}

fn parse_patch(patch: &str) -> FileDiff {
    let (mut old_path, mut path) = (None, None);
    let mut hunks: Vec<Hunk> = vec![];
    let (mut old_left, mut new_left, mut old_line, mut new_line) = (0u32, 0u32, 0u32, 0u32);
    let (mut additions, mut deletions) = (0u32, 0u32);
    for line in patch.strip_suffix('\n').unwrap_or(patch).split('\n') {
        if old_left == 0 && new_left == 0 {
            if let Some(name) = line.strip_prefix("--- ") {
                old_path = header_path(name);
            } else if let Some(name) = line.strip_prefix("+++ ") {
                path = header_path(name);
            } else if let Some(hunk) = parse_header(line) {
                (old_left, new_left) = (hunk.old_count, hunk.new_count);
                (old_line, new_line) = (hunk.old_start, hunk.new_start);
                hunks.push(hunk);
            } else if line.starts_with('\\') {
                mark_no_newline(&mut hunks);
            }
            continue;
        }
        let kind = match line.as_bytes().first() {
            Some(b'+') => LineKind::Added,
            Some(b'-') => LineKind::Removed,
            Some(b'\\') => {
                mark_no_newline(&mut hunks);
                continue;
            }
            _ => LineKind::Context,
        };
        let (mut old, mut new) = (None, None);
        if kind != LineKind::Added {
            old = Some(old_line);
            old_line += 1;
            old_left = old_left.saturating_sub(1);
        }
        if kind != LineKind::Removed {
            new = Some(new_line);
            new_line += 1;
            new_left = new_left.saturating_sub(1);
        }
        additions += u32::from(kind == LineKind::Added);
        deletions += u32::from(kind == LineKind::Removed);
        if let Some(hunk) = hunks.last_mut() {
            hunk.lines.push(DiffLine {
                kind,
                old_line: old,
                new_line: new,
                text: line.get(1..).unwrap_or_default().to_owned(),
                no_newline: false,
            });
        }
    }
    let kind = match (&old_path, &path) {
        (None, _) => ChangeKind::Added,
        (_, None) => ChangeKind::Deleted,
        (Some(old), Some(new)) if old != new => ChangeKind::Renamed,
        _ => ChangeKind::Modified,
    };
    let name = path.clone().or_else(|| old_path.clone()).unwrap_or_default();
    FileDiff {
        change: FileChange {
            old_path: old_path.filter(|_| kind == ChangeKind::Renamed),
            path: name,
            kind,
            additions: Some(additions),
            deletions: Some(deletions),
            is_submodule: false,
        },
        old_mode: None,
        new_mode: None,
        binary: false,
        truncated: false,
        lossy: patch.contains('\u{fffd}'),
        hunks,
    }
}

fn mark_no_newline(hunks: &mut [Hunk]) {
    if let Some(line) = hunks.last_mut().and_then(|hunk| hunk.lines.last_mut()) {
        line.no_newline = true;
    }
}

/// `@@ -1,2 +3 @@ section`
fn parse_header(line: &str) -> Option<Hunk> {
    let (ranges, section) = line.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |text: &str| -> Option<(u32, u32)> {
        let (start, count) = text.split_once(',').unwrap_or((text, "1"));
        Some((start.parse().ok()?, count.parse().ok()?))
    };
    let ((old_start, old_count), (new_start, new_count)) = (range(old)?, range(new)?);
    Some(Hunk {
        old_start,
        old_count,
        new_start,
        new_count,
        section: section.trim_start().to_owned(),
        lines: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn run(repo: &TestRepo, query: &LineHistoryQuery) -> Result<Vec<LineChange>> {
        let mut found = vec![];
        repo.repo.line_history(query, &Cancel::new(), &mut |change| {
            found.push(change);
            true
        })?;
        Ok(found)
    }

    fn lines(path: &str, start: u32, end: u32) -> LineHistoryQuery {
        LineHistoryQuery {
            path: path.into(),
            range: LineRange::Lines { start, end },
            revision: Some("HEAD".into()),
            limit: None,
        }
    }

    fn subjects(found: &[LineChange]) -> Vec<&str> {
        found
            .iter()
            .map(|change| change.commit.subject.as_str())
            .collect()
    }

    fn sample() -> TestRepo {
        let repo = TestRepo::new();
        let code = |one: &str, two: &str| {
            format!("fn first() {{\n    {one}\n}}\n\nfn second(a: i32) {{\n    {two}\n}}\n")
        };
        repo.commit("old name.rs", &code("1", "2"), "Write");
        repo.commit("old name.rs", &code("10", "2"), "Change first");
        repo.git(&["mv", "old name.rs", "针.rs"]);
        repo.git(&["commit", "-qm", "Move"]);
        repo.commit("针.rs", &code("10", "20"), "Change second");
        repo
    }

    #[test]
    fn only_commits_that_touched_the_lines_are_reported() {
        let repo = sample();
        let found = run(&repo, &lines("针.rs", 5, 7)).unwrap();
        assert_eq!(subjects(&found), ["Change second", "Write"]);
        let change = &found[0];
        assert_eq!(change.file.change.path, "针.rs");
        assert_eq!(change.commit.parents.len(), 1);
        let texts: Vec<_> = change.file.hunks[0]
            .lines
            .iter()
            .map(|line| (line.kind, line.old_line, line.new_line, line.text.as_str()))
            .collect();
        assert_eq!(
            texts,
            [
                (LineKind::Context, Some(5), Some(5), "fn second(a: i32) {"),
                (LineKind::Removed, Some(6), None, "    2"),
                (LineKind::Added, None, Some(6), "    20"),
                (LineKind::Context, Some(7), Some(7), "}"),
            ]
        );
        assert_eq!(found[1].file.change.kind, ChangeKind::Added);
        assert_eq!(found[1].file.change.path, "old name.rs");
        assert_eq!(
            (found[1].file.change.additions, found[1].file.change.deletions),
            (Some(3), Some(0))
        );
    }

    #[test]
    fn functions_are_found_by_name() {
        let repo = sample();
        let function = |name: &str| LineHistoryQuery {
            range: LineRange::Function { name: name.into() },
            ..lines("针.rs", 0, 0)
        };
        assert_eq!(
            subjects(&run(&repo, &function("first")).unwrap()),
            ["Change first", "Write"]
        );
        assert_eq!(
            subjects(&run(&repo, &function("second(a: i32")).unwrap()).len(),
            2
        );
        assert_eq!(
            run(&repo, &function("f.rst")).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            run(&repo, &function(" ")).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }

    #[test]
    fn lines_on_disk_are_looked_up_in_the_last_commit() {
        let repo = sample();
        let text = repo.read("针.rs");
        // Three new lines above, and one within the function
        repo.write(
            "针.rs",
            format!(
                "// a\n// b\n// c\n{}",
                text.replace("    20\n", "    20\n    new\n")
            ),
        );
        let disk = |start, end| LineHistoryQuery {
            revision: None,
            ..lines("针.rs", start, end)
        };
        assert_eq!(
            subjects(&run(&repo, &disk(8, 11)).unwrap()),
            ["Change second", "Write"]
        );
        assert_eq!(
            subjects(&run(&repo, &disk(4, 6)).unwrap()),
            ["Change first", "Write"]
        );
        // Lines that exist nowhere else yet
        assert!(!run(&repo, &disk(1, 2)).unwrap().is_empty());
        assert_eq!(
            subjects(&run(&repo, &disk(10, 10)).unwrap()),
            ["Change second", "Write"]
        );
        repo.write("fresh", "x\n");
        let fresh = LineHistoryQuery {
            path: "fresh".into(),
            ..disk(1, 1)
        };
        assert_eq!(run(&repo, &fresh).unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn wrong_input_limits_and_stopping() {
        let repo = sample();
        let code = |query: LineHistoryQuery| run(&repo, &query).unwrap_err().code;
        assert_eq!(code(lines("针.rs", 3, 2)), ErrorCode::InvalidArgument);
        assert_eq!(code(lines("针.rs", 0, 2)), ErrorCode::InvalidArgument);
        assert_eq!(code(lines("针.rs", 500, 501)), ErrorCode::InvalidArgument);
        assert_eq!(code(lines("gone", 1, 1)), ErrorCode::NotFound);
        assert_eq!(code(lines("../x", 1, 1)), ErrorCode::InvalidArgument);
        let limited = LineHistoryQuery {
            limit: Some(1),
            ..lines("针.rs", 1, 7)
        };
        assert_eq!(run(&repo, &limited).unwrap().len(), 1);
        let mut seen = 0;
        repo.repo
            .line_history(&lines("针.rs", 1, 7), &Cancel::new(), &mut |_| {
                seen += 1;
                false
            })
            .unwrap();
        assert_eq!(seen, 1);
        let cancel = Cancel::new();
        cancel.cancel();
        let stopped = repo
            .repo
            .line_history(&lines("针.rs", 1, 7), &cancel, &mut |_| true);
        assert_eq!(stopped.unwrap_err().code, ErrorCode::Cancelled);
    }

    #[test]
    fn old_lines_are_found_around_changes() {
        let hunk = |old_start, old_count, new_start, new_count| Hunk {
            old_start,
            old_count,
            new_start,
            new_count,
            section: String::new(),
            lines: vec![],
        };
        // Two lines inserted after line 1, lines 5 and 6 replaced by one, line 9 deleted
        let hunks = [hunk(1, 0, 2, 2), hunk(5, 2, 7, 1), hunk(9, 1, 9, 0)];
        let at = |line| (old_line(&hunks, line, false), old_line(&hunks, line, true));
        assert_eq!(at(1), (1, 1));
        assert_eq!(at(2), (1, 1));
        assert_eq!(at(4), (2, 2));
        assert_eq!(at(7), (5, 6));
        assert_eq!(at(8), (7, 7));
        assert_eq!(at(9), (8, 8));
        assert_eq!(at(10), (10, 10));
    }
}
