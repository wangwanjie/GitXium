//! Structured diffs.

use std::{
    borrow::Cow,
    collections::{HashMap, HashSet},
    path::{Component, Path},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use encoding_rs::Encoding;

use crate::{
    content::is_missing_object,
    error::{ErrorCode, GitError, Result},
    model::{
        ChangeKind, DiffLine, DiffOptions, DiffSource, FileChange, FileDiff, Hunk, LineKind, Whitespace,
    },
    repo::{Repository, check_revision},
    runner::Git,
};

/// Git looks for a NUL byte in this many leading bytes to decide that a file is binary.
const BINARY_PROBE: usize = 8000;
/// Git treats larger files as binary (`core.bigFileThreshold`); reading them would also exhaust memory.
const BIG_FILE: u64 = 512 * 1024 * 1024;
/// Untracked files above this size are listed without line counts.
const COUNT_FILE_LIMIT: u64 = 4 * 1024 * 1024;
/// Untracked files beyond this number are listed without line counts, so a missing ignore rule cannot stall status.
const COUNT_FILES: usize = 2000;

/// Options of a diff together with how to read its bytes.
#[derive(Clone, Copy)]
pub(crate) struct Reading {
    pub options: DiffOptions,
    /// `None` reads UTF-8. Must be an encoding in which a newline byte always is a newline.
    pub encoding: Option<&'static Encoding>,
}

impl From<DiffOptions> for Reading {
    fn from(options: DiffOptions) -> Self {
        Self {
            options,
            encoding: None,
        }
    }
}

impl Reading {
    /// The text of a line, and whether it differs from the bytes when it is written as UTF-8 again.
    fn text<'a>(&self, line: &'a [u8]) -> (Cow<'a, str>, bool) {
        match self.encoding {
            Some(encoding) => (encoding.decode_without_bom_handling(line).0, true),
            None => {
                let text = String::from_utf8_lossy(line);
                // `from_utf8_lossy` only allocates when it had to replace something
                let lossy = matches!(text, Cow::Owned(_));
                (text, lossy)
            }
        }
    }
}

/// How git is told which whitespace to ignore.
pub(crate) fn whitespace_flag(whitespace: Whitespace) -> Option<&'static str> {
    match whitespace {
        Whitespace::Exact => None,
        Whitespace::AtLineEnd => Some("--ignore-space-at-eol"),
        Whitespace::Amount => Some("-b"),
        Whitespace::All => Some("-w"),
    }
}

impl Repository {
    /// Changed files with line counts. `Unstaged` and `Worktree` include untracked files.
    pub fn changed_files(&self, source: &DiffSource) -> Result<Vec<FileChange>> {
        if !includes_untracked(source) {
            return self.tracked_changes(source, &[]);
        }
        let (tracked, untracked) = join(|| self.tracked_changes(source, &[]), || self.untracked(&[]));
        let mut changes = tracked?;
        changes.extend(self.untracked_changes(untracked?));
        Ok(changes)
    }

    /// Diff of one file; pass the new path for renames. Fails with `NotFound` when the path has no changes.
    pub fn file_diff(&self, source: &DiffSource, path: &str, options: DiffOptions) -> Result<FileDiff> {
        self.read_diff(source, path, options.into())
    }

    pub(crate) fn read_diff(&self, source: &DiffSource, path: &str, reading: Reading) -> Result<FileDiff> {
        let options = reading.options;
        let pick = |diffs: Vec<FileDiff>| diffs.into_iter().find(|diff| diff.change.path == path);
        if let Some(diff) = pick(self.tracked_diffs(source, reading, &[path])?) {
            if diff.change.kind != ChangeKind::Added {
                return Ok(diff);
            }
            // Limited to one path git cannot see the other side of a rename, so an addition needs a second look
            if let Some(old) = self.rename_source(source, path)?
                && let Some(renamed) = pick(self.tracked_diffs(source, reading, &[&old, path])?)
            {
                return Ok(renamed);
            }
            return Ok(diff);
        }
        if includes_untracked(source)
            && let Some(diff) = pick(self.untracked_diffs(self.untracked(&[path])?, reading)?)
        {
            return Ok(diff);
        }
        if options.whitespace() != Whitespace::Exact {
            // The file did change, but only in whitespace
            let exact = DiffOptions {
                ignore_whitespace: false,
                whitespace: Whitespace::Exact,
                max_lines: 1,
                ..options
            };
            let mut diff = self.read_diff(source, path, exact.into())?;
            diff.hunks.clear();
            diff.truncated = false;
            diff.change.additions = diff.change.additions.map(|_| 0);
            diff.change.deletions = diff.change.deletions.map(|_| 0);
            return Ok(diff);
        }
        Err(
            GitError::new(ErrorCode::NotFound, format!("no changes in {path:?}"))
                .with_hint("Refresh the status; the file may have been changed or committed already."),
        )
    }

    /// Diffs of all files.
    pub fn diff(&self, source: &DiffSource, options: DiffOptions) -> Result<Vec<FileDiff>> {
        if !includes_untracked(source) {
            return self.tracked_diffs(source, options.into(), &[]);
        }
        let (tracked, untracked) = join(
            || self.tracked_diffs(source, options.into(), &[]),
            || self.untracked_diffs(self.untracked(&[])?, options.into()),
        );
        let mut diffs = tracked?;
        diffs.extend(untracked?);
        Ok(diffs)
    }

    /// Unified diff text for copying patches and for AI; cut at a line boundary beyond `max_bytes` (0 means unlimited).
    pub fn patch_text(&self, source: &DiffSource, paths: &[String], max_bytes: usize) -> Result<String> {
        let mut filter: Vec<&str> = paths.iter().map(String::as_str).collect();
        // Include the old side of renames, or they would show up as plain additions
        let renames = if paths.is_empty() {
            vec![]
        } else {
            self.renames(source)?
        };
        for (old, new) in &renames {
            if paths.contains(new) && !paths.contains(old) {
                filter.push(old);
            }
        }
        let mut text = String::new();
        let mut full = false;
        let mut append = |line: &str| {
            // Once a line did not fit, nothing after it may be added either
            full = full || (max_bytes != 0 && text.len() + line.len() + 1 > max_bytes);
            if full {
                return false;
            }
            text.push_str(line);
            text.push('\n');
            true
        };
        self.diff_command(source, &["-p"], &filter)?
            .stream(b'\n', |line| append(&String::from_utf8_lossy(line)))?;
        if includes_untracked(source) {
            let filter: Vec<&str> = paths.iter().map(String::as_str).collect();
            for diff in self.untracked_diffs(self.untracked(&filter)?, DiffOptions::default().into())? {
                if !addition_patch(&diff).iter().all(|line| append(line)) {
                    break;
                }
            }
        }
        Ok(text)
    }

    /// Changes git itself tracks, without untracked files.
    pub(crate) fn tracked_changes(&self, source: &DiffSource, paths: &[&str]) -> Result<Vec<FileChange>> {
        let counted = self
            .diff_command(source, &["--raw", "--numstat", "-z"], paths)?
            .run();
        match counted {
            Err(error) if self.is_offline() && is_missing_object(&error) => {
                let output = self.diff_command(source, &UNCOUNTED, paths)?.run()?;
                Ok(parse_entries(&output.stdout))
            }
            output => Ok(parse_changes(&output?.stdout)),
        }
    }

    fn tracked_diffs(&self, source: &DiffSource, reading: Reading, paths: &[&str]) -> Result<Vec<FileDiff>> {
        let diffs = self.diffs_within(source, reading, paths, None)?;
        Ok(diffs.unwrap_or_default())
    }

    /// With a limit in bytes, stops and returns nothing once git has written more than that, or more lines than the
    /// options allow.
    pub(crate) fn diffs_within(
        &self,
        source: &DiffSource,
        reading: Reading,
        paths: &[&str],
        limit: Option<u64>,
    ) -> Result<Option<Vec<FileDiff>>> {
        let context = format!("-U{}", reading.options.context);
        let mut args = vec!["--raw", "-p", "-z", &context];
        args.extend(whitespace_flag(reading.options.whitespace()));
        let mut parser = PatchParser::new(reading);
        let (mut bytes, mut over) = (0, false);
        self.diff_command(source, &args, paths)?.stream(b'\n', |line| {
            parser.feed(line);
            if let Some(limit) = limit {
                bytes += line.len() as u64 + 1;
                over = bytes > limit || parser.is_cut();
            }
            !over
        })?;
        Ok((!over).then(|| parser.finish()))
    }

    fn renames(&self, source: &DiffSource) -> Result<Vec<(String, String)>> {
        let output = self
            .diff_command(source, &["--raw", "-z", "--diff-filter=R"], &[])?
            .run()?;
        let mut pos = 0;
        let mut renames = vec![];
        while let Some((entry, next)) = RawEntry::parse(&output.stdout, pos) {
            pos = next;
            if let Some(old) = &entry.old_path {
                renames.push((lossy(old), lossy(&entry.path)));
            }
        }
        Ok(renames)
    }

    fn rename_source(&self, source: &DiffSource, path: &str) -> Result<Option<String>> {
        let renames = self.renames(source)?;
        Ok(renames
            .into_iter()
            .find(|(_, new)| new == path)
            .map(|(old, _)| old))
    }

    /// A `git diff` or `git show` for the source, immune to user configuration that changes the output format.
    pub(crate) fn diff_command(&self, source: &DiffSource, args: &[&str], paths: &[&str]) -> Result<Git> {
        let git = match source {
            DiffSource::Unstaged => {
                // For conflicts, compare with our side instead of printing a combined diff
                diff_base(self.git()).arg("diff").args(FORMAT_ARGS).arg("-2")
            }
            DiffSource::Staged => diff_base(self.git())
                .arg("diff")
                .args(FORMAT_ARGS)
                .arg("--cached"),
            DiffSource::Worktree => {
                let base = self.head_or_empty_tree()?;
                diff_base(self.git()).arg("diff").args(FORMAT_ARGS).arg(base)
            }
            DiffSource::Commit { id } => return self.show_command(id, "", args, paths),
            DiffSource::Range { from, to, three_dot } => {
                for revision in [from, to] {
                    check_revision(revision)?;
                    if revision.contains("..") {
                        return Err(GitError::invalid(format!(
                            "expected a single revision: {revision:?}"
                        )));
                    }
                }
                let git = diff_base(self.git()).arg("diff").args(FORMAT_ARGS);
                if *three_dot {
                    git.arg(format!("{from}...{to}"))
                } else {
                    git.args([from, to])
                }
            }
            DiffSource::Local {
                commit,
                staged,
                reverse,
            } => {
                let mut git = diff_base(self.git()).arg("diff").args(FORMAT_ARGS);
                if *reverse {
                    // Git swaps the prefixes along with the sides
                    git = git.args(["-R", "--src-prefix=b/", "--dst-prefix=a/"]);
                }
                if *staged {
                    git = git.arg("--cached");
                }
                if let Some(commit) = commit {
                    check_revision(commit)?;
                    git = git.arg(commit);
                }
                git
            }
            DiffSource::Restoring { id } => {
                let target = self.resolve(id)?;
                diff_base(self.git())
                    .arg("diff")
                    .args(FORMAT_ARGS)
                    .args(["-R", &target])
            }
        };
        Ok(git.args(args).arg("--").args(paths))
    }

    /// Shows a commit against its first parent, or the empty tree for root commits.
    pub(crate) fn show_command(
        &self,
        revision: &str,
        format: &str,
        args: &[&str],
        paths: &[&str],
    ) -> Result<Git> {
        check_revision(revision)?;
        Ok(diff_base(self.git())
            .args([
                "-c",
                "log.showSignature=false",
                "-c",
                "log.showRoot=true",
                "-c",
                "log.diffMerges=separate",
            ])
            .args(["show", "-m", "--first-parent", "--no-notes", "--encoding=UTF-8"])
            .arg(format!("--format={format}"))
            .args(FORMAT_ARGS)
            .args(args)
            .arg(format!("{revision}^{{commit}}"))
            .arg("--")
            .args(paths))
    }

    /// Whether HEAD points to a commit; false in a new repository or on an orphan branch.
    pub(crate) fn head_commit(&self) -> Result<Option<String>> {
        let output = self
            .git()
            .args(["rev-parse", "-q", "--verify", "HEAD^{commit}"])
            .output()?;
        Ok((output.code == 0).then(|| output.line()))
    }

    pub(crate) fn head_or_empty_tree(&self) -> Result<String> {
        match self.head_commit()? {
            Some(head) => Ok(head),
            None => self.empty_tree(),
        }
    }

    /// Asks git instead of hard-coding the ID, which differs between SHA-1 and SHA-256.
    pub(crate) fn empty_tree(&self) -> Result<String> {
        Ok(self
            .git()
            .args(["hash-object", "-t", "tree", "--stdin"])
            .stdin(vec![])
            .run()?
            .line())
    }

    /// Untracked files below the given paths, or all of them. Embedded repositories end with `/`.
    pub(crate) fn untracked(&self, paths: &[&str]) -> Result<Vec<String>> {
        let output = self
            .git()
            .args([
                "--literal-pathspecs",
                "ls-files",
                "-z",
                "--others",
                "--exclude-standard",
                "--",
            ])
            .args(paths)
            .run()?;
        Ok(output
            .stdout
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
            .map(lossy)
            .collect())
    }

    /// Describes untracked files, counting lines of those that are reasonably small.
    pub(crate) fn untracked_changes(&self, paths: Vec<String>) -> Vec<FileChange> {
        let indexed: Vec<_> = paths.into_iter().enumerate().collect();
        parallel(&indexed, |(index, path)| {
            let additions = if *index < COUNT_FILES {
                self.count_lines(path)
            } else {
                None
            };
            FileChange {
                path: path.clone(),
                old_path: None,
                kind: ChangeKind::Untracked,
                additions,
                deletions: additions.map(|_| 0),
                is_submodule: path.ends_with('/'),
            }
        })
    }

    fn count_lines(&self, path: &str) -> Option<u32> {
        let full = self.root().join(path);
        let meta = full.symlink_metadata().ok()?;
        if meta.is_symlink() {
            return Some(1);
        }
        if !meta.is_file() || meta.len() > COUNT_FILE_LIMIT {
            return None;
        }
        let data = std::fs::read(full).ok()?;
        if is_binary(&data) {
            return None;
        }
        let lines = memchr::memchr_iter(b'\n', &data).count();
        let partial = data.last().is_some_and(|byte| *byte != b'\n');
        Some(count(lines + usize::from(partial)))
    }

    fn untracked_diffs(&self, paths: Vec<String>, reading: Reading) -> Result<Vec<FileDiff>> {
        if paths.is_empty() {
            return Ok(vec![]);
        }
        let converted = self.converted_paths(&paths)?;
        parallel(&paths, |path| self.untracked_diff(path, &converted, reading))
            .into_iter()
            .collect()
    }

    /// Untracked files whose stored content may differ from the file on disk, or whose attributes affect diffs.
    fn converted_paths(&self, paths: &[String]) -> Result<HashSet<String>> {
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        let output = self
            .git()
            .args(["check-attr", "-z", "--stdin"])
            .args(["diff", "filter", "working-tree-encoding", "ident"])
            .stdin(input)
            .run()?;
        let fields: Vec<_> = output.stdout.split(|byte| *byte == 0).collect();
        Ok(fields
            .as_chunks::<3>()
            .0
            .iter()
            .filter(|field| field[2] != b"unspecified")
            .map(|field| lossy(field[0]))
            .collect())
    }

    /// Reading the file directly saves a process per file; git is only needed when it would convert the content.
    fn untracked_diff(&self, path: &str, converted: &HashSet<String>, reading: Reading) -> Result<FileDiff> {
        let full = self.root().join(path);
        let mut diff = FileDiff {
            change: FileChange {
                path: path.to_owned(),
                old_path: None,
                kind: ChangeKind::Untracked,
                additions: None,
                deletions: None,
                is_submodule: path.ends_with('/'),
            },
            old_mode: None,
            new_mode: None,
            binary: false,
            truncated: false,
            lossy: false,
            hunks: vec![],
        };
        // The file may vanish between listing and reading; report it without content instead of failing the whole diff
        let Ok(meta) = full.symlink_metadata() else {
            return Ok(diff);
        };
        if meta.is_dir() {
            diff.new_mode = Some("160000".into());
            return Ok(diff);
        }
        let data = if meta.is_symlink() {
            diff.new_mode = Some("120000".into());
            let Ok(target) = std::fs::read_link(&full) else {
                return Ok(diff);
            };
            target.into_os_string().into_encoded_bytes()
        } else {
            diff.new_mode = Some(file_mode(&meta).into());
            if meta.len() > BIG_FILE {
                diff.binary = true;
                return Ok(diff);
            }
            let Ok(data) = std::fs::read(&full) else {
                return Ok(diff);
            };
            // Line ending conversion only matters when there is a carriage return. `-` would mean standard input
            if (converted.contains(path) || memchr::memchr(b'\r', &data).is_some()) && path != "-" {
                return self.untracked_diff_by_git(path, diff, reading);
            }
            data
        };
        if is_binary(&data) {
            diff.binary = true;
            return Ok(diff);
        }
        fill_added(&mut diff, &data, reading);
        Ok(diff)
    }

    fn untracked_diff_by_git(&self, path: &str, mut diff: FileDiff, reading: Reading) -> Result<FileDiff> {
        let git = diff_base(self.git())
            .args(["diff", "--no-index"])
            .args(FORMAT_ARGS)
            .args(["--raw", "-p", "-z", "--", "/dev/null", path]);
        let output = git.output()?;
        // `--no-index` exits with 1 when the files differ
        if output.code > 1 || output.code < 0 {
            return Err(GitError::from_output(
                "git diff --no-index",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        if let Some(parsed) = parse_patch(&output.stdout, reading) {
            diff.change.additions = parsed.change.additions;
            diff.change.deletions = parsed.change.deletions;
            diff.binary = parsed.binary;
            diff.truncated = parsed.truncated;
            diff.lossy = parsed.lossy;
            diff.hunks = parsed.hunks;
        }
        Ok(diff)
    }
}

/// Fixes the output format regardless of user configuration, and disables external diff and textconv programs.
pub(crate) const FORMAT_ARGS: &[&str] = &[
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-relative",
    "--find-renames",
    "--submodule=short",
    "--inter-hunk-context=0",
    "--src-prefix=a/",
    "--dst-prefix=b/",
];

pub(crate) fn diff_base(git: Git) -> Git {
    git.args([
        // Paths containing `*`, `[` or a leading `:` are names, not patterns
        "--literal-pathspecs",
        // Otherwise `git diff` rewrites the index even with GIT_OPTIONAL_LOCKS=0, which would wake up the watcher
        "-c",
        "diff.autoRefreshIndex=false",
        "-c",
        "diff.suppressBlankEmpty=false",
    ])
}

fn includes_untracked(source: &DiffSource) -> bool {
    matches!(source, DiffSource::Unstaged | DiffSource::Worktree)
}

pub(crate) fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn count(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

pub(crate) fn is_binary(data: &[u8]) -> bool {
    memchr::memchr(0, &data[..data.len().min(BINARY_PROBE)]).is_some()
}

#[cfg(unix)]
fn file_mode(meta: &std::fs::Metadata) -> &'static str {
    use std::os::unix::fs::PermissionsExt;
    if meta.permissions().mode() & 0o100 == 0 {
        "100644"
    } else {
        "100755"
    }
}

#[cfg(not(unix))]
fn file_mode(_: &std::fs::Metadata) -> &'static str {
    "100644"
}

/// Rejects paths that would leave the worktree or reach into the git directory.
pub(crate) fn check_path(path: &str) -> Result<()> {
    let inside = !path.is_empty()
        && !path.contains('\0')
        && Path::new(path).components().all(|part| match part {
            Component::Normal(name) => !name.eq_ignore_ascii_case(".git"),
            Component::CurDir => true,
            _ => false,
        });
    if !inside {
        return Err(GitError::invalid(format!(
            "path is not inside the worktree: {path:?}"
        )));
    }
    Ok(())
}

/// Runs both closures at the same time.
pub(crate) fn join<A: Send, B: Send>(a: impl FnOnce() -> A + Send, b: impl FnOnce() -> B) -> (A, B) {
    thread::scope(|scope| {
        let handle = scope.spawn(a);
        let b = b();
        match handle.join() {
            Ok(a) => (a, b),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// Maps items on up to 8 threads, keeping their order.
fn parallel<T: Sync, R: Send>(items: &[T], run: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let workers = thread::available_parallelism()
        .map_or(4, usize::from)
        .min(8)
        .min(items.len());
    if workers <= 1 {
        return items.iter().map(run).collect();
    }
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = vec![];
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let Some(item) = items.get(index) else {
                return done;
            };
            done.push((index, run(item)));
        }
    };
    let mut results: Vec<(usize, R)> = thread::scope(|scope| {
        let handles: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
        handles
            .into_iter()
            .flat_map(|handle| match handle.join() {
                Ok(done) => done,
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    });
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

/// Fills in the hunk of a file that is entirely new.
fn fill_added(diff: &mut FileDiff, data: &[u8], reading: Reading) {
    let max_lines = reading.options.max_lines;
    diff.lossy = reading.encoding.is_some() || std::str::from_utf8(data).is_err();
    let total = {
        let lines = memchr::memchr_iter(b'\n', data).count();
        lines + usize::from(data.last().is_some_and(|byte| *byte != b'\n'))
    };
    diff.change.additions = Some(count(total));
    diff.change.deletions = Some(0);
    if total == 0 {
        return;
    }
    let shown = if max_lines == 0 {
        total
    } else {
        total.min(max_lines)
    };
    diff.truncated = shown < total;
    let ends_with_newline = data.ends_with(b"\n");
    let lines = data
        .split(|byte| *byte == b'\n')
        .take(shown)
        .enumerate()
        .map(|(index, line)| DiffLine {
            kind: LineKind::Added,
            old_line: None,
            new_line: Some(count(index + 1)),
            text: reading.text(line).0.into_owned(),
            no_newline: index + 1 == total && !ends_with_newline,
        })
        .collect();
    diff.hunks.push(Hunk {
        old_start: 0,
        old_count: 0,
        new_start: 1,
        new_count: count(total),
        section: String::new(),
        lines,
    });
}

/// Reads the hunks of one file from patch text that came from somewhere else, such as a hosting platform. Everything
/// before the first hunk is ignored; `change` says which file it is.
pub fn parse_file_patch(change: FileChange, patch: &str, max_lines: usize) -> FileDiff {
    let options = DiffOptions {
        max_lines,
        ..DiffOptions::default()
    };
    let mut parser = PatchParser::new(options.into());
    parser.raw = None;
    parser.seen = vec![true];
    parser.current = Some(0);
    parser.files = vec![FileDiff {
        change: change.clone(),
        old_mode: None,
        new_mode: None,
        binary: false,
        truncated: false,
        lossy: false,
        hunks: vec![],
    }];
    let body = patch.strip_suffix('\n').unwrap_or(patch);
    for line in body.split('\n') {
        // A second file would be taken for a part of this one
        if !line.starts_with("diff --git ") || parser.old_left > 0 || parser.new_left > 0 {
            parser.patch_line(line.as_bytes());
        }
    }
    let mut diff = parser.finish().pop().unwrap_or_else(|| FileDiff {
        change: change.clone(),
        old_mode: None,
        new_mode: None,
        binary: false,
        truncated: false,
        lossy: false,
        hunks: vec![],
    });
    // Counted by the platform over the whole file, while its patch may be cut
    diff.change.additions = change.additions.or(diff.change.additions);
    diff.change.deletions = change.deletions.or(diff.change.deletions);
    diff
}

/// Patch lines for an untracked file, in the format `git apply` accepts.
fn addition_patch(diff: &FileDiff) -> Vec<Cow<'_, str>> {
    let Some(mode) = diff.new_mode.as_deref().filter(|mode| *mode != "160000") else {
        return vec![];
    };
    let path = diff.change.path.as_bytes();
    let new = lossy(&quote(b"b/", path));
    let mut lines: Vec<Cow<'_, str>> = vec![
        lossy(&section_header(path, path)).into(),
        format!("new file mode {mode}").into(),
    ];
    if diff.binary {
        lines.push(format!("Binary files /dev/null and {new} differ").into());
    }
    for hunk in &diff.hunks {
        // A trailing tab tells patch tools where a name containing spaces ends
        let tab = if new.contains(' ') { "\t" } else { "" };
        lines.push("--- /dev/null".into());
        lines.push(format!("+++ {new}{tab}").into());
        let range = if hunk.new_count == 1 {
            "+1".to_owned()
        } else {
            format!("+1,{}", hunk.new_count)
        };
        lines.push(format!("@@ -0,0 {range} @@").into());
        for line in &hunk.lines {
            lines.push(format!("+{}", line.text).into());
            if line.no_newline {
                lines.push("\\ No newline at end of file".into());
            }
        }
    }
    lines
}

/// One record of `--raw -z`.
#[derive(Debug)]
struct RawEntry {
    old_mode: Option<String>,
    new_mode: Option<String>,
    status: u8,
    old_path: Option<Vec<u8>>,
    path: Vec<u8>,
}

impl RawEntry {
    /// Returns the entry at `pos` and the position after it; `None` when there is none or it is incomplete.
    fn parse(data: &[u8], pos: usize) -> Option<(Self, usize)> {
        let rest = data.get(pos..)?.strip_prefix(b":")?;
        let mut next = pos + 1;
        let mut fields = rest.split(|byte| *byte == 0);
        // The last field of the split has no terminator, so it may be cut short
        let mut terminated = memchr::memchr_iter(0, rest).take(3).count();
        let mut field = || {
            if terminated == 0 {
                return None;
            }
            terminated -= 1;
            let field = fields.next()?;
            next += field.len() + 1;
            Some(field)
        };
        let info = std::str::from_utf8(field()?).ok()?;
        let mut parts = info.split(' ');
        let mode = |text: &str| (text.bytes().any(|byte| byte != b'0')).then(|| text.to_owned());
        let old_mode = mode(parts.next()?);
        let new_mode = mode(parts.next()?);
        let status = *parts.nth(2)?.as_bytes().first()?;
        let first = field()?.to_vec();
        let (old_path, path) = if matches!(status, b'R' | b'C') {
            (Some(first), field()?.to_vec())
        } else {
            (None, first)
        };
        let entry = Self {
            old_mode,
            new_mode,
            status,
            old_path,
            path,
        };
        Some((entry, next))
    }

    fn change(&self) -> FileChange {
        let submodule = |mode: &Option<String>| mode.as_deref() == Some("160000");
        FileChange {
            path: lossy(&self.path),
            old_path: self.old_path.as_deref().map(lossy),
            kind: change_kind(self.status),
            additions: None,
            deletions: None,
            is_submodule: submodule(&self.old_mode) || submodule(&self.new_mode),
        }
    }

    /// Conflicts are reported twice: once as unmerged and once as a comparison with our side.
    fn continues(&self, previous: Option<&RawEntry>) -> bool {
        previous.is_some_and(|previous| previous.status == b'U' && previous.path == self.path)
    }
}

pub(crate) fn change_kind(status: u8) -> ChangeKind {
    match status {
        b'A' => ChangeKind::Added,
        b'D' => ChangeKind::Deleted,
        b'R' => ChangeKind::Renamed,
        b'C' => ChangeKind::Copied,
        b'T' => ChangeKind::TypeChanged,
        b'U' => ChangeKind::Conflicted,
        _ => ChangeKind::Modified,
    }
}

/// Parses `--raw --numstat -z` output, skipping anything before the first record.
fn raw_entries(data: &[u8]) -> (Vec<RawEntry>, usize) {
    // After a commit header, git inserts separators before the first record
    let mut pos = data
        .iter()
        .position(|byte| !matches!(byte, 0 | b'\n'))
        .unwrap_or(data.len());
    let mut entries: Vec<RawEntry> = vec![];
    while let Some((entry, next)) = RawEntry::parse(data, pos) {
        pos = next;
        if !entry.continues(entries.last()) {
            entries.push(entry);
        }
    }
    (entries, pos)
}

/// Arguments that list files without reading them, for partial clones that must not download anything.
pub(crate) const UNCOUNTED: [&str; 3] = ["--raw", "--no-renames", "-z"];

/// The files of `UNCOUNTED` output.
pub(crate) fn parse_entries(data: &[u8]) -> Vec<FileChange> {
    raw_entries(data).0.iter().map(RawEntry::change).collect()
}

pub(crate) fn parse_changes(data: &[u8]) -> Vec<FileChange> {
    let (entries, pos) = raw_entries(data);
    let mut counts: HashMap<&[u8], (Option<u32>, Option<u32>)> = HashMap::new();
    let mut fields = data[pos..].split(|byte| *byte == 0);
    while let Some(field) = fields.next() {
        let mut parts = field.splitn(3, |byte| *byte == b'\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let path = if path.is_empty() {
            // Renames print an empty name followed by the old and new paths
            fields.next();
            fields.next().unwrap_or_default()
        } else {
            path
        };
        let number = |bytes: &[u8]| std::str::from_utf8(bytes).ok()?.trim().parse().ok();
        counts.insert(path, (number(added), number(deleted)));
    }
    entries
        .iter()
        .filter_map(|entry| {
            let mut change = entry.change();
            match counts.get(entry.path.as_slice()) {
                Some((additions, deletions)) if !change.is_submodule => {
                    change.additions = *additions;
                    change.deletions = *deletions;
                }
                Some(_) => {}
                None if change.kind == ChangeKind::Conflicted => {}
                // Only the timestamp changed: git has not refreshed the index and found no difference
                None => return None,
            }
            Some(change)
        })
        .collect()
}

/// The only file in the output of `git diff --raw -p -z`.
pub(crate) fn parse_patch(output: &[u8], reading: Reading) -> Option<FileDiff> {
    let mut parser = PatchParser::new(reading);
    let body = output.strip_suffix(b"\n").unwrap_or(output);
    for line in body.split(|byte| *byte == b'\n') {
        parser.feed(line);
    }
    parser.finish().pop()
}

/// Streaming parser for `--raw -p -z` output, fed line by line.
///
/// Paths come from the raw section because patch headers are ambiguous. Patch sections follow the same order,
/// so each header only has to be compared with the expected one.
struct PatchParser {
    reading: Reading,
    /// Bytes of the raw section until it is complete.
    raw: Option<Vec<u8>>,
    entries: Vec<RawEntry>,
    files: Vec<FileDiff>,
    seen: Vec<bool>,
    cursor: usize,
    current: Option<usize>,
    old_left: u32,
    new_left: u32,
    old_line: u32,
    new_line: u32,
    additions: u32,
    deletions: u32,
    /// Lines kept for the current file.
    kept: usize,
    /// Whether the previous line was kept, so its missing newline can be recorded.
    last_kept: bool,
}

impl PatchParser {
    fn new(reading: Reading) -> Self {
        Self {
            reading,
            raw: Some(vec![]),
            entries: vec![],
            files: vec![],
            seen: vec![],
            cursor: 0,
            current: None,
            old_left: 0,
            new_left: 0,
            old_line: 0,
            new_line: 0,
            additions: 0,
            deletions: 0,
            kept: 0,
            last_kept: false,
        }
    }

    /// Lines of the current file were left out.
    fn is_cut(&self) -> bool {
        let file = self.current.and_then(|index| self.files.get(index));
        file.is_some_and(|file| file.truncated)
    }

    /// Takes one line without its newline.
    fn feed(&mut self, line: &[u8]) {
        if let Some(mut raw) = self.raw.take() {
            raw.extend_from_slice(line);
            match self.parse_raw(&raw) {
                Some(rest) => self.patch_line(&raw[rest..]),
                None => {
                    // A path contains a newline, so the section continues on the next line
                    raw.push(b'\n');
                    self.raw = Some(raw);
                }
            }
            return;
        }
        self.patch_line(line);
    }

    /// Returns where the patch starts, or `None` while the raw section is incomplete.
    fn parse_raw(&mut self, raw: &[u8]) -> Option<usize> {
        let mut entries: Vec<RawEntry> = vec![];
        let mut pos = 0;
        while raw.get(pos) == Some(&b':') {
            let (entry, next) = RawEntry::parse(raw, pos)?;
            pos = next;
            match entries.last_mut() {
                Some(previous) if entry.continues(Some(previous)) => {
                    previous.old_mode = entry.old_mode;
                    previous.new_mode = entry.new_mode;
                }
                _ => entries.push(entry),
            }
        }
        self.files = entries
            .iter()
            .map(|entry| FileDiff {
                change: entry.change(),
                old_mode: entry.old_mode.clone(),
                new_mode: entry.new_mode.clone(),
                binary: false,
                truncated: false,
                lossy: false,
                hunks: vec![],
            })
            .collect();
        self.seen = entries.iter().map(|entry| entry.status == b'U').collect();
        self.entries = entries;
        // A NUL separates the raw section from the patch
        Some(pos + usize::from(raw.get(pos) == Some(&0)))
    }

    fn patch_line(&mut self, line: &[u8]) {
        if self.old_left > 0 || self.new_left > 0 {
            self.content_line(line);
            return;
        }
        if line.starts_with(b"diff --git ") {
            self.start_file(line);
        } else if line.starts_with(b"@@ -") {
            self.start_hunk(line);
        } else if line.starts_with(b"\\") {
            self.mark_no_newline();
        } else if (line.starts_with(b"Binary files ") || line == b"GIT binary patch")
            && let Some(file) = self.current.and_then(|index| self.files.get_mut(index))
        {
            file.binary = true;
        }
    }

    fn start_file(&mut self, line: &[u8]) {
        let found = (self.cursor..self.entries.len()).find(|index| {
            let entry = &self.entries[*index];
            line == section_header(entry.old_path.as_deref().unwrap_or(&entry.path), &entry.path)
        });
        // Sections are in raw order, so the next file is the best guess should a header ever look different
        let index = found.unwrap_or(self.cursor);
        if self.current != Some(index) {
            self.finish_file();
            self.kept = 0;
        }
        self.last_kept = false;
        if index >= self.entries.len() {
            self.current = None;
            return;
        }
        self.current = Some(index);
        self.seen[index] = true;
        // Type changes have two sections with the same header: a deletion and an addition
        self.cursor = if self.entries[index].status == b'T' {
            index
        } else {
            index + 1
        };
    }

    fn start_hunk(&mut self, line: &[u8]) {
        let Some((ranges, section)) = parse_hunk_header(line) else {
            return;
        };
        let (old_start, old_count, new_start, new_count) = ranges;
        self.old_left = old_count;
        self.new_left = new_count;
        self.old_line = old_start;
        self.new_line = new_start;
        self.last_kept = false;
        let room = self.room();
        let Some(file) = self.current.and_then(|index| self.files.get_mut(index)) else {
            return;
        };
        if room == 0 {
            file.truncated = true;
            return;
        }
        file.hunks.push(Hunk {
            old_start,
            old_count,
            new_start,
            new_count,
            section,
            // Bounded, because the counts are not verified yet
            lines: Vec::with_capacity((old_count.max(new_count) as usize).min(room).min(4096)),
        });
    }

    fn room(&self) -> usize {
        let max_lines = self.reading.options.max_lines;
        if max_lines == 0 {
            usize::MAX
        } else {
            max_lines.saturating_sub(self.kept)
        }
    }

    fn content_line(&mut self, line: &[u8]) {
        let (kind, content) = match line.first() {
            Some(b'+') => (LineKind::Added, &line[1..]),
            Some(b'-') => (LineKind::Removed, &line[1..]),
            Some(b'\\') => {
                self.mark_no_newline();
                return;
            }
            Some(_) => (LineKind::Context, &line[1..]),
            None => (LineKind::Context, line),
        };
        let mut old_line = None;
        let mut new_line = None;
        if kind != LineKind::Added {
            old_line = Some(self.old_line);
            self.old_line = self.old_line.saturating_add(1);
            self.old_left = self.old_left.saturating_sub(1);
        }
        if kind != LineKind::Removed {
            new_line = Some(self.new_line);
            self.new_line = self.new_line.saturating_add(1);
            self.new_left = self.new_left.saturating_sub(1);
        }
        match kind {
            LineKind::Added => self.additions += 1,
            LineKind::Removed => self.deletions += 1,
            LineKind::Context => {}
        }
        let room = self.room();
        self.last_kept = false;
        let Some(file) = self.current.and_then(|index| self.files.get_mut(index)) else {
            return;
        };
        let (text, lossy) = self.reading.text(content);
        file.lossy |= lossy;
        if room == 0 {
            file.truncated = true;
            return;
        }
        if let Some(hunk) = file.hunks.last_mut() {
            hunk.lines.push(DiffLine {
                kind,
                old_line,
                new_line,
                text: text.into_owned(),
                no_newline: false,
            });
            self.kept += 1;
            self.last_kept = true;
        }
    }

    fn mark_no_newline(&mut self) {
        if !self.last_kept {
            return;
        }
        if let Some(line) = self
            .current
            .and_then(|index| self.files.get_mut(index))
            .and_then(|file| file.hunks.last_mut())
            .and_then(|hunk| hunk.lines.last_mut())
        {
            line.no_newline = true;
        }
    }

    fn finish_file(&mut self) {
        if let Some(file) = self.current.and_then(|index| self.files.get_mut(index))
            && !file.binary
            && !file.change.is_submodule
        {
            file.change.additions = Some(self.additions);
            file.change.deletions = Some(self.deletions);
        }
        self.additions = 0;
        self.deletions = 0;
    }

    fn finish(mut self) -> Vec<FileDiff> {
        self.finish_file();
        // Files without a section only have a new timestamp
        self.files
            .into_iter()
            .zip(self.seen)
            .filter_map(|(file, seen)| seen.then_some(file))
            .collect()
    }
}

type HunkRanges = (u32, u32, u32, u32);

/// Parses `@@ -1,2 +3,4 @@ section`.
fn parse_hunk_header(line: &[u8]) -> Option<(HunkRanges, String)> {
    let text = String::from_utf8_lossy(line);
    let (ranges, section) = text.strip_prefix("@@ -")?.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let range = |text: &str| -> Option<(u32, u32)> {
        match text.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let (old_start, old_count) = range(old)?;
    let (new_start, new_count) = range(new)?;
    let section = section.strip_prefix(' ').unwrap_or(section).to_owned();
    Some(((old_start, old_count, new_start, new_count), section))
}

fn section_header(old: &[u8], new: &[u8]) -> Vec<u8> {
    let mut header = b"diff --git ".to_vec();
    header.extend(quote(b"a/", old));
    header.push(b' ');
    header.extend(quote(b"b/", new));
    header
}

/// Quotes a path the way git does with `core.quotePath=false`.
fn quote(prefix: &[u8], path: &[u8]) -> Vec<u8> {
    let special = |byte: &u8| *byte < 0x20 || matches!(*byte, 0x7f | b'"' | b'\\');
    let mut out = Vec::with_capacity(prefix.len() + path.len() + 2);
    if !path.iter().any(special) {
        out.extend_from_slice(prefix);
        out.extend_from_slice(path);
        return out;
    }
    out.push(b'"');
    out.extend_from_slice(prefix);
    for byte in path {
        if !special(byte) {
            out.push(*byte);
            continue;
        }
        out.push(b'\\');
        match byte {
            0x07 => out.push(b'a'),
            0x08 => out.push(b'b'),
            b'\t' => out.push(b't'),
            b'\n' => out.push(b'n'),
            0x0b => out.push(b'v'),
            0x0c => out.push(b'f'),
            b'\r' => out.push(b'r'),
            b'"' | b'\\' => out.push(*byte),
            _ => out.extend(format!("{byte:03o}").bytes()),
        }
    }
    out.push(b'"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn exact() -> DiffOptions {
        DiffOptions::default()
    }

    fn unstaged(repo: &TestRepo, path: &str) -> FileDiff {
        repo.repo.file_diff(&DiffSource::Unstaged, path, exact()).unwrap()
    }

    /// Rebuilds both sides from a diff that has enough context to contain the whole file.
    fn rebuild(diff: &FileDiff) -> (String, String) {
        let (mut old, mut new) = (String::new(), String::new());
        for line in diff.hunks.iter().flat_map(|hunk| &hunk.lines) {
            let newline = if line.no_newline { "" } else { "\n" };
            if line.kind != LineKind::Added {
                old += &format!("{}{newline}", line.text);
            }
            if line.kind != LineKind::Removed {
                new += &format!("{}{newline}", line.text);
            }
        }
        (old, new)
    }

    #[test]
    fn content_round_trips_exactly() {
        let cases = [
            ("a\nb\nc\n", "a\nB\nc\n"),
            ("a\nb", "a\nb\n"),
            ("a\nb\n", "a\nb"),
            ("a", "b"),
            ("a\r\nb\r\n", "a\r\nc\n"),
            ("\n\n\n", "\n\nx\n\n"),
            ("", "only\n"),
            ("gone\n", ""),
            // Content that looks like patch syntax
            ("-- a\n@@ -1 +1 @@\n", "++ b\ndiff --git a/x b/x\n\\ No newline\n"),
            ("中文\t \n\u{feff}x\r\n", "中文 \n\u{2028}y\r"),
        ];
        for (old, new) in cases {
            let repo = TestRepo::new();
            repo.commit("f", old, "one");
            repo.write("f", new);
            let options = DiffOptions {
                context: 1000,
                ..exact()
            };
            let diff = repo.repo.file_diff(&DiffSource::Unstaged, "f", options).unwrap();
            assert_eq!(rebuild(&diff), (old.to_owned(), new.to_owned()));
            assert!(!diff.lossy);
            for hunk in &diff.hunks {
                let side = |kind| hunk.lines.iter().filter(|line| line.kind != kind).count() as u32;
                assert_eq!(hunk.old_count, side(LineKind::Added));
                assert_eq!(hunk.new_count, side(LineKind::Removed));
            }
        }
    }

    #[test]
    fn line_numbers_sections_and_counts() {
        let repo = TestRepo::new();
        let body: String = (1..=40).map(|n| format!("    line {n}\n")).collect();
        repo.commit("f.c", &format!("int main() {{\n{body}}}\n"), "one");
        let changed = body
            .replace("line 5\n", "five\n")
            .replace("line 30\n", "30a\n    30b\n");
        repo.write("f.c", format!("int main() {{\n{changed}}}\n"));
        let diff = unstaged(&repo, "f.c");
        assert_eq!(diff.hunks.len(), 2);
        assert_eq!((diff.change.additions, diff.change.deletions), (Some(3), Some(2)));
        assert_eq!(diff.hunks[1].section, "int main() {");
        let added: Vec<_> = diff.hunks[1]
            .lines
            .iter()
            .filter(|line| line.kind == LineKind::Added)
            .map(|line| (line.old_line, line.new_line))
            .collect();
        assert_eq!(added, [(None, Some(31)), (None, Some(32))]);
        assert_eq!(diff.hunks[1].lines.last().unwrap().old_line, Some(34));
        assert_eq!(diff.old_mode.as_deref(), Some("100644"));
    }

    #[cfg(unix)]
    #[test]
    fn unusual_paths_in_every_source() {
        let names = [
            "中文 文件.txt",
            "with \"quotes\" and \\.txt",
            "new\nline\ttab.txt",
            "[a]*?.txt",
            ":(top)x",
            "-dash",
            "dir with space/b",
        ];
        let repo = TestRepo::new();
        repo.commit("base", "x\n", "base");
        for name in names {
            repo.write(name, "one\n");
        }
        let check = |source: &DiffSource, kind: ChangeKind| {
            let files = repo.repo.changed_files(source).unwrap();
            let diffs = repo.repo.diff(source, exact()).unwrap();
            assert_eq!(files.len(), names.len(), "{source:?}");
            assert_eq!(diffs.len(), names.len(), "{source:?}");
            for name in names {
                let file = files.iter().find(|file| file.path == name).unwrap();
                assert_eq!((file.kind, file.additions), (kind, Some(1)), "{name:?}");
                let one = repo.repo.file_diff(source, name, exact()).unwrap();
                assert_eq!(Some(&one), diffs.iter().find(|diff| diff.change.path == name));
                assert_eq!(one.hunks[0].lines.last().unwrap().text, "one");
            }
        };
        check(&DiffSource::Unstaged, ChangeKind::Untracked);
        check(&DiffSource::Worktree, ChangeKind::Untracked);
        repo.git(&["add", "-A"]);
        check(&DiffSource::Staged, ChangeKind::Added);
        repo.git(&["commit", "-qm", "two"]);
        check(&DiffSource::Commit { id: "HEAD".into() }, ChangeKind::Added);
        check(
            &DiffSource::Range {
                from: "HEAD~1".into(),
                to: "HEAD".into(),
                three_dot: false,
            },
            ChangeKind::Added,
        );
    }

    #[test]
    fn rename_is_found_from_the_new_path() {
        let repo = TestRepo::new();
        repo.commit("old name", "1\n2\n3\n4\n5\n6\n", "one");
        repo.git(&["mv", "old name", "new name"]);
        repo.write("new name", "1\n2\n3\n4\n5\nsix\n");
        repo.git(&["add", "-A"]);
        let diff = repo
            .repo
            .file_diff(&DiffSource::Staged, "new name", exact())
            .unwrap();
        assert_eq!(diff.change.kind, ChangeKind::Renamed);
        assert_eq!(diff.change.old_path.as_deref(), Some("old name"));
        assert_eq!((diff.change.additions, diff.change.deletions), (Some(1), Some(1)));
        assert_eq!(
            repo.repo.changed_files(&DiffSource::Staged).unwrap(),
            [diff.change]
        );
        let patch = repo
            .repo
            .patch_text(&DiffSource::Staged, &["new name".into()], 0)
            .unwrap();
        assert!(patch.contains("rename from old name"), "{patch}");
    }

    #[cfg(unix)]
    #[test]
    fn mode_and_type_changes() {
        use std::os::unix::fs::PermissionsExt;
        let repo = TestRepo::new();
        repo.commit("run.sh", "x\n", "one");
        repo.commit("link", "x\n", "two");
        let script = repo.path().join("run.sh");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::remove_file(repo.path().join("link")).unwrap();
        std::os::unix::fs::symlink("run.sh", repo.path().join("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", repo.path().join("untracked")).unwrap();

        let mode = unstaged(&repo, "run.sh");
        assert_eq!(mode.old_mode.as_deref(), Some("100644"));
        assert_eq!(mode.new_mode.as_deref(), Some("100755"));
        assert!(mode.hunks.is_empty());

        let link = unstaged(&repo, "link");
        assert_eq!(link.change.kind, ChangeKind::TypeChanged);
        assert_eq!(link.new_mode.as_deref(), Some("120000"));
        assert_eq!(link.hunks.len(), 2);
        assert_eq!((link.change.additions, link.change.deletions), (Some(1), Some(1)));

        let untracked = unstaged(&repo, "untracked");
        assert_eq!(untracked.new_mode.as_deref(), Some("120000"));
        assert_eq!(untracked.hunks[0].lines[0].text, "nowhere");
        assert!(untracked.hunks[0].lines[0].no_newline);
        assert_eq!(repo.repo.diff(&DiffSource::Unstaged, exact()).unwrap().len(), 3);
    }

    #[test]
    fn binary_empty_and_non_utf8_files() {
        let repo = TestRepo::new();
        repo.commit("base", "", "one");
        repo.write("bin", b"a\0b");
        repo.write("empty", "");
        repo.write("gbk", b"\xd6\xd0\xce\xc4\n");
        for staged in [false, true] {
            let source = if staged {
                DiffSource::Staged
            } else {
                DiffSource::Unstaged
            };
            if staged {
                repo.git(&["add", "-A"]);
            }
            let get = |path| repo.repo.file_diff(&source, path, exact()).unwrap();
            let bin = get("bin");
            assert!(bin.binary && bin.hunks.is_empty());
            assert_eq!(bin.change.additions, None);
            let empty = get("empty");
            assert!(!empty.binary && empty.hunks.is_empty());
            assert_eq!(empty.change.additions, Some(0));
            let gbk = get("gbk");
            assert!(gbk.lossy);
            assert_eq!(gbk.hunks[0].lines.len(), 1);
            let files = repo.repo.changed_files(&source).unwrap();
            let counts: Vec<_> = files.iter().map(|file| file.additions).collect();
            assert_eq!(counts, [None, Some(0), Some(1)]);
        }
    }

    #[test]
    fn untracked_files_match_what_git_would_store() {
        let repo = TestRepo::new();
        repo.commit(
            ".gitattributes",
            "*.txt text\n*.dat -diff\n*.up filter=up\n",
            "one",
        );
        repo.git(&["config", "filter.up.clean", "tr a-z A-Z"]);
        repo.git(&["config", "core.safecrlf", "false"]);
        repo.write("a.txt", "x\r\ny\r\n");
        repo.write("b.raw", "x\r\n");
        repo.write("c.dat", "text\n");
        repo.write("d.up", "abc\n");
        repo.write("e", "no newline");
        let before = repo.repo.diff(&DiffSource::Unstaged, exact()).unwrap();
        assert_eq!(before.len(), 5);
        repo.git(&["add", "-A"]);
        for untracked in before {
            let mut staged = repo
                .repo
                .file_diff(&DiffSource::Staged, &untracked.change.path, exact())
                .unwrap();
            assert_eq!(staged.change.kind, ChangeKind::Added);
            staged.change.kind = ChangeKind::Untracked;
            assert_eq!(untracked, staged);
        }
    }

    #[test]
    fn user_configuration_does_not_change_the_result() {
        let repo = TestRepo::new();
        repo.commit("f", "a\n\nb\n", "one");
        repo.commit(".gitattributes", "f diff=custom\n", "two");
        repo.write("f", "a\n\nc\n");
        let expected = unstaged(&repo, "f");
        assert_eq!(expected.hunks[0].lines.len(), 4);
        for (key, value) in [
            ("diff.external", "false"),
            ("diff.custom.command", "false"),
            ("diff.custom.textconv", "false"),
            ("diff.noprefix", "true"),
            ("diff.mnemonicPrefix", "true"),
            ("diff.suppressBlankEmpty", "true"),
            ("diff.context", "0"),
            ("diff.renames", "false"),
            ("color.diff", "always"),
            ("diff.submodule", "log"),
            ("log.showSignature", "true"),
            ("log.diffMerges", "off"),
        ] {
            repo.git(&["config", key, value]);
        }
        assert_eq!(unstaged(&repo, "f"), expected);
        assert!(
            repo.repo
                .patch_text(&DiffSource::Unstaged, &[], 0)
                .unwrap()
                .contains("+c\n")
        );
    }

    #[test]
    fn root_and_merge_commits_compare_with_the_first_parent() {
        let repo = TestRepo::new();
        let root = repo.commit("a", "a\n", "root");
        repo.git(&["checkout", "-qb", "side"]);
        repo.commit("side", "s\n", "side");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("main", "m\n", "main");
        repo.git(&["merge", "-q", "--no-edit", "side"]);
        let paths = |id: &str| -> Vec<String> {
            let source = DiffSource::Commit { id: id.into() };
            let files = repo.repo.changed_files(&source).unwrap();
            let diffs = repo.repo.diff(&source, exact()).unwrap();
            assert_eq!(
                files,
                diffs.into_iter().map(|diff| diff.change).collect::<Vec<_>>()
            );
            files.into_iter().map(|file| file.path).collect()
        };
        assert_eq!(paths(&root), ["a"]);
        assert_eq!(paths("HEAD"), ["side"]);
        let range = |three_dot| {
            let source = DiffSource::Range {
                from: "HEAD^1".into(),
                to: "side".into(),
                three_dot,
            };
            repo.repo.changed_files(&source).unwrap().len()
        };
        assert_eq!((range(false), range(true)), (2, 1));
    }

    #[test]
    fn submodules_show_commit_ids() {
        let library = TestRepo::new();
        library.commit("lib", "1\n", "lib");
        let repo = TestRepo::new();
        repo.commit("a", "a\n", "one");
        let url = library.path().to_string_lossy().into_owned();
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &url,
            "sub",
        ]);
        let added = repo.repo.file_diff(&DiffSource::Staged, "sub", exact()).unwrap();
        assert!(added.change.is_submodule);
        assert_eq!(added.new_mode.as_deref(), Some("160000"));
        assert!(added.hunks[0].lines[0].text.starts_with("Subproject commit "));
        repo.git(&["commit", "-qm", "add"]);
        repo.write("sub/lib", "2\n");
        let status = repo.repo.status().unwrap();
        assert_eq!(status.unstaged.len(), 1);
        assert!(status.unstaged[0].is_submodule);
        let dirty = unstaged(&repo, "sub");
        assert!(dirty.hunks[0].lines[1].text.ends_with("-dirty"));
        assert_eq!(
            repo.repo.changed_files(&DiffSource::Unstaged).unwrap(),
            [dirty.change]
        );
    }

    #[test]
    fn truncation_keeps_exact_counts() {
        let repo = TestRepo::new();
        repo.commit("f", "", "one");
        let text: String = (0..100).map(|n| format!("{n}\n")).collect();
        repo.write("f", &text);
        repo.write("new", &text);
        let options = DiffOptions {
            max_lines: 10,
            ..exact()
        };
        for diff in repo.repo.diff(&DiffSource::Unstaged, options).unwrap() {
            assert!(diff.truncated);
            assert_eq!(diff.change.additions, Some(100));
            assert_eq!(diff.hunks[0].lines.len(), 10);
            assert!(!diff.hunks[0].lines[9].no_newline);
        }
        let options = DiffOptions {
            max_lines: 100,
            ..exact()
        };
        let whole = repo.repo.diff(&DiffSource::Unstaged, options).unwrap();
        assert!(whole.iter().all(|diff| !diff.truncated));
    }

    #[test]
    fn whitespace_only_changes_can_be_hidden() {
        let repo = TestRepo::new();
        repo.commit("f", "a b\nc\n", "one");
        repo.write("f", "a   b\nc\n");
        let options = DiffOptions {
            ignore_whitespace: true,
            ..exact()
        };
        let diff = repo.repo.file_diff(&DiffSource::Unstaged, "f", options).unwrap();
        assert!(diff.hunks.is_empty() && !diff.truncated);
        assert_eq!(diff.change.additions, Some(0));
        assert_eq!(unstaged(&repo, "f").change.additions, Some(1));
    }

    #[test]
    fn works_before_the_first_commit() {
        let repo = TestRepo::new();
        repo.write("staged", "s\n");
        repo.git(&["add", "staged"]);
        repo.write("new", "n\n");
        for (source, count) in [
            (DiffSource::Staged, 1),
            (DiffSource::Unstaged, 1),
            (DiffSource::Worktree, 2),
        ] {
            assert_eq!(
                repo.repo.diff(&source, exact()).unwrap().len(),
                count,
                "{source:?}"
            );
            assert_eq!(
                repo.repo.changed_files(&source).unwrap().len(),
                count,
                "{source:?}"
            );
        }
    }

    #[test]
    fn conflicts_compare_with_our_side() {
        let repo = TestRepo::new();
        repo.commit("f", "base\n", "base");
        repo.git(&["checkout", "-qb", "side"]);
        repo.commit("f", "theirs\n", "theirs");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("f", "ours\n", "ours");
        assert!(
            repo.repo
                .git()
                .writes()
                .args(["merge", "-q", "side"])
                .run()
                .is_err()
        );
        let diff = unstaged(&repo, "f");
        assert_eq!(diff.change.kind, ChangeKind::Conflicted);
        assert_eq!((diff.change.additions, diff.change.deletions), (Some(4), Some(0)));
        assert_eq!(repo.repo.diff(&DiffSource::Unstaged, exact()).unwrap(), [diff]);
        assert_eq!(repo.repo.changed_files(&DiffSource::Unstaged).unwrap().len(), 1);
        let staged = repo.repo.diff(&DiffSource::Staged, exact()).unwrap();
        assert_eq!(staged[0].change.kind, ChangeKind::Conflicted);
    }

    #[test]
    fn timestamps_alone_are_no_change_and_the_index_stays_untouched() {
        let repo = TestRepo::new();
        repo.commit("f", "same\n", "one");
        let index = repo.path().join(".git/index");
        let file = std::fs::File::options()
            .write(true)
            .open(repo.path().join("f"))
            .unwrap();
        file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000))
            .unwrap();
        let before = std::fs::read(&index).unwrap();
        for source in [DiffSource::Unstaged, DiffSource::Worktree] {
            assert!(repo.repo.changed_files(&source).unwrap().is_empty());
            assert!(repo.repo.diff(&source, exact()).unwrap().is_empty());
        }
        assert!(repo.repo.status().unwrap().is_clean());
        let error = repo
            .repo
            .file_diff(&DiffSource::Unstaged, "f", exact())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(std::fs::read(&index).unwrap(), before);
    }

    #[test]
    fn patches_apply_cleanly_and_are_cut_between_lines() {
        let repo = TestRepo::new();
        repo.commit("f", "1\n2\n", "one");
        repo.write("f", "1\n二\n");
        repo.write("new file", "a\nb");
        repo.write("empty", "");
        let patch = repo.repo.patch_text(&DiffSource::Worktree, &[], 0).unwrap();
        let clone = repo.sibling("clone");
        Git::bare()
            .writes()
            .args(["clone", "-q"])
            .arg(repo.path())
            .arg(&clone)
            .run()
            .unwrap();
        Git::at(&clone)
            .writes()
            .args(["apply", "-"])
            .stdin(patch.clone())
            .run()
            .unwrap();
        for name in ["f", "new file", "empty"] {
            assert_eq!(
                std::fs::read(clone.join(name)).unwrap(),
                std::fs::read(repo.path().join(name)).unwrap()
            );
        }
        for limit in (1..patch.len()).step_by(37) {
            let cut = repo.repo.patch_text(&DiffSource::Worktree, &[], limit).unwrap();
            assert!(cut.len() <= limit && patch.starts_with(&cut));
            assert!(cut.is_empty() || cut.ends_with('\n'));
        }
        let only = repo
            .repo
            .patch_text(&DiffSource::Worktree, &["new file".into()], 0)
            .unwrap();
        assert!(only.contains("new file") && !only.contains("a/f "));
    }

    #[test]
    fn rejects_revisions_that_look_like_options() {
        let repo = TestRepo::new();
        repo.commit("f", "1\n", "one");
        for bad in ["--output=x", "", "a..b"] {
            let source = DiffSource::Range {
                from: bad.into(),
                to: "HEAD".into(),
                three_dot: false,
            };
            let error = repo.repo.diff(&source, exact()).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument);
        }
        let source = DiffSource::Commit { id: "missing".into() };
        assert_eq!(
            repo.repo.diff(&source, exact()).unwrap_err().code,
            ErrorCode::NotFound
        );
    }
}
