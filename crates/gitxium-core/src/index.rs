//! Staging, unstaging and discarding.

use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
};

use crate::{
    error::{ErrorCode, GitError, Result},
    journal::{Blockers, Raw, blocker, nul_joined, nul_split, unsaveable},
    model::{ChangeKind, DiffLine, DiffOptions, DiffSource, FileDiff, Hunk, LineKind, LineSelection},
    repo::Repository,
    runner::Git,
};

/// Paths are file names, never patterns: a file called `[id].tsx` must not match anything else.
pub(crate) const LITERAL: &str = "--literal-pathspecs";
pub(crate) const FROM_STDIN: [&str; 2] = ["--pathspec-from-file=-", "--pathspec-file-nul"];

/// What to do with chosen hunks or lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineEdit {
    Stage,
    Unstage,
    Discard,
}

impl Repository {
    /// Stages paths, including additions and deletions; an empty list means everything.
    pub fn stage(&self, paths: &[String]) -> Result<()> {
        let paths = clean_paths(paths)?;
        self.mutate("stage", &summary(&paths), |git| {
            if paths.is_empty() {
                git.args([LITERAL, "add", "-A"]).run()?;
                return Ok(());
            }
            self.add_paths(&git, &paths)
        })
    }

    /// `git add -A` for chosen paths, into the index `git` works with. Git refuses files whose folder was replaced by a
    /// link, although it lists them as deleted, so their removal is staged separately.
    pub(crate) fn add_paths(&self, git: &Git, paths: &[Raw]) -> Result<()> {
        let mut blockers = Blockers::new(self.root());
        let (gone, mut rest): (Vec<Raw>, Vec<Raw>) = paths
            .iter()
            .cloned()
            .partition(|path| blockers.of(path).is_some());
        let mut removed = vec![];
        if !gone.is_empty() {
            let output = git.clone().args(["ls-files", "-z"]).run()?;
            let mut unknown: HashSet<Vec<u8>> = gone
                .into_iter()
                .map(|path| path.0.strip_suffix(b"/").map(<[u8]>::to_vec).unwrap_or(path.0))
                .collect();
            let chosen = unknown.clone();
            for file in nul_split(&output.stdout) {
                // The file itself or one of its folders
                let ends = memchr::memchr_iter(b'/', &file.0).chain([file.0.len()]);
                let mut names = ends.map(|end| &file.0[..end]);
                if let Some(name) = names.find(|name| chosen.contains(*name)) {
                    unknown.remove(name);
                    removed.push(file.clone());
                }
            }
            // Git explains what is wrong with these
            rest.extend(unknown.into_iter().map(Raw));
        }
        // First, because it may refuse, and then nothing has changed
        if !rest.is_empty() {
            git.clone()
                .args([LITERAL, "add", "-A"])
                .args(FROM_STDIN)
                .stdin(nul_joined(&rest))
                .run()?;
        }
        if !removed.is_empty() {
            git.clone()
                .args(["update-index", "--force-remove", "-z", "--stdin"])
                .stdin(nul_joined(&removed))
                .run()?;
        }
        Ok(())
    }

    /// Tracked files whose folder was replaced by a link or a file. `git ls-files -m -d` follows links, so it takes
    /// them for present, and even for unchanged when the same content is behind the link.
    pub(crate) fn blocked_files(&self) -> Result<Vec<(Raw, Raw)>> {
        let output = self.git().args(["ls-files", "-t", "-z"]).run()?;
        let mut blockers = Blockers::new(self.root());
        // `S path` is a file left out by a sparse checkout, which is not missing
        Ok(nul_split(&output.stdout)
            .filter(|record| !record.0.starts_with(b"S "))
            .filter_map(|record| record.0.get(2..).map(Raw::from))
            .filter_map(|path| blockers.of(&path).map(|above| (path, above)))
            .collect())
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
            self.discard_unstaged(git, &paths, vec![])
        })
    }

    /// Discards exactly these files, optionally with what is staged for them, as one step that one undo takes back.
    pub(crate) fn discard_files(&self, paths: &[Raw], staged: bool) -> Result<()> {
        self.mutate("discard", &summary(paths), |git| {
            let mut added = vec![];
            if staged && !paths.is_empty() {
                // Refused before the index changes, so a failure leaves nothing half done
                self.refuse_unsaveable(paths)?;
                let output = self
                    .git()
                    .args(["diff", "--cached", "--name-only", "-z", "--no-renames"])
                    .arg("--diff-filter=A")
                    .run()?;
                // A folder here is another repository, which stays
                let is_file = |path: &Raw| {
                    blocker(self.root(), path).is_none()
                        && fs::symlink_metadata(path.under(self.root())).is_ok_and(|entry| !entry.is_dir())
                };
                added = nul_split(&output.stdout)
                    .filter(|path| covers(paths, path) && is_file(path))
                    .collect();
                git.clone()
                    .args([LITERAL, "reset", "-q"])
                    .args(FROM_STDIN)
                    .stdin(nul_joined(paths))
                    .run()?;
            }
            self.discard_unstaged(git, paths, added)
        })
    }

    /// Files with unresolved conflicts.
    pub(crate) fn conflicted(&self) -> Result<BTreeSet<Raw>> {
        let output = self.git().args(["ls-files", "-u", "-z"]).run()?;
        Ok(output
            .stdout
            .split(|byte| *byte == 0)
            // `mode object stage<TAB>path`, once per side
            .filter_map(|record| record.splitn(2, |byte| *byte == b'\t').nth(1))
            .map(Raw::from)
            .collect())
    }

    /// `added` are files that were staged as new until just now. An ignore rule may hide them from Git, but whoever
    /// confirmed was told that they go.
    fn discard_unstaged(&self, git: Git, paths: &[Raw], added: Vec<Raw>) -> Result<()> {
        // Filtering here instead of passing the paths avoids the command line length limit
        let list = |args: &[&str]| -> Result<Vec<Raw>> {
            let output = self.git().args(["ls-files", "-z"]).args(args).run()?;
            Ok(nul_split(&output.stdout).collect())
        };
        if self.conflicted()?.iter().any(|path| covers(paths, path)) {
            return Err(
                GitError::new(ErrorCode::Conflict, "conflicted files cannot be discarded")
                    .with_hint("Resolve the conflicts or abort the operation first."),
            );
        }
        let mut modified: HashSet<Raw> = HashSet::new();
        let mut untracked: BTreeSet<Raw> = added.into_iter().collect();
        let mut blockers = Blockers::new(self.root());
        // `? path` for untracked files, `C path` or `R path` for changed and deleted ones, `H path` for all tracked ones
        for record in list(&["-t", "-c", "-m", "-d", "-o", "--exclude-standard"])? {
            let (Some(tag), Some(path)) = (record.0.first(), record.0.get(2..).map(Raw::from)) else {
                continue;
            };
            let relevant = match tag {
                // Left out by a sparse checkout
                b'S' => false,
                // Git follows links here and may take a file for unchanged that it lists as deleted elsewhere
                b'H' => blockers.of(&path).is_some(),
                _ => true,
            };
            if !relevant || !covers(paths, &path) {
                continue;
            }
            if *tag == b'?' {
                untracked.insert(path);
            } else {
                modified.insert(path);
            }
        }
        if modified.is_empty() && untracked.is_empty() {
            if paths.is_empty() || list(&["-c"])?.iter().any(|file| covers(paths, file)) {
                return Ok(());
            }
            return Err(
                GitError::new(ErrorCode::NotFound, format!("no changes in {}", summary(paths)))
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
            let full = path.under(self.root());
            // Restoring a tracked file has already put its folder where this file was
            if !fs::symlink_metadata(&full).is_ok_and(|entry| entry.is_dir()) {
                remove_file(self.root(), path)?;
            }
        }
        Ok(())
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

    /// Like the three above, provided the chosen hunks still are what was on screen. Positions alone would hit another
    /// hunk as soon as one above is gone or new.
    pub fn edit_seen_lines(
        &self,
        edit: LineEdit,
        path: &str,
        selection: &LineSelection,
        seen: &[Hunk],
    ) -> Result<()> {
        let (action, source) = match edit {
            LineEdit::Stage => ("stage.lines", DiffSource::Unstaged),
            LineEdit::Unstage => ("unstage.lines", DiffSource::Staged),
            LineEdit::Discard => ("discard.lines", DiffSource::Unstaged),
        };
        self.edit_lines(action, path, selection, |repo| {
            let diff = repo.file_diff(&source, path, DiffOptions::default())?;
            let chosen: BTreeSet<usize> = match selection {
                LineSelection::Hunks(hunks) => hunks.iter().copied().collect(),
                LineSelection::Lines(lines) => lines.iter().map(|(hunk, _)| *hunk).collect(),
            };
            if chosen.iter().any(|ix| diff.hunks.get(*ix) != seen.get(*ix)) {
                return Err(GitError::stale(path));
            }
            Ok(diff)
        })
    }

    /// The index version of a file with only the chosen unstaged changes, provided they still are what was on screen.
    pub(crate) fn unstaged_part(
        &self,
        path: &str,
        selection: &LineSelection,
        seen: &[Hunk],
    ) -> Result<UnstagedPart> {
        let diff = self.file_diff(&DiffSource::Unstaged, path, DiffOptions::default())?;
        if diff.hunks != seen {
            return Err(GitError::stale(path));
        }
        check_editable(&diff)?;
        let selected = Selected::new(&diff, selection)?;
        let base = match diff.change.kind {
            ChangeKind::Untracked => vec![],
            _ => {
                let staged = self
                    .git()
                    .args(["cat-file", "blob", &format!(":0:{path}")])
                    .run()?;
                staged.stdout
            }
        };
        let content = splice(&base, &diff, &selected, Side::Old, false)?;
        Ok(UnstagedPart {
            removes_file: diff.change.kind == ChangeKind::Deleted && selected.all && content.is_empty(),
            mode: diff.new_mode.clone().unwrap_or_else(|| "100644".into()),
            content,
            diff,
            selected,
        })
    }

    /// Takes that part out of the file on disk.
    pub(crate) fn drop_part(&self, path: &str, part: &UnstagedPart) -> Result<()> {
        self.edit_file(path, &part.diff, &part.selected)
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
        self.refuse_blocked(path)?;
        let deleted = diff.change.kind == ChangeKind::Deleted;
        let base = if deleted { vec![] } else { fs::read(&full)? };
        let content = splice(&base, diff, selected, Side::New, true)?;
        let created = matches!(diff.change.kind, ChangeKind::Added | ChangeKind::Untracked);
        if created && selected.all && content.is_empty() {
            return remove_file(self.root(), &Raw::from(path));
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
        let mut blockers = Blockers::new(self.root());
        let mut checked = HashSet::new();
        for path in paths {
            // Behind a link the disk shows files that are not the ones Git means
            if let Some(above) = blockers.of(path) {
                if checked.insert(above.clone()) {
                    self.refuse_above(path, &above)?;
                }
                continue;
            }
            if unsaveable(&path.under(self.root())).is_some() {
                return Err(GitError::new(
                    ErrorCode::ConfirmationRequired,
                    format!("{} is too large or unreadable to be saved for undo", path.text()),
                )
                .with_hint("Move or delete this file yourself, then retry."));
            }
            // With a slash at the end it is an untracked repository, which nothing here touches
            // Only a folder is worth asking Git about: there may be thousands of files
            let folder = !path.0.ends_with(b"/")
                && fs::symlink_metadata(path.under(self.root())).is_ok_and(|entry| entry.is_dir());
            if folder && !self.is_submodule(path)? {
                self.refuse_folder(path)?;
            }
        }
        Ok(())
    }

    /// Git also replaces a file or link that stands where the folder of a tracked file belongs.
    fn refuse_above(&self, path: &Raw, above: &Raw) -> Result<()> {
        let ignored = self
            .git()
            .args(["check-ignore", "-q", "--no-index", "-z", "--stdin"])
            .stdin(nul_joined([above]))
            .output()?;
        if ignored.code == 0 || unsaveable(&above.under(self.root())).is_some() {
            return Err(GitError::new(
                ErrorCode::DirtyWorktree,
                format!(
                    "{} stands where the folder of {} was, and it could not be brought back",
                    above.text(),
                    path.text()
                ),
            )
            .with_hint("Move this file away first; undo does not cover ignored files."));
        }
        Ok(())
    }

    /// Refuses to write a file into a folder that is a link or a file by now. The content would end up behind the link,
    /// in a place no snapshot of this file covers.
    pub(crate) fn refuse_blocked(&self, path: &str) -> Result<()> {
        match blocker(self.root(), &Raw::from(path)) {
            None => Ok(()),
            Some(above) => Err(GitError::new(
                ErrorCode::DirtyWorktree,
                format!("{} stands where the folder of {path} was", above.text()),
            )
            .with_hint("Discard the whole file instead, or move the link or file away first.")),
        }
    }

    /// What is on disk at this path; `None` when there is nothing, which is also true behind a link.
    pub(crate) fn file_metadata(&self, path: &str) -> Result<Option<fs::Metadata>> {
        if blocker(self.root(), &Raw::from(path)).is_some() {
            return Ok(None);
        }
        match fs::symlink_metadata(self.root().join(path)) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Deletes this file or link, if there is one.
    pub(crate) fn delete_file(&self, path: &str) -> Result<()> {
        if self.file_metadata(path)?.is_some_and(|entry| !entry.is_dir()) {
            fs::remove_file(self.root().join(path))?;
        }
        Ok(())
    }

    /// Refuses when writing this file would replace something that undo could not bring back.
    pub(crate) fn refuse_displaced(&self, path: &Raw) -> Result<()> {
        match blocker(self.root(), path) {
            Some(above) => self.refuse_above(path, &above),
            None => self.refuse_folder(path),
        }
    }

    /// Git replaces a folder that stands where a tracked file belongs, with everything inside. Snapshots have neither
    /// ignored files nor the history of a repository in there.
    pub(crate) fn refuse_folder(&self, path: &Raw) -> Result<()> {
        let full = path.under(self.root());
        if !fs::symlink_metadata(&full).is_ok_and(|entry| entry.is_dir()) {
            return Ok(());
        }
        let output = self
            .git()
            .args(["ls-files", "-z", "--others", "--ignored", "--exclude-standard"])
            .run()?;
        let own = std::slice::from_ref(path);
        let ignored = nul_split(&output.stdout)
            .find(|file| covers(own, file))
            .map(|file| file.text());
        // Git does not tell about a repository without commits
        let lost = ignored.or_else(|| find_repository(&full).map(|place| place.display().to_string()));
        match lost {
            None => Ok(()),
            Some(file) => Err(GitError::new(
                ErrorCode::DirtyWorktree,
                format!(
                    "a folder stands where {} was, and {} in it could not be brought back",
                    path.text(),
                    file
                ),
            )
            .with_hint(
                "Move the folder away first; undo does not cover ignored files or other repositories.",
            )),
        }
    }

    fn is_submodule(&self, path: &Raw) -> Result<bool> {
        let output = self
            .git()
            .args([LITERAL, "ls-files", "-s", "-z", "--", &path.text()])
            .run()?;
        Ok(output.stdout.starts_with(b"160000 "))
    }

    /// Same check for all tracked files with unstaged changes.
    pub(crate) fn refuse_unsaveable_changes(&self) -> Result<()> {
        let output = self.git().args(["ls-files", "-z", "-m"]).run()?;
        let mut modified: Vec<Raw> = nul_split(&output.stdout).collect();
        modified.extend(self.blocked_files()?.into_iter().map(|(path, _)| path));
        self.refuse_unsaveable(&modified)
    }

    /// Git silently overwrites ignored files when the target version contains the same path. Snapshots leave ignored
    /// files out, so this must be refused up front. Files that are the same in the target version lose nothing and pass.
    ///
    /// Returns the option for the `git merge` or `git switch` that follows. Git itself does not compare contents, so it
    /// has to be allowed to overwrite when such equal files exist.
    pub(crate) fn guard_ignored(&self, revision: &str) -> Result<&'static str> {
        self.guard_ignored_since(None, revision)
    }

    /// Like `guard_ignored`, for operations that only bring in the changes between `base` and `revision`. A file both
    /// have in common but we stopped tracking is not written, so it must not block a merge.
    pub(crate) fn guard_ignored_since(&self, base: Option<&str>, revision: &str) -> Result<&'static str> {
        const REFUSE: &str = "--no-overwrite-ignore";
        if self.is_bare() {
            return Ok(REFUSE);
        }
        let written: Option<HashSet<Raw>> = match base {
            Some(base) => {
                let output = self
                    .git()
                    .args(["diff", "--name-only", "-z", "--no-renames", "--no-ext-diff"])
                    .args(["--diff-filter=d", base, revision, "--"])
                    .run()?;
                Some(nul_split(&output.stdout).collect())
            }
            None => None,
        };
        if written.as_ref().is_some_and(HashSet::is_empty) {
            return Ok(REFUSE);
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
        let mut ignored: Vec<Raw> = vec![];
        let mut equal = HashSet::new();
        let mut blockers = Blockers::new(self.root());
        for path in nul_split(&output.stdout) {
            if written.as_ref().is_some_and(|written| !written.contains(&path)) {
                continue;
            }
            // Either a file standing where a folder is needed or the file itself. Git refuses to judge names behind a
            // link, so only the link itself may be asked about
            if let Some(above) = blockers.of(&path) {
                if existing.last() != Some(&above) {
                    existing.push(above);
                }
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(path.under(self.root())) else {
                continue;
            };
            if !metadata.is_dir() {
                existing.push(path);
                continue;
            }
            // Git removes a folder standing where a file is needed, with everything inside
            let inside = self
                .git()
                .args([LITERAL, "ls-files", "-z", "-o", "-i", "--exclude-standard"])
                .arg("--")
                .arg(path.text())
                .run()?;
            ignored.extend(nul_split(&inside.stdout));
            // Nor does any snapshot have the history of a repository in there
            if find_repository(&path.under(self.root())).is_some() {
                ignored.push(path);
            }
        }
        if !existing.is_empty() {
            let output = self
                .git()
                // With the index, a link counts as tracked while files of the folder it replaced still are
                .args(["check-ignore", "--no-index", "-z", "--stdin"])
                .stdin(nul_joined(&existing))
                .output()?;
            let mut found: HashSet<Raw> = nul_split(&output.stdout).collect();
            if !found.is_empty() {
                // Snapshots do have tracked files, whatever the rules say
                let tracked = self.git().args(["ls-files", "-z"]).run()?;
                for path in nul_split(&tracked.stdout) {
                    found.remove(&path);
                }
            }
            existing.retain(|path| found.contains(path));
            equal = self.equal_files(revision, &existing)?;
            ignored.extend(existing.into_iter().filter(|path| !equal.contains(path)));
        }
        if ignored.is_empty() {
            return Ok(if equal.is_empty() {
                REFUSE
            } else {
                "--overwrite-ignore"
            });
        }
        Err(refuse_overwriting(&ignored))
    }

    /// Refuses a rebase of the commits in `base..tip` when one of them writes an ignored file that is on disk. Neither
    /// end needs to have it: Git writes it while it applies one commit and deletes it with a later one.
    pub(crate) fn guard_replayed(&self, base: &str, tip: &str) -> Result<()> {
        if self.is_bare() {
            return Ok(());
        }
        let output = self
            .git()
            .args(["log", "--format=", "--name-only", "-z", "--no-renames"])
            .args(["--no-ext-diff", "--no-show-signature", "--diff-filter=d"])
            .args([&format!("{base}..{tip}"), "--"])
            .run()?;
        let mut blockers = Blockers::new(self.root());
        let written: HashSet<Raw> = nul_split(&output.stdout).collect();
        let mut present: Vec<Raw> = written
            .into_iter()
            .filter_map(|path| {
                // A file where a folder is needed gets replaced as well
                if let Some(above) = blockers.of(&path) {
                    return Some(above);
                }
                let entry = fs::symlink_metadata(path.under(self.root())).ok()?;
                (!entry.is_dir()).then_some(path)
            })
            .collect();
        present.sort();
        present.dedup();
        if present.is_empty() {
            return Ok(());
        }
        // Leaves out tracked files, which snapshots have
        let output = self
            .git()
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(nul_joined(&present))
            .output()?;
        let ignored: Vec<Raw> = nul_split(&output.stdout).collect();
        if ignored.is_empty() {
            return Ok(());
        }
        Err(refuse_overwriting(&ignored))
    }

    /// Which of these files or links are byte for byte the same in the given version.
    fn equal_files(&self, revision: &str, paths: &[Raw]) -> Result<HashSet<Raw>> {
        let mut equal = HashSet::new();
        if paths.is_empty() {
            return Ok(equal);
        }
        let wanted: HashSet<&Raw> = paths.iter().collect();
        let listing = self.git().args(["ls-tree", "-r", "-z", revision]).run()?;
        let mut files: Vec<(Raw, String)> = vec![];
        for record in nul_split(&listing.stdout) {
            // <mode> <type> <object>\t<path>
            let Some(tab) = record.0.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let path = Raw::from(&record.0[tab + 1..]);
            if !wanted.contains(&path) {
                continue;
            }
            let info = String::from_utf8_lossy(&record.0[..tab]).into_owned();
            let fields: Vec<&str> = info.split(' ').collect();
            let [mode, "blob", object] = fields[..] else {
                continue;
            };
            let full = path.under(self.root());
            let Ok(metadata) = fs::symlink_metadata(&full) else {
                continue;
            };
            if metadata.is_symlink() != (mode == "120000") {
                continue;
            }
            if metadata.is_symlink() {
                let Ok(target) = fs::read_link(&full) else {
                    continue;
                };
                let hash = self
                    .git()
                    .args(["hash-object", "--stdin"])
                    .stdin(target.as_os_str().as_encoded_bytes())
                    .run()?;
                if hash.line() == object {
                    equal.insert(path);
                }
            } else if metadata.is_file() && !path.0.contains(&b'\n') && !path.0.starts_with(b"\"") {
                // The list below has one name per line, and a quote at the start has a meaning there
                files.push((path, object.to_owned()));
            }
        }
        if files.is_empty() {
            return Ok(equal);
        }
        let mut names = vec![];
        for (path, _) in &files {
            names.extend_from_slice(&path.0);
            names.push(b'\n');
        }
        let hashes = self
            .git()
            .args(["hash-object", "--no-filters", "--stdin-paths"])
            .stdin(names)
            .output()?;
        // A file that cannot be read ends the list early, and whatever is missing counts as different
        let hashes = hashes.text();
        for ((path, object), hash) in files.into_iter().zip(hashes.lines()) {
            if object == hash {
                equal.insert(path);
            }
        }
        Ok(equal)
    }
}

/// Deletes a file and the folders it leaves empty. Behind a link it is another file, which stays.
pub(crate) fn remove_file(root: &Path, path: &Raw) -> Result<()> {
    if blocker(root, path).is_some() {
        return Ok(());
    }
    let path = path.under(root);
    match fs::remove_file(&path) {
        // "Not a directory": a file has taken the place of the folder it was in
        Err(error)
            if !matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(error.into());
        }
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
pub(crate) fn covers(paths: &[Raw], file: &Raw) -> bool {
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

/// The first repository in a folder, or the folder itself if it cannot be searched.
fn find_repository(folder: &Path) -> Option<PathBuf> {
    let mut open = vec![folder.to_owned()];
    while let Some(folder) = open.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            return Some(folder);
        };
        for entry in entries.flatten() {
            if entry.file_name() == ".git" {
                return Some(folder);
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                open.push(entry.path());
            }
        }
    }
    None
}

/// Names the affected files in the journal.
pub(crate) fn summary(paths: &[Raw]) -> String {
    match paths {
        [] => String::new(),
        [only] => only.text(),
        [first, rest @ ..] => format!("{} +{}", first.text(), rest.len()),
    }
}

/// The old content with the given changed lines applied, as `(hunk, line)`.
pub(crate) fn with_lines(old: &[u8], diff: &FileDiff, lines: &[(usize, usize)]) -> Result<Vec<u8>> {
    check_editable(diff)?;
    let selected = Selected::new(diff, &LineSelection::Lines(lines.to_vec()))?;
    splice(old, diff, &selected, Side::Old, false)
}

/// Refuses files of which no single lines can be staged or discarded.
pub fn check_editable(diff: &FileDiff) -> Result<()> {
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

/// Chosen changes of a file that are not staged.
pub(crate) struct UnstagedPart {
    pub content: Vec<u8>,
    pub mode: String,
    /// The change is that the file is gone.
    pub removes_file: bool,
    diff: FileDiff,
    selected: Selected,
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

#[cfg(all(test, unix))]
mod links;

fn refuse_overwriting(ignored: &[Raw]) -> GitError {
    let ignored: Vec<String> = ignored.iter().take(5).map(Raw::text).collect();
    GitError::new(
        ErrorCode::DirtyWorktree,
        format!(
            "ignored files or other repositories would be overwritten: {}",
            ignored.join(", ")
        ),
    )
    .with_hint(
        "The new version has files in the same places. Move yours away first; they are not part of any version. \
         `git status` leaves ignored files out, `git status --ignored` shows them.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{FileChange, Hunk},
        testing::TestRepo,
    };

    /// Builds the model from git's own patch, independent of the diff module.
    fn model(repo: &TestRepo, staged: bool, path: &str) -> FileDiff {
        let mut args = vec!["diff", "--no-ext-diff", "--no-renames"];
        if staged {
            args.push("--cached");
        }
        args.extend(["--", path]);
        let mut patch = Git::at(repo.path()).args(&args).run().unwrap().stdout;
        let untracked = patch.is_empty();
        if untracked {
            patch = Git::at(repo.path())
                .args(["diff", "--no-index", "--", "/dev/null", path])
                .output()
                .unwrap()
                .stdout;
        }
        let text = String::from_utf8(patch).unwrap();
        let mut diff = FileDiff {
            change: FileChange {
                path: path.into(),
                old_path: None,
                kind: ChangeKind::Modified,
                additions: None,
                deletions: None,
                is_submodule: false,
            },
            old_mode: Some("100644".into()),
            new_mode: Some("100644".into()),
            binary: false,
            truncated: false,
            lossy: false,
            hunks: vec![],
        };
        let (mut old, mut new) = (0, 0);
        for line in text.split_terminator('\n') {
            if let Some(mode) = line.strip_prefix("new file mode ") {
                diff.change.kind = if untracked {
                    ChangeKind::Untracked
                } else {
                    ChangeKind::Added
                };
                diff.old_mode = None;
                diff.new_mode = Some(mode.into());
            } else if let Some(mode) = line.strip_prefix("deleted file mode ") {
                diff.change.kind = ChangeKind::Deleted;
                diff.old_mode = Some(mode.into());
                diff.new_mode = None;
            } else if let Some(range) = line.strip_prefix("@@ -") {
                let numbers = |text: &str| -> (u32, u32) {
                    let (start, count) = text.split_once(',').unwrap_or((text, "1"));
                    (start.parse().unwrap(), count.parse().unwrap())
                };
                let mut fields = range.split(' ');
                let (old_start, old_count) = numbers(fields.next().unwrap());
                let (new_start, new_count) = numbers(fields.next().unwrap().trim_start_matches('+'));
                (old, new) = (old_start, new_start);
                diff.hunks.push(Hunk {
                    old_start,
                    old_count,
                    new_start,
                    new_count,
                    section: String::new(),
                    lines: vec![],
                });
            } else if let Some(hunk) = diff.hunks.last_mut() {
                let kind = match line.as_bytes()[0] {
                    b'+' => LineKind::Added,
                    b'-' => LineKind::Removed,
                    b' ' => LineKind::Context,
                    _ => {
                        hunk.lines.last_mut().unwrap().no_newline = true;
                        continue;
                    }
                };
                let old_line = (kind != LineKind::Added).then_some(old);
                let new_line = (kind != LineKind::Removed).then_some(new);
                old += u32::from(old_line.is_some());
                new += u32::from(new_line.is_some());
                hunk.lines.push(DiffLine {
                    kind,
                    old_line,
                    new_line,
                    text: line[1..].into(),
                    no_newline: false,
                });
            }
        }
        diff
    }

    /// Uses the real diff once it exists and the hand-made model until then.
    fn load(repo: &TestRepo, staged: bool, path: &str) -> FileDiff {
        let source = if staged {
            DiffSource::Staged
        } else {
            DiffSource::Unstaged
        };
        repo.repo
            .file_diff(&source, path, DiffOptions::default())
            .unwrap_or_else(|_| model(repo, staged, path))
    }

    fn edit(repo: &TestRepo, action: &str, path: &str, selection: &LineSelection) -> Result<()> {
        repo.repo.edit_lines(action, path, selection, |_| {
            Ok(load(repo, action == "unstage.lines", path))
        })
    }

    /// Selects changed lines by their text, with the `+` or `-` marker in front.
    fn pick(repo: &TestRepo, staged: bool, path: &str, wanted: &[&str]) -> LineSelection {
        let mut lines = vec![];
        for (hunk_index, hunk) in load(repo, staged, path).hunks.iter().enumerate() {
            for (index, line) in hunk.lines.iter().enumerate() {
                let marker = match line.kind {
                    LineKind::Added => "+",
                    LineKind::Removed => "-",
                    LineKind::Context => continue,
                };
                if wanted.contains(&format!("{marker}{}", line.text).as_str()) {
                    lines.push((hunk_index, index));
                }
            }
        }
        assert_eq!(lines.len(), wanted.len(), "{wanted:?}");
        LineSelection::Lines(lines)
    }

    fn staged(repo: &TestRepo, path: &str) -> Vec<u8> {
        Git::at(repo.path())
            .args(["cat-file", "blob", &format!(":0:{path}")])
            .run()
            .unwrap()
            .stdout
    }

    const FILE: &str = "目录/a b.txt";

    #[test]
    fn stages_unstages_and_discards_single_lines() {
        let repo = TestRepo::new();
        repo.commit(FILE, "1\n2\n3\n4\n", "base");
        repo.write(FILE, "1\nII\nIII\n4\n5\n");
        let selection = pick(&repo, false, FILE, &["-3", "+III"]);
        edit(&repo, "stage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\n2\nIII\n4\n");
        let selection = pick(&repo, false, FILE, &["+5"]);
        edit(&repo, "stage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\n2\nIII\n4\n5\n");
        let selection = pick(&repo, true, FILE, &["-3", "+III"]);
        edit(&repo, "unstage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\n2\n3\n4\n5\n");
        let selection = pick(&repo, false, FILE, &["-2", "+II"]);
        edit(&repo, "discard.lines", FILE, &selection).unwrap();
        assert_eq!(repo.read(FILE), "1\n2\nIII\n4\n5\n");
        // Each step can be undone
        for _ in 0..4 {
            repo.repo.undo().unwrap();
        }
        assert_eq!(repo.read(FILE), "1\nII\nIII\n4\n5\n");
        assert_eq!(staged(&repo, FILE), b"1\n2\n3\n4\n");
    }

    #[test]
    fn handles_hunks_separately() {
        let repo = TestRepo::new();
        let base: String = (1..=30).map(|line| format!("{line}\n")).collect();
        repo.commit(FILE, &base, "base");
        let changed = base.replace("\n5\n", "\nfive\nmore\n").replace("\n25\n", "\n");
        repo.write(FILE, &changed);
        assert_eq!(load(&repo, false, FILE).hunks.len(), 2);
        edit(&repo, "stage.lines", FILE, &LineSelection::Hunks(vec![1])).unwrap();
        assert_eq!(staged(&repo, FILE), base.replace("\n25\n", "\n").as_bytes());
        edit(&repo, "discard.lines", FILE, &LineSelection::Hunks(vec![0])).unwrap();
        assert_eq!(repo.read(FILE), base.replace("\n25\n", "\n"));
    }

    #[test]
    fn handles_missing_final_newlines() {
        // (old, new, selected, staged result)
        let cases: [(&str, &str, &[&str], &str); 6] = [
            ("a\nb", "a\nb\nc\n", &["+c"], "a\nb\nc\n"),
            ("a\nb", "a\nb\n", &["-b", "+b"], "a\nb\n"),
            ("a\nb\n", "a\nb", &["-b", "+b"], "a\nb"),
            ("a\nb", "a\nB", &["-b", "+B"], "a\nB"),
            ("a\nb", "a\nx\ny", &["+x"], "a\nb\nx\n"),
            ("a", "b\na", &["+b"], "b\na"),
        ];
        for (old, new, wanted, expected) in cases {
            let repo = TestRepo::new();
            repo.commit(FILE, old, "base");
            repo.write(FILE, new);
            let selection = pick(&repo, false, FILE, wanted);
            edit(&repo, "stage.lines", FILE, &selection).unwrap();
            assert_eq!(
                String::from_utf8_lossy(&staged(&repo, FILE)),
                expected,
                "{old:?} -> {new:?} {wanted:?}"
            );
        }
    }

    #[test]
    fn keeps_crlf() {
        let repo = TestRepo::new();
        repo.commit(FILE, "1\r\n2\r\n3\r\n", "base");
        repo.write(FILE, "1\r\nII\r\n3\r\n4\r\n");
        let selection = pick(&repo, false, FILE, &["-2\r", "+II\r"]);
        edit(&repo, "stage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\r\nII\r\n3\r\n");
        let selection = pick(&repo, false, FILE, &["+4\r"]);
        edit(&repo, "discard.lines", FILE, &selection).unwrap();
        assert_eq!(repo.read(FILE), "1\r\nII\r\n3\r\n");
    }

    #[test]
    fn discards_lines_when_git_converts_line_endings() {
        let repo = TestRepo::new();
        repo.commit(FILE, "1\n2\n3\n", "base");
        repo.git(&["config", "core.autocrlf", "true"]);
        repo.git(&["config", "core.safecrlf", "false"]);
        repo.write(FILE, "1\r\nII\r\n3\r\n4\r\n");
        let selection = pick(&repo, false, FILE, &["-2", "+II"]);
        edit(&repo, "discard.lines", FILE, &selection).unwrap();
        assert_eq!(repo.read(FILE), "1\r\n2\r\n3\r\n4\r\n");
        let selection = pick(&repo, false, FILE, &["+4"]);
        edit(&repo, "stage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\n2\n3\n4\n");
    }

    #[test]
    fn handles_added_files() {
        let repo = TestRepo::new();
        repo.commit("x", "x", "base");
        repo.write(FILE, "1\n2\n3");
        let selection = pick(&repo, false, FILE, &["+1", "+3"]);
        edit(&repo, "stage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\n3");
        let selection = pick(&repo, true, FILE, &["+1"]);
        edit(&repo, "unstage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"3");
        edit(&repo, "unstage.lines", FILE, &LineSelection::Hunks(vec![0])).unwrap();
        assert_eq!(repo.git(&["ls-files", "--", FILE]), "");
        let selection = pick(&repo, false, FILE, &["+2"]);
        edit(&repo, "discard.lines", FILE, &selection).unwrap();
        assert_eq!(repo.read(FILE), "1\n3");
        edit(&repo, "discard.lines", FILE, &LineSelection::Hunks(vec![0])).unwrap();
        assert!(!repo.path().join(FILE).exists());
        assert!(!repo.path().join("目录").exists());
    }

    #[test]
    fn handles_deleted_files() {
        let repo = TestRepo::new();
        repo.commit(FILE, "1\n2\n3\n", "base");
        fs::remove_file(repo.path().join(FILE)).unwrap();
        let selection = pick(&repo, false, FILE, &["-2"]);
        edit(&repo, "stage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\n3\n");
        edit(&repo, "stage.lines", FILE, &LineSelection::Hunks(vec![0])).unwrap();
        assert_eq!(repo.git(&["ls-files"]), "");
        let selection = pick(&repo, true, FILE, &["-1", "-3"]);
        edit(&repo, "unstage.lines", FILE, &selection).unwrap();
        assert_eq!(staged(&repo, FILE), b"1\n3\n");
        edit(&repo, "discard.lines", FILE, &LineSelection::Hunks(vec![0])).unwrap();
        assert_eq!(repo.read(FILE), "1\n3\n");
    }

    #[test]
    fn refuses_unsuitable_or_stale_selections() {
        let repo = TestRepo::new();
        repo.commit(FILE, "1\n", "base");
        repo.write(FILE, "2\n");
        let good = load(&repo, false, FILE);
        let binary = FileDiff {
            binary: true,
            ..good.clone()
        };
        let lossy = FileDiff {
            lossy: true,
            ..good.clone()
        };
        let all = LineSelection::Hunks(vec![0]);
        for diff in [binary, lossy] {
            let result = repo.repo.edit_lines("stage.lines", FILE, &all, |_| Ok(diff));
            assert_eq!(result.unwrap_err().code, ErrorCode::InvalidArgument);
        }
        for selection in [LineSelection::Hunks(vec![7]), LineSelection::Lines(vec![])] {
            assert!(edit(&repo, "stage.lines", FILE, &selection).is_err());
        }
        // The file moved on after the diff was shown
        repo.write(FILE, "something else\n");
        let result = repo.repo.edit_lines("discard.lines", FILE, &all, |_| Ok(good));
        assert_eq!(result.unwrap_err().code, ErrorCode::InvalidArgument);
        assert_eq!(repo.read(FILE), "something else\n");
    }

    #[test]
    fn treats_paths_literally() {
        let repo = TestRepo::new();
        repo.commit("a1.txt", "x\n", "base");
        repo.write("a1.txt", "changed\n");
        repo.write("a[1].txt", "new\n");
        repo.repo.stage(&["a[1].txt".into()]).unwrap();
        assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "a[1].txt");
        repo.repo.unstage(&["a[1].txt".into()]).unwrap();
        repo.repo.discard(&["a[1].txt".into()]).unwrap();
        assert_eq!(repo.read("a1.txt"), "changed\n");
        for path in ["../x", "/etc/passwd", ""] {
            let error = repo.repo.discard(&[path.into()]).unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgument);
        }
        assert_eq!(
            repo.repo.discard(&["missing".into()]).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn a_folder_in_place_of_a_file_is_not_thrown_away() {
        let repo = TestRepo::new();
        repo.commit(".gitignore", "*.env\n", "one");
        repo.commit("d", "file\n", "two");
        let refused = |repo: &TestRepo| {
            let discarded = repo.repo.discard(&["d".into()]).unwrap_err();
            assert_eq!(discarded.code, ErrorCode::DirtyWorktree, "{discarded}");
            assert!(repo.repo.discard(&[]).is_err());
            assert!(repo.repo.stash_push(None, true).is_err());
            let only = crate::stash::StashOptions {
                paths: vec!["d".into()],
                ..Default::default()
            };
            assert!(repo.repo.stash_with(&only).is_err());
        };
        std::fs::remove_file(repo.path().join("d")).unwrap();
        repo.write("d/key.env", "secret\n");
        refused(&repo);
        assert_eq!(repo.read("d/key.env"), "secret\n");

        std::fs::remove_file(repo.path().join("d/key.env")).unwrap();
        let inner = Repository::init(repo.path().join("d")).unwrap();
        std::fs::write(inner.root().join("work"), "w\n").unwrap();
        refused(&repo);
        assert_eq!(repo.read("d/work"), "w\n");

        // Ordinary new files are in the snapshot
        std::fs::remove_dir_all(repo.path().join("d")).unwrap();
        repo.write("d/new", "n\n");
        repo.repo.discard(&["d".into()]).unwrap();
        assert_eq!(repo.read("d"), "file\n");
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("d/new"), "n\n");
    }

    #[test]
    fn a_hunk_is_only_changed_when_it_is_the_one_that_was_seen() {
        let repo = TestRepo::new();
        let text = |a: &str, b: &str, c: &str| format!("{a}\n{0}{b}\n{0}{c}\n", "same\n".repeat(10));
        repo.commit("f", &text("a", "b", "c"), "one");
        repo.write("f", text("A", "B", "C"));
        let seen = repo
            .repo
            .file_diff(&DiffSource::Unstaged, "f", DiffOptions::default())
            .unwrap()
            .hunks;
        assert_eq!(seen.len(), 3);
        let edit = |edit, ix| {
            repo.repo
                .edit_seen_lines(edit, "f", &LineSelection::Hunks(vec![ix]), &seen)
        };
        edit(LineEdit::Stage, 0).unwrap();
        // The second hunk is the first now; its old number belongs to the third
        assert_eq!(edit(LineEdit::Discard, 1).unwrap_err().code, ErrorCode::StalePlan);
        assert_eq!(repo.read("f"), text("A", "B", "C"));
    }

    #[test]
    fn a_folder_after_a_staged_removal_is_not_thrown_away() {
        for nested in [false, true] {
            let repo = TestRepo::new();
            repo.commit(".gitignore", "*.env\n", "one");
            let head = repo.commit("d", "file\n", "two");
            repo.git(&["rm", "-q", "d"]);
            let kept = if nested {
                Repository::init(repo.path().join("d")).unwrap();
                "d/work"
            } else {
                "d/key.env"
            };
            repo.write(kept, "mine\n");
            assert!(repo.repo.stash_push(None, true).is_err());
            assert!(repo.repo.stash_push(None, false).is_err());
            assert!(repo.repo.reset(&head, crate::commit::ResetMode::Hard).is_err());
            assert!(repo.repo.restore_version(&head).is_err());
            assert_eq!(repo.read(kept), "mine\n");
        }
    }

    #[test]
    fn an_ignored_file_in_place_of_a_folder_is_not_thrown_away() {
        let repo = TestRepo::new();
        repo.commit("a/b", "tracked\n", "one");
        repo.commit(".gitignore", "/a\n", "two");
        std::fs::remove_dir_all(repo.path().join("a")).unwrap();
        repo.write("a", "mine\n");
        assert!(repo.repo.discard(&["a/b".into()]).is_err());
        assert!(repo.repo.discard(&[]).is_err());
        assert!(repo.repo.stash_push(None, true).is_err());
        assert!(repo.repo.reset("HEAD", crate::commit::ResetMode::Hard).is_err());
        assert_eq!(repo.read("a"), "mine\n");
    }
}
