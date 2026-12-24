//! Staging, unstaging and discarding.

use std::{collections::HashSet, fs, path::Path};

use crate::{
    error::{ErrorCode, GitError, Result},
    journal::{Raw, nul_joined, nul_split, unsaveable},
    model::{ChangeKind, DiffLine, DiffOptions, DiffSource, FileDiff, LineKind, LineSelection},
    repo::Repository,
    runner::Git,
};

/// Paths are file names, never patterns: a file called `[id].tsx` must not match anything else.
const LITERAL: &str = "--literal-pathspecs";
const FROM_STDIN: [&str; 2] = ["--pathspec-from-file=-", "--pathspec-file-nul"];

impl Repository {
    /// Stages paths, including additions and deletions; an empty list means everything.
    pub fn stage(&self, paths: &[String]) -> Result<()> {
        let paths = clean_paths(paths)?;
        self.mutate("stage", &summary(&paths), |git| {
            let git = git.args([LITERAL, "add", "-A"]);
            if paths.is_empty() {
                git.run()?;
            } else {
                git.args(FROM_STDIN).stdin(nul_joined(&paths)).run()?;
            }
            Ok(())
        })
    }

    /// Unstages paths; an empty list means everything. Works before the first commit.
    pub fn unstage(&self, paths: &[String]) -> Result<()> {
        let paths = clean_paths(paths)?;
        self.mutate("unstage", &summary(&paths), |git| {
            // Resetting by path keeps an unfinished merge, which a plain `git reset` would abandon
            let paths = if paths.is_empty() {
                vec![Raw::from(".")]
            } else {
                paths
            };
            git.args([LITERAL, "reset", "-q"])
                .args(FROM_STDIN)
                .stdin(nul_joined(&paths))
                .run()?;
            Ok(())
        })
    }

    /// Discards unstaged changes; untracked files are deleted (recoverable from the snapshot).
    pub fn discard(&self, paths: &[String]) -> Result<()> {
        let paths = clean_paths(paths)?;
        self.mutate("discard", &summary(&paths), |git| {
            // Filtering here instead of passing the paths avoids the command line length limit
            let list = |args: &[&str]| -> Result<Vec<Raw>> {
                let output = self.git().args(["ls-files", "-z"]).args(args).run()?;
                Ok(nul_split(&output.stdout)
                    .filter(|file| covers(&paths, file))
                    .collect())
            };
            let conflicts = list(&["-u"])?;
            if !conflicts.is_empty() {
                return Err(
                    GitError::new(ErrorCode::Conflict, "conflicted files cannot be discarded")
                        .with_hint("Resolve the conflicts or abort the operation first."),
                );
            }
            let modified: HashSet<Raw> = list(&["-m", "-d"])?.into_iter().collect();
            let untracked = list(&["-o", "--exclude-standard"])?;
            if modified.is_empty() && untracked.is_empty() {
                if paths.is_empty() || !list(&["-c"])?.is_empty() {
                    return Ok(());
                }
                return Err(
                    GitError::new(ErrorCode::NotFound, format!("no changes in {}", summary(&paths)))
                        .with_hint("Refresh the status; the file may have been changed already."),
                );
            }
            self.refuse_unsaveable(modified.iter().chain(&untracked))?;
            // Files added with `add -N` have no staged version to return to, so they count as untracked
            let intents: Vec<Raw> = {
                let output = self
                    .git()
                    .args(["diff", "--name-only", "-z", "--no-renames", "--diff-filter=A"])
                    .run()?;
                nul_split(&output.stdout)
                    .filter(|path| modified.contains(path))
                    .collect()
            };
            let tracked: Vec<&Raw> = modified.iter().filter(|path| !intents.contains(path)).collect();
            if !tracked.is_empty() {
                git.args([LITERAL, "restore", "--worktree"])
                    .args(FROM_STDIN)
                    .stdin(nul_joined(tracked))
                    .run()?;
            }
            if !intents.is_empty() {
                self.git()
                    .writes()
                    .args(["update-index", "--force-remove", "-z", "--stdin"])
                    .stdin(nul_joined(&intents))
                    .run()?;
            }
            // A trailing slash marks a nested repository, whose history no snapshot covers
            for path in intents
                .iter()
                .chain(untracked.iter().filter(|path| !path.0.ends_with(b"/")))
            {
                remove_file(self.root(), &path.under(self.root()))?;
            }
            Ok(())
        })
    }

    /// Stages hunks or lines; indices refer to `file_diff(Unstaged, path)` with default options.
    pub fn stage_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        self.edit_lines("stage.lines", path, selection, |repo| {
            repo.file_diff(&DiffSource::Unstaged, path, DiffOptions::default())
        })
    }

    /// Unstages hunks or lines; indices refer to `file_diff(Staged, path)`.
    pub fn unstage_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        self.edit_lines("unstage.lines", path, selection, |repo| {
            repo.file_diff(&DiffSource::Staged, path, DiffOptions::default())
        })
    }

    /// Discards hunks or lines; indices refer to `file_diff(Unstaged, path)`.
    pub fn discard_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        self.edit_lines("discard.lines", path, selection, |repo| {
            repo.file_diff(&DiffSource::Unstaged, path, DiffOptions::default())
        })
    }

    /// Applies the selected part of a diff to the index or the file on disk.
    fn edit_lines(
        &self,
        action: &str,
        path: &str,
        selection: &LineSelection,
        load: impl FnOnce(&Self) -> Result<FileDiff>,
    ) -> Result<()> {
        clean_paths(&[path.to_owned()])?;
        self.mutate(action, path, |git| {
            // Loaded under the lock, so the content cannot move below the selection
            let diff = load(self)?;
            check_editable(&diff)?;
            let selected = Selected::new(&diff, selection)?;
            match action {
                "stage.lines" => self.edit_index(git, path, &diff, &selected, Side::Old),
                "unstage.lines" => self.edit_index(git, path, &diff, &selected, Side::New),
                _ => self.edit_file(path, &diff, &selected),
            }
        })
    }

    fn edit_index(
        &self,
        git: Git,
        path: &str,
        diff: &FileDiff,
        selected: &Selected,
        side: Side,
    ) -> Result<()> {
        let entry = self
            .git()
            .args([LITERAL, "ls-files", "-s", "-z", "--", path])
            .run()?
            .text();
        // `mode object stage<TAB>path`
        let current = entry.split('\0').next().and_then(|record| {
            let mut fields = record.split(['\t', ' ']);
            Some((
                fields.next()?.to_owned(),
                fields.next()?.to_owned(),
                fields.next()? == "0",
            ))
        });
        if matches!(current, Some((_, _, false))) {
            return Err(
                GitError::new(ErrorCode::Conflict, format!("{path} has conflicts"))
                    .with_hint("Resolve the conflicts first."),
            );
        }
        let base = match &current {
            Some((_, oid, _)) => self.git().args(["cat-file", "blob", oid]).run()?.stdout,
            None => vec![],
        };
        let content = splice(&base, diff, selected, side, false)?;
        // Taking everything from an added or deleted file changes its existence, not just its content
        let vanishes = match side {
            Side::Old => diff.change.kind == ChangeKind::Deleted,
            Side::New => diff.change.kind == ChangeKind::Added,
        };
        if vanishes && selected.all && content.is_empty() {
            git.args(["update-index", "--force-remove", "--", path]).run()?;
            return Ok(());
        }
        let wanted = match side {
            Side::Old => &diff.new_mode,
            Side::New => &diff.old_mode,
        };
        let mode = match current {
            Some((mode, _, _)) => mode,
            None => wanted.clone().unwrap_or_else(|| "100644".into()),
        };
        let oid = git
            .args(["hash-object", "-w", "--stdin"])
            .stdin(content)
            .run()?
            .line();
        self.git()
            .writes()
            .args(["update-index", "--add", "-z", "--index-info"])
            .stdin(format!("{mode} {oid} 0\t{path}\0"))
            .run()?;
        // Exits with 1 when files differ, which is the normal case here
        self.git()
            .writes()
            .args(["update-index", "-q", "--refresh"])
            .output()?;
        Ok(())
    }

    fn edit_file(&self, path: &str, diff: &FileDiff, selected: &Selected) -> Result<()> {
        let full = self.root().join(path);
        self.refuse_unsaveable([&Raw::from(path)])?;
        let deleted = diff.change.kind == ChangeKind::Deleted;
        let base = if deleted { vec![] } else { fs::read(&full)? };
        let content = splice(&base, diff, selected, Side::New, true)?;
        let created = matches!(diff.change.kind, ChangeKind::Added | ChangeKind::Untracked);
        if created && selected.all && content.is_empty() {
            return remove_file(self.root(), &full);
        }
        if deleted && let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&full, content)?;
        #[cfg(unix)]
        if deleted && diff.old_mode.as_deref() == Some("100755") {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&full, fs::Permissions::from_mode(0o755))?;
        }
        Ok(())
    }

    /// Refuses to destroy files that snapshots leave out, since undo could not bring them back.
    pub(crate) fn refuse_unsaveable<'a>(&self, paths: impl IntoIterator<Item = &'a Raw>) -> Result<()> {
        for path in paths {
            if unsaveable(&path.under(self.root())).is_some() {
                return Err(GitError::new(
                    ErrorCode::ConfirmationRequired,
                    format!("{} is too large or unreadable to be saved for undo", path.text()),
                )
                .with_hint("Move or delete this file yourself, then retry."));
            }
        }
        Ok(())
    }

    /// Same check for all tracked files with unstaged changes.
    pub(crate) fn refuse_unsaveable_changes(&self) -> Result<()> {
        let output = self.git().args(["ls-files", "-z", "-m"]).run()?;
        let modified: Vec<Raw> = nul_split(&output.stdout).collect();
        self.refuse_unsaveable(&modified)
    }

    /// Git silently overwrites ignored files when the target version contains the same path. Snapshots leave ignored
    /// files out, so this must be refused up front.
    pub(crate) fn guard_ignored(&self, revision: &str) -> Result<()> {
        if self.is_bare() {
            return Ok(());
        }
        let output = self
            .git()
            .args([
                "diff",
                "--cached",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
            .args(["--diff-filter=D", revision, "--"])
            .run()?;
        let mut existing = vec![];
        for path in nul_split(&output.stdout) {
            // Either the file itself or a file standing where a folder is needed
            let mut name = path.0.as_slice();
            loop {
                let candidate = Raw::from(name);
                if let Ok(metadata) = fs::symlink_metadata(candidate.under(self.root())) {
                    if name.len() == path.0.len() || !metadata.is_dir() {
                        existing.push(candidate);
                    }
                    break;
                }
                match name.iter().rposition(|byte| *byte == b'/') {
                    Some(slash) => name = &name[..slash],
                    None => break,
                }
            }
        }
        if existing.is_empty() {
            return Ok(());
        }
        let output = self
            .git()
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(nul_joined(&existing))
            .output()?;
        let ignored: Vec<String> = nul_split(&output.stdout)
            .take(5)
            .map(|path| path.text())
            .collect();
        if ignored.is_empty() {
            return Ok(());
        }
        Err(GitError::new(
            ErrorCode::DirtyWorktree,
            format!("ignored files would be overwritten: {}", ignored.join(", ")),
        )
        .with_hint("Move these files away first; they are not part of any version."))
    }
}

/// Deletes a file and the folders it leaves empty.
fn remove_file(root: &Path, path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut parent = path.parent();
    while let Some(dir) = parent.filter(|dir| *dir != root) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
        parent = dir.parent();
    }
    Ok(())
}

pub(crate) fn clean_paths(paths: &[String]) -> Result<Vec<Raw>> {
    paths
        .iter()
        .map(|path| {
            let escapes = Path::new(path).components().any(|part| {
                !matches!(
                    part,
                    std::path::Component::Normal(_) | std::path::Component::CurDir
                )
            });
            if path.is_empty() || path.contains('\0') || escapes {
                return Err(GitError::invalid(format!("invalid path: {path:?}"))
                    .with_hint("Use paths relative to the repository root."));
            }
            Ok(Raw::from(path.as_str()))
        })
        .collect()
}

/// Whether the selection names the file or one of its parent folders; an empty selection covers everything.
fn covers(paths: &[Raw], file: &Raw) -> bool {
    paths.is_empty()
        || paths.iter().any(|path| {
            let path = path.0.strip_suffix(b"/").unwrap_or(&path.0);
            path == b"."
                || file
                    .0
                    .strip_prefix(path)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"))
        })
}

/// Names the affected files in the journal.
fn summary(paths: &[Raw]) -> String {
    match paths {
        [] => String::new(),
        [only] => only.text(),
        [first, rest @ ..] => format!("{} +{}", first.text(), rest.len()),
    }
}

fn check_editable(diff: &FileDiff) -> Result<()> {
    let special = |mode: &Option<String>| matches!(mode.as_deref(), Some("120000" | "160000"));
    let reason = if diff.binary {
        "the file is binary"
    } else if diff.lossy {
        "the file is not valid UTF-8"
    } else if diff.truncated {
        "the diff is incomplete"
    } else if diff.change.is_submodule || special(&diff.old_mode) || special(&diff.new_mode) {
        "links and submodules have no lines"
    } else {
        match diff.change.kind {
            ChangeKind::TypeChanged => "the file type changed",
            ChangeKind::Conflicted => "the file has conflicts",
            _ => return Ok(()),
        }
    };
    Err(
        GitError::invalid(format!("cannot select lines in {}: {reason}", diff.change.path))
            .with_hint("Apply the operation to the whole file instead."),
    )
}

/// Which side of the diff the edited content is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Old,
    New,
}

/// Selected changed lines.
struct Selected {
    lines: HashSet<(usize, usize)>,
    /// Every change of the file is selected.
    all: bool,
}

impl Selected {
    fn new(diff: &FileDiff, selection: &LineSelection) -> Result<Self> {
        let missing = || {
            GitError::invalid("the selection does not match the current diff")
                .with_hint("The file changed in the meantime. Refresh and select again.")
        };
        let changes = |hunk: usize| {
            diff.hunks[hunk]
                .lines
                .iter()
                .enumerate()
                .filter(|(_, line)| line.kind != LineKind::Context)
                .map(move |(line, _)| (hunk, line))
        };
        let mut lines = HashSet::new();
        match selection {
            LineSelection::Hunks(hunks) => {
                for hunk in hunks {
                    if *hunk >= diff.hunks.len() {
                        return Err(missing());
                    }
                    lines.extend(changes(*hunk));
                }
            }
            LineSelection::Lines(chosen) => {
                for (hunk, line) in chosen {
                    let found = diff.hunks.get(*hunk).and_then(|hunk| hunk.lines.get(*line));
                    // Context lines may be part of a dragged selection and mean nothing
                    if found.ok_or_else(missing)?.kind != LineKind::Context {
                        lines.insert((*hunk, *line));
                    }
                }
            }
        }
        if lines.is_empty() {
            return Err(GitError::invalid("no changed lines are selected"));
        }
        let total: usize = (0..diff.hunks.len()).map(|hunk| changes(hunk).count()).sum();
        let all = lines.len() == total;
        Ok(Self { lines, all })
    }
}

/// Rewrites `base`, which is one side of the diff, so the selected lines match the other side.
///
/// Working on the content instead of feeding a patch to `git apply` avoids its trouble with missing final newlines and
/// keeps untouched lines byte for byte. With `on_disk`, line endings may differ from the diff, because git converts
/// them when reading files.
fn splice(base: &[u8], diff: &FileDiff, selected: &Selected, side: Side, on_disk: bool) -> Result<Vec<u8>> {
    let stale = || {
        GitError::invalid(format!("{} does not match the diff", diff.change.path)).with_hint(
            "The file changed in the meantime, or a filter rewrites it. Refresh, or use the whole file.",
        )
    };
    let lines: Vec<&[u8]> = base.split_inclusive(|byte| *byte == b'\n').collect();
    let bare = |line: &[u8]| -> Vec<u8> {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        line.to_vec()
    };
    // Whether the disk uses CRLF where the diff shows LF
    let mut converted = false;
    let mut out: Vec<Vec<u8>> = vec![];
    let mut position = 0;
    for (hunk_index, hunk) in diff.hunks.iter().enumerate() {
        let (start, count) = match side {
            Side::Old => (hunk.old_start, hunk.old_count),
            Side::New => (hunk.new_start, hunk.new_count),
        };
        // With a count of zero the hunk sits after the given line
        let start = if count == 0 {
            start as usize
        } else {
            (start as usize).saturating_sub(1)
        };
        if start < position || start > lines.len() {
            return Err(stale());
        }
        out.extend(lines[position..start].iter().map(|line| line.to_vec()));
        position = start;
        let mut take = |line: &DiffLine, converted: &mut bool| -> Result<Vec<u8>> {
            let actual = *lines.get(position).ok_or_else(stale)?;
            let text = bare(actual);
            if text != line.text.as_bytes() {
                let without = text.strip_suffix(b"\r");
                if !on_disk || without != Some(line.text.as_bytes()) {
                    return Err(stale());
                }
                *converted = true;
            }
            position += 1;
            Ok(actual.to_vec())
        };
        let mut index = 0;
        while index < hunk.lines.len() {
            if hunk.lines[index].kind == LineKind::Context {
                out.push(take(&hunk.lines[index], &mut converted)?);
                index += 1;
                continue;
            }
            // A run of removals followed by additions. Pairing them up puts a selected replacement next to the line
            // it replaces even when neighbours stay unselected
            let run_of = |from: usize, kind: LineKind| {
                hunk.lines[from..]
                    .iter()
                    .take_while(|line| line.kind == kind)
                    .count()
            };
            let removed = index..index + run_of(index, LineKind::Removed);
            let added = removed.end..removed.end + run_of(removed.end, LineKind::Added);
            let (own, other) = match side {
                Side::Old => (removed.clone(), added.clone()),
                Side::New => (added.clone(), removed.clone()),
            };
            let mut kept = vec![];
            for line in own {
                let content = take(&hunk.lines[line], &mut converted)?;
                kept.push((!selected.lines.contains(&(hunk_index, line))).then_some(content));
            }
            let mut brought = vec![];
            for line in other {
                let model = &hunk.lines[line];
                brought.push(selected.lines.contains(&(hunk_index, line)).then(|| {
                    let mut content = model.text.clone().into_bytes();
                    if !model.no_newline {
                        if converted && !content.ends_with(b"\r") {
                            content.push(b'\r');
                        }
                        content.push(b'\n');
                    }
                    content
                }));
            }
            for pair in 0..kept.len().max(brought.len()) {
                let first = kept.get_mut(pair).and_then(Option::take);
                let second = brought.get_mut(pair).and_then(Option::take);
                out.extend(first.into_iter().chain(second));
            }
            index = added.end;
        }
    }
    out.extend(lines[position..].iter().map(|line| line.to_vec()));
    // Only the last line may lack a newline
    let last = out.len().saturating_sub(1);
    for (index, line) in out.iter_mut().enumerate() {
        if index != last && !line.ends_with(b"\n") {
            if converted {
                line.push(b'\r');
            }
            line.push(b'\n');
        }
    }
    Ok(out.concat())
}
