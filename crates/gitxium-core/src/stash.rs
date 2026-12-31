//! Stashes. Their positions shift whenever one is added or dropped, so everything here is chosen by commit ID.

use std::{
    collections::{BTreeSet, HashSet},
    fs,
};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    index::{FROM_STDIN, LITERAL, clean_paths, covers, remove_file},
    journal::{Blockers, Raw, nul_joined, nul_split},
    model::{DiffSource, FileChange, Oid, Stash},
    repo::Repository,
    runner::Git,
};

mod partial;

/// What goes into a new stash.
#[derive(Debug, Clone, Default)]
pub struct StashOptions {
    pub message: Option<String>,
    pub include_untracked: bool,
    /// Leaves what is staged where it is; the stash contains it all the same.
    pub keep_index: bool,
    /// Only these files; empty means everything. New files among them are always included.
    pub paths: Vec<String>,
}

/// A file inside a stash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StashedFile {
    #[serde(flatten)]
    pub change: FileChange,
    /// Git did not know the file when it was stashed.
    pub untracked: bool,
}

impl Repository {
    /// Lists stashes, newest first.
    pub fn stashes(&self) -> Result<Vec<Stash>> {
        if self.stash_tip()?.is_none() {
            return Ok(vec![]);
        }
        let output = self
            .git()
            .args([
                "log",
                "-g",
                "-z",
                "--no-show-signature",
                "--format=%H%x1f%ct%x1f%gs",
            ])
            .args(["refs/stash", "--"])
            .run()?
            .text();
        Ok(output
            .split('\0')
            .filter(|record| !record.is_empty())
            .enumerate()
            .filter_map(|(index, record)| {
                let mut fields = record.splitn(3, '\x1f');
                Some(Stash {
                    index,
                    id: fields.next()?.to_owned(),
                    time: fields.next()?.parse().ok()?,
                    message: fields.next()?.to_owned(),
                })
            })
            .collect())
    }

    /// The newest stash. A rebase that cannot bring back what it put aside leaves a new one.
    pub fn latest_stash(&self) -> Result<Option<String>> {
        self.stash_tip()
    }

    pub(crate) fn stash_tip(&self) -> Result<Option<String>> {
        let output = self
            .git()
            .args(["rev-parse", "-q", "--verify", "refs/stash"])
            .output()?;
        Ok((output.code == 0).then(|| output.line()))
    }

    /// Stashes the current changes.
    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<()> {
        self.stash_with(&StashOptions {
            message: message.map(str::to_owned),
            include_untracked,
            ..StashOptions::default()
        })
    }

    /// Stashes all changes or some of them.
    pub fn stash_with(&self, options: &StashOptions) -> Result<()> {
        let message = options
            .message
            .as_deref()
            .map(str::trim)
            .filter(|message| !message.is_empty());
        let paths = clean_paths(&options.paths)?;
        self.mutate("stash.push", message.unwrap_or_default(), |git| {
            self.stash_now(git, &paths, message, options)
        })
    }

    /// Stashes as part of an operation that is recorded already.
    pub(crate) fn stash_now(
        &self,
        git: Git,
        paths: &[Raw],
        message: Option<&str>,
        options: &StashOptions,
    ) -> Result<()> {
        self.refuse_unsaveable_changes()?;
        // Files whose removal is staged come back as well, unless the index stays
        if !options.keep_index
            && let Some(head) = self.head_commit()?
        {
            self.guard_ignored(&head)?;
        }
        let nothing = || {
            GitError::new(ErrorCode::NothingToCommit, "there are no changes to stash")
                .with_hint("Include untracked files if only new files exist.")
        };
        if !paths.is_empty() {
            return if self.stash_files_only(paths, message, options.keep_index, true)? {
                Ok(())
            } else {
                Err(nothing())
            };
        }
        // `git stash` itself fails for files whose folder was replaced by a link
        let behind_link = |(_, above): &(Raw, Raw)| above.under(self.root()).is_symlink();
        if self.blocked_files()?.iter().any(behind_link) {
            self.stash_files_only(paths, message, options.keep_index, options.include_untracked)?;
            return Ok(());
        }
        let before = self.stash_tip()?;
        let mut git = git.args(["stash", "push", "-q"]);
        if options.include_untracked {
            git = git.arg("--include-untracked");
        }
        if options.keep_index {
            git = git.arg("--keep-index");
        }
        if let Some(message) = message {
            git = git.args(["-m", message]);
        }
        git.run()?;
        // Git reports success even when there was nothing to save
        if self.stash_tip()? == before {
            return Err(nothing());
        }
        Ok(())
    }

    /// Builds the stash from exactly these files. `git stash push -- <paths>` would also record whatever else is
    /// staged, and bring it back when the stash is applied. Returns `false` when none of the files has changes.
    pub(crate) fn stash_files_only(
        &self,
        paths: &[Raw],
        message: Option<&str>,
        keep_index: bool,
        include_untracked: bool,
    ) -> Result<bool> {
        let Some(head) = self.head_commit()? else {
            return Err(
                GitError::new(ErrorCode::NotFound, "there is no commit to stash against")
                    .with_hint("Make the first commit, then stash."),
            );
        };
        if self.conflicted()?.iter().any(|path| covers(paths, path)) {
            return Err(
                GitError::new(ErrorCode::Conflict, "conflicted files cannot be stashed")
                    .with_hint("Resolve the conflicts first."),
            );
        }
        let list_all = |args: &[&str]| -> Result<BTreeSet<Raw>> {
            let output = self.git().args(args).run()?;
            Ok(nul_split(&output.stdout)
                .filter(|path| !path.0.ends_with(b"/"))
                .collect())
        };
        let list = |args: &[&str]| -> Result<BTreeSet<Raw>> {
            let mut files = list_all(args)?;
            files.retain(|path| covers(paths, path));
            Ok(files)
        };
        let names = [
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--ignore-submodules=all",
        ];
        let mut changed = list(&[&names[..], &[&head, "--"]].concat())?;
        changed.extend(list(&[&names[..], &["--cached", &head, "--"]].concat())?);
        let mut blockers = Blockers::new(self.root());
        // Bringing a file back removes the link or file that took the place of its folder, so that has to be saved too
        let displaced: BTreeSet<Raw> = changed.iter().filter_map(|path| blockers.of(path)).collect();
        let mut new = list_all(&["ls-files", "-z", "--others", "--exclude-standard"])?;
        new.retain(|path| {
            !changed.contains(path) && (displaced.contains(path) || include_untracked && covers(paths, path))
        });
        if changed.is_empty() && new.is_empty() {
            return Ok(false);
        }
        self.refuse_unsaveable(changed.iter().chain(&new))?;

        let dir = tempfile::tempdir()?;
        let scratch = |name: &str| self.git().writes().env("GIT_INDEX_FILE", dir.path().join(name));
        let tree = |name: &str| -> Result<Oid> { Ok(scratch(name).arg("write-tree").run()?.line()) };
        scratch("tracked").args(["read-tree", &head]).run()?;
        // First as staged, then as on disk
        scratch("tracked")
            .args(["update-index", "--add", "-z", "--index-info"])
            .stdin(self.staged_entries(&changed, head.len())?)
            .run()?;
        let staged = tree("tracked")?;
        let mut add = |name: &str, paths: &BTreeSet<Raw>| -> Result<()> {
            // Git refuses these instead of taking them for deleted
            let (gone, rest): (Vec<&Raw>, Vec<&Raw>) =
                paths.iter().partition(|path| blockers.of(path).is_some());
            for (option, paths) in [("--force-remove", gone), ("--remove", rest)] {
                if !paths.is_empty() {
                    scratch(name)
                        .args(["update-index", "--add", option, "-z", "--stdin"])
                        .stdin(nul_joined(paths))
                        .run()?;
                }
            }
            Ok(())
        };
        add("tracked", &changed)?;
        let on_disk = tree("tracked")?;

        let branch = self
            .git()
            .args(["symbolic-ref", "--short", "-q", "HEAD"])
            .output()?;
        let branch = if branch.code == 0 {
            branch.line()
        } else {
            "(no branch)".to_owned()
        };
        let subject = self
            .git()
            .args(["log", "-1", "--format=%h %s", &head, "--"])
            .run()?
            .line();
        let title = match message {
            Some(message) => format!("On {branch}: {message}"),
            None => format!("WIP on {branch}: {subject}"),
        };
        let staged = self.stash_commit(&staged, &[&head], &format!("index on {branch}: {subject}"))?;
        let mut parents = vec![head.clone(), staged];
        if !new.is_empty() {
            add("new", &new)?;
            let new = tree("new")?;
            parents.push(self.stash_commit(&new, &[], &format!("untracked files on {branch}: {subject}"))?);
        }
        let parents: Vec<&str> = parents.iter().map(String::as_str).collect();
        let stash = self.stash_commit(&on_disk, &parents, &title)?;
        self.git()
            .writes()
            .args(["stash", "store", "-q", "-m", &title, &stash])
            .run()?;

        self.clear_stashed(&changed, &new, &head, keep_index)?;
        Ok(true)
    }

    /// Input for `update-index --index-info` that repeats what the index has for these files.
    fn staged_entries(&self, paths: &BTreeSet<Raw>, id_length: usize) -> Result<Vec<u8>> {
        let output = self.git().args(["ls-files", "-s", "-z"]).run()?;
        let mut missing: BTreeSet<&Raw> = paths.iter().collect();
        let mut present = vec![];
        for record in output.stdout.split(|byte| *byte == 0) {
            let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            let path = Raw::from(&record[tab + 1..]);
            if missing.remove(&path) {
                present.extend_from_slice(record);
                present.push(0);
            }
        }
        // Removals come first so a file or link can take the place of a folder
        let mut entries = vec![];
        for path in missing {
            entries.extend_from_slice(format!("0 {}\t", "0".repeat(id_length)).as_bytes());
            entries.extend_from_slice(&path.0);
            entries.push(0);
        }
        entries.extend(present);
        Ok(entries)
    }

    fn stash_commit(&self, tree: &str, parents: &[&str], message: &str) -> Result<Oid> {
        // Git signs stashes with this name as well when the user has none; a stash is never published
        let mut git = ["AUTHOR", "COMMITTER"]
            .iter()
            .fold(self.git().writes(), |git, role| {
                git.env(format!("GIT_{role}_NAME"), "git")
                    .env(format!("GIT_{role}_EMAIL"), "git@stash")
            });
        git = git.args(["commit-tree", "--no-gpg-sign", "-F", "-", tree]);
        for parent in parents {
            git = git.args(["-p", parent]);
        }
        Ok(git.stdin(message).run()?.line())
    }

    /// Takes the stashed changes out of the worktree, and out of the index unless it is kept.
    fn clear_stashed(
        &self,
        changed: &BTreeSet<Raw>,
        new: &BTreeSet<Raw>,
        head: &str,
        keep_index: bool,
    ) -> Result<()> {
        let source = if keep_index {
            self.git().args(["ls-files", "-z"]).run()?
        } else {
            self.git()
                .args(["ls-tree", "-r", "-z", "--name-only", head])
                .run()?
        };
        let known: HashSet<Raw> = nul_split(&source.stdout).collect();
        let (back, gone): (Vec<&Raw>, Vec<&Raw>) = changed.iter().partition(|path| known.contains(path));
        if !gone.is_empty() && !keep_index {
            self.git()
                .writes()
                .args(["update-index", "--force-remove", "-z", "--stdin"])
                .stdin(nul_joined(gone.iter().copied()))
                .run()?;
        }
        for path in gone.into_iter().chain(new) {
            remove_file(self.root(), path)?;
        }
        if back.is_empty() {
            return Ok(());
        }
        let mut git = self.git().writes().args([LITERAL, "restore", "--worktree"]);
        if !keep_index {
            git = git.args(["--staged", &format!("--source={head}")]);
        }
        git.args(FROM_STDIN).stdin(nul_joined(back)).run()?;
        Ok(())
    }

    /// Applies a stash; when `pop` is true, drops it on success.
    pub fn stash_apply(&self, index: usize, pop: bool) -> Result<()> {
        self.apply_stash(&self.stash_at(index)?, pop)
    }

    /// Like `stash_apply`, for a stash chosen from a list that may be outdated by now.
    pub fn stash_apply_id(&self, id: &str, pop: bool) -> Result<()> {
        self.apply_stash(&self.find_stash(id)?, pop)
    }

    fn apply_stash(&self, stash: &Stash, pop: bool) -> Result<()> {
        self.guard_ignored_since(Some(&format!("{}^1", stash.id)), &stash.id)?;
        let action = if pop { "stash.pop" } else { "stash.apply" };
        self.mutate(action, &stash.message, |git| self.apply_now(git, stash, pop))
    }

    /// Applies a stash as part of an operation that is recorded already.
    pub(crate) fn apply_now(&self, git: Git, stash: &Stash, pop: bool) -> Result<()> {
        let name = self.position(stash)?;
        let apply =
            |git: Git, options: &[&str]| git.args(["stash", "apply", "-q"]).args(options).arg(&name).run();
        // Restoring what was staged is only possible while the index still fits; git then changes nothing
        if let Err(error) = apply(git, &["--index"]) {
            if !error.message.contains("without --index") {
                return Err(self.explain_apply(error));
            }
            apply(self.git().writes(), &[]).map_err(|error| self.explain_apply(error))?;
        }
        if pop {
            self.git().writes().args(["stash", "drop", "-q", &name]).run()?;
        }
        Ok(())
    }

    /// In quiet mode git does not mention conflicts, but the index shows them.
    fn explain_apply(&self, error: GitError) -> GitError {
        let conflicts = self.git().args(["ls-files", "-u"]).output();
        if conflicts.is_ok_and(|output| !output.stdout.is_empty()) {
            return GitError::new(ErrorCode::Conflict, "the stash conflicts with the current files")
                .with_hint("Resolve the conflicts. The stash is kept until you drop it.");
        }
        error
    }

    /// Drops a stash.
    pub fn stash_drop(&self, index: usize) -> Result<()> {
        self.drop_stash(&self.stash_at(index)?)
    }

    /// Like `stash_drop`, for a stash chosen from a list that may be outdated by now.
    pub fn stash_drop_id(&self, id: &str) -> Result<()> {
        self.drop_stash(&self.find_stash(id)?)
    }

    /// Drops several stashes as one step, or none if one of them is gone already.
    pub fn stash_drop_ids(&self, ids: &[String]) -> Result<()> {
        let stashes: Vec<Stash> = ids.iter().map(|id| self.find_stash(id)).collect::<Result<_>>()?;
        self.drop_stashes(&stashes)
    }

    fn drop_stash(&self, stash: &Stash) -> Result<()> {
        self.drop_stashes(std::slice::from_ref(stash))
    }

    fn drop_stashes(&self, stashes: &[Stash]) -> Result<()> {
        let name = match stashes {
            [] => return Ok(()),
            [only] => only.message.clone(),
            [first, rest @ ..] => format!("{} +{}", first.message, rest.len()),
        };
        self.mutate("stash.drop", &name, |_| {
            for stash in stashes {
                self.position(stash)?;
            }
            for stash in stashes {
                // Each one that goes moves those below it up
                let name = self.position(stash)?;
                self.git().writes().args(["stash", "drop", "-q", &name]).run()?;
            }
            Ok(())
        })
    }

    /// Starts a branch where the stash was made and puts the changes there. The stash is dropped once that worked.
    pub fn stash_branch(&self, id: &str, name: &str) -> Result<()> {
        self.check_ref_name("refs/heads/", name)?;
        let stash = self.find_stash(id)?;
        self.guard_ignored(&format!("{}^1", stash.id))?;
        self.mutate("stash.branch", name, |git| {
            self.refuse_unsaveable_changes()?;
            let position = self.position(&stash)?;
            git.args(["stash", "branch", name, &position])
                .run()
                .map_err(|error| self.explain_apply(error))?;
            Ok(())
        })
    }

    /// Lists what is in a stash, compared with the commit it was made on.
    pub fn stash_files(&self, id: &str) -> Result<Vec<StashedFile>> {
        let id = self.resolve(id)?;
        let source = |from: String, to: String| DiffSource::Range {
            from,
            to,
            three_dot: false,
        };
        let tracked = self.tracked_changes(&source(format!("{id}^1"), id.clone()), &[])?;
        let mut files: Vec<StashedFile> = tracked
            .into_iter()
            .map(|change| StashedFile {
                change,
                untracked: false,
            })
            .collect();
        if let Some(new) = self.stashed_untracked(&id)? {
            let empty = self.empty_tree()?;
            let new = self.tracked_changes(&source(empty, new), &[])?;
            files.extend(new.into_iter().map(|change| StashedFile {
                change,
                untracked: true,
            }));
        }
        Ok(files)
    }

    /// New files are kept in a third parent, if there were any.
    fn stashed_untracked(&self, id: &str) -> Result<Option<Oid>> {
        let output = self
            .git()
            .args(["rev-parse", "-q", "--verify", &format!("{id}^3")])
            .output()?;
        Ok((output.code == 0).then(|| output.line()))
    }

    /// Takes one file out of a stash into the worktree. Edits made since are kept when both fit together; otherwise
    /// nothing changes. The stash and the index stay as they are.
    pub fn stash_restore_file(&self, id: &str, path: &str) -> Result<()> {
        clean_paths(&[path.to_owned()])?;
        let stash = self.find_stash(id)?;
        self.mutate("stash.restore_file", path, |git| {
            self.position(&stash)?;
            let raw = Raw::from(path);
            self.refuse_unsaveable([&raw])?;
            let base = self.entry_in(&format!("{}^1", stash.id), path)?;
            let mut source = stash.id.clone();
            let mut wanted = self.entry_in(&source, path)?;
            if base.is_none()
                && wanted.is_none()
                && let Some(new) = self.stashed_untracked(&stash.id)?
            {
                wanted = self.entry_in(&new, path)?;
                source = new;
            }
            if wanted == base {
                return Err(
                    GitError::new(ErrorCode::NotFound, format!("{path} is not in this stash"))
                        .with_hint("Refresh the list and try again."),
                );
            }
            let current = self.file_on_disk(&raw)?;
            let current_id = current.as_ref().map(|entry| &entry.oid);
            if current_id == wanted.as_ref().map(|entry| &entry.oid) {
                return Ok(());
            }
            if current_id == base.as_ref().map(|entry| &entry.oid) {
                git.args([LITERAL, "restore", "--worktree"])
                    .arg(format!("--source={source}"))
                    .args(["--", path])
                    .run()?;
                return Ok(());
            }
            let merged = match (&base, &wanted, &current) {
                (Some(base), Some(wanted), Some(current))
                    if [base, wanted, current].iter().all(|entry| entry.is_text_file()) =>
                {
                    self.merge_blobs(&current.oid, &base.oid, &wanted.oid)?
                }
                _ => None,
            };
            let Some(merged) = merged else {
                return Err(GitError::new(
                    ErrorCode::Conflict,
                    format!("{path} has other changes that do not fit"),
                )
                .with_hint("Nothing was changed. Commit or discard them first, then take the file again."));
            };
            let content = self
                .git()
                .args(["cat-file", "--filters", &format!("--path={path}"), &merged])
                .run()?
                .stdout;
            // Writing into the existing file keeps its permissions
            fs::write(self.root().join(path), content)?;
            Ok(())
        })
    }

    pub(crate) fn entry_in(&self, tree: &str, path: &str) -> Result<Option<Entry>> {
        let output = self
            .git()
            .args([LITERAL, "ls-tree", "-z", tree, "--", path])
            .run()?
            .text();
        // `mode type object<TAB>path`
        let mut fields = output.split(['\t', ' ']);
        Ok(match (fields.next(), fields.next(), fields.next()) {
            (Some(mode), Some(_), Some(oid)) => Some(Entry {
                mode: mode.to_owned(),
                oid: oid.to_owned(),
            }),
            _ => None,
        })
    }

    /// The file as Git would store it now.
    fn file_on_disk(&self, path: &Raw) -> Result<Option<Entry>> {
        let Some(metadata) = self.file_metadata(&path.text())? else {
            return Ok(None);
        };
        if !metadata.is_file() {
            return Err(GitError::new(
                ErrorCode::Conflict,
                format!("{} is not an ordinary file here", path.text()),
            )
            .with_hint("Nothing was changed. Move it away first."));
        }
        let output = self
            .git()
            .writes()
            .args(["hash-object", "-w", "--", &path.text()])
            .run()?;
        Ok(Some(Entry {
            mode: "100644".into(),
            oid: output.line(),
        }))
    }

    /// The merged blob, or `None` when both sides changed the same lines or the content is not text.
    fn merge_blobs(&self, current: &str, base: &str, other: &str) -> Result<Option<Oid>> {
        let dir = tempfile::tempdir()?;
        let mut names = vec![];
        for (name, oid) in [("current", current), ("base", base), ("other", other)] {
            let content = self.git().args(["cat-file", "blob", oid]).run()?.stdout;
            fs::write(dir.path().join(name), content)?;
            names.push(dir.path().join(name));
        }
        let output = self
            .git()
            .args(["merge-file", "-p", "-q", "--"])
            .args(&names)
            .output()?;
        // Counts the conflicts; negative numbers, seen as 255, are errors such as binary content
        if output.code != 0 {
            return Ok(None);
        }
        let merged = self
            .git()
            .writes()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(output.stdout)
            .run()?;
        Ok(Some(merged.line()))
    }

    fn stash_at(&self, index: usize) -> Result<Stash> {
        self.stashes()?.into_iter().nth(index).ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, format!("there is no stash {index}"))
                .with_hint("The list may have changed. Refresh it.")
        })
    }

    pub(crate) fn find_stash(&self, id: &str) -> Result<Stash> {
        self.stashes()?
            .into_iter()
            .find(|stash| stash.id == id)
            .ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, "this stash no longer exists")
                    .with_hint("Refresh the list. If it was dropped here, undo brings it back.")
            })
    }

    /// Where the stash is now. Asked under the lock, because another process may have added or dropped one.
    fn position(&self, stash: &Stash) -> Result<String> {
        Ok(format!("stash@{{{}}}", self.find_stash(&stash.id)?.index))
    }
}

/// A file in a tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub mode: String,
    pub oid: Oid,
}

impl Entry {
    fn is_text_file(&self) -> bool {
        self.mode.starts_with("100")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn several_stashes_are_dropped_as_one_step() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        for text in ["x", "y", "z"] {
            repo.write("a", text);
            repo.git(&["stash", "push", "-q", "-m", text]);
        }
        let ids = || -> Vec<String> {
            repo.repo
                .stashes()
                .unwrap()
                .into_iter()
                .map(|stash| stash.id)
                .collect()
        };
        let all = ids();
        let missing = vec![all[0].clone(), repo.git(&["rev-parse", "HEAD"])];
        assert!(repo.repo.stash_drop_ids(&missing).is_err());
        assert_eq!(ids(), all);
        repo.repo
            .stash_drop_ids(&[all[0].clone(), all[2].clone()])
            .unwrap();
        assert_eq!(ids(), all[1..2]);
        repo.repo.undo().unwrap();
        assert_eq!(ids(), all);
    }

    #[test]
    fn pushes_lists_and_restores_staged_state() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        assert_eq!(repo.repo.stashes().unwrap(), vec![]);
        assert_eq!(
            repo.repo.stash_push(None, true).unwrap_err().code,
            ErrorCode::NothingToCommit
        );
        repo.write("a", "2\n");
        repo.git(&["add", "a"]);
        repo.write("a", "3\n");
        repo.write("新文件", "n");
        repo.repo.stash_push(Some("进行中"), true).unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
        repo.write("a", "other\n");
        repo.repo.stash_push(None, false).unwrap();
        let stashes = repo.repo.stashes().unwrap();
        assert_eq!(stashes.len(), 2);
        assert_eq!(
            (stashes[1].index, stashes[1].message.as_str()),
            (1, "On main: 进行中")
        );
        assert!(stashes[1].time > 0);
        repo.repo.stash_apply(1, true).unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "MM a\n?? 新文件");
        assert_eq!(repo.repo.stashes().unwrap().len(), 1);
        for index in [1, 99] {
            assert_eq!(repo.repo.stash_drop(index).unwrap_err().code, ErrorCode::NotFound);
        }
    }

    #[test]
    fn a_conflicting_pop_keeps_the_stash() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.write("a", "stashed\n");
        repo.repo.stash_push(None, false).unwrap();
        repo.commit("a", "committed\n", "two");
        assert_eq!(
            repo.repo.stash_apply(0, true).unwrap_err().code,
            ErrorCode::Conflict
        );
        assert_eq!(repo.repo.stashes().unwrap().len(), 1);
        let conflict = repo.repo.conflict("a").unwrap();
        assert_eq!(
            (conflict.ours_label.as_str(), conflict.theirs_label.as_str()),
            ("main", "stash")
        );
    }

    fn only(paths: &[&str], keep_index: bool) -> StashOptions {
        StashOptions {
            keep_index,
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            ..StashOptions::default()
        }
    }

    #[test]
    fn stashes_chosen_files_and_leaves_the_others() {
        let repo = TestRepo::new();
        repo.commit("a", "a\n", "one");
        repo.commit("b", "b\n", "two");
        repo.write("a", "a2\n");
        repo.write("b", "b2\n");
        repo.write("new [1]", "n\n");
        repo.write("other", "o\n");
        repo.git(&["add", "b"]);
        repo.repo.stash_with(&only(&["a", "new [1]"], false)).unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "M  b\n?? other");
        let id = repo.repo.stashes().unwrap()[0].id.clone();
        let files: Vec<_> = repo
            .repo
            .stash_files(&id)
            .unwrap()
            .into_iter()
            .map(|file| (file.change.path, file.untracked))
            .collect();
        assert_eq!(files, [("a".to_owned(), false), ("new [1]".to_owned(), true)]);
        repo.repo.undo().unwrap();
        assert_eq!(
            (repo.read("a").as_str(), repo.read("new [1]").as_str()),
            ("a2\n", "n\n")
        );
        assert!(repo.repo.stashes().unwrap().is_empty());
    }

    #[test]
    fn a_partial_stash_has_staged_deleted_and_added_files() {
        let repo = TestRepo::new();
        repo.commit("both", "1\n2\n3\n", "one");
        repo.commit("gone", "g\n", "two");
        repo.commit("other", "o\n", "three");
        repo.write("both", "1 staged\n2\n3\n");
        repo.write("added", "+\n");
        repo.git(&["add", "both", "added"]);
        repo.write("both", "1 staged\n2\n3 later\n");
        std::fs::remove_file(repo.path().join("gone")).unwrap();
        repo.write("other", "o2\n");
        repo.git(&["add", "other"]);
        let before = repo.git(&["status", "--porcelain"]);
        repo.repo
            .stash_with(&only(&["both", "gone", "added"], false))
            .unwrap();
        assert_eq!(repo.git(&["status", "--porcelain"]), "M  other");
        assert_eq!(
            (repo.read("both").as_str(), repo.read("gone").as_str()),
            ("1\n2\n3\n", "g\n")
        );
        repo.git(&["commit", "-q", "-m", "other"]);
        repo.write("other", "untouched\n");
        let id = repo.repo.stashes().unwrap()[0].id.clone();
        repo.repo.stash_apply_id(&id, true).unwrap();
        assert_eq!(before, "A  added\nMM both\n D gone\nM  other");
        assert_eq!(
            repo.git(&["status", "--porcelain"]),
            "A  added\nMM both\n D gone\n M other"
        );
        assert_eq!(repo.read("other"), "untouched\n");
    }

    #[test]
    fn keeping_the_index_leaves_what_is_staged() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n2\n3\n", "one");
        repo.write("a", "1 staged\n2\n3\n");
        repo.git(&["add", "a"]);
        repo.write("a", "1 staged\n2\n3 later\n");
        repo.repo
            .stash_with(&StashOptions {
                keep_index: true,
                ..StashOptions::default()
            })
            .unwrap();
        assert_eq!(repo.read("a"), "1 staged\n2\n3\n");
        assert_eq!(repo.git(&["status", "--porcelain"]), "M  a");
        repo.write("a", "1 staged\n2\n3 again\n");
        repo.repo.stash_with(&only(&["a"], true)).unwrap();
        assert_eq!(repo.read("a"), "1 staged\n2\n3\n");
        assert_eq!(repo.git(&["status", "--porcelain"]), "M  a");
    }

    #[test]
    fn a_stash_is_found_by_its_id_after_positions_shifted() {
        let repo = TestRepo::new();
        repo.commit("a", "a\n", "one");
        repo.write("a", "first\n");
        repo.repo.stash_push(Some("first"), false).unwrap();
        let first = repo.repo.stashes().unwrap()[0].id.clone();
        repo.write("a", "second\n");
        repo.repo.stash_push(Some("second"), false).unwrap();
        repo.repo.stash_drop_id(&first).unwrap();
        let left = repo.repo.stashes().unwrap();
        assert!(left.len() == 1 && left[0].message.ends_with("second"), "{left:?}");
        let error = repo.repo.stash_apply_id(&first, true).unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert_eq!(repo.read("a"), "a\n");
    }

    #[test]
    fn one_file_joins_later_edits_or_changes_nothing() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n2\n3\n4\n5\n", "one");
        repo.commit("b", "b\n", "two");
        repo.write("a", "1 stashed\n2\n3\n4\n5\n");
        repo.write("b", "b stashed\n");
        repo.write("new", "n\n");
        repo.repo.stash_push(None, true).unwrap();
        let id = repo.repo.stashes().unwrap()[0].id.clone();
        repo.repo.stash_restore_file(&id, "b").unwrap();
        repo.repo.stash_restore_file(&id, "new").unwrap();
        assert_eq!(
            (repo.read("b").as_str(), repo.read("new").as_str()),
            ("b stashed\n", "n\n")
        );
        assert_eq!(repo.read("a"), "1\n2\n3\n4\n5\n");

        repo.write("a", "1\n2\n3\n4\n5 later\n");
        repo.repo.stash_restore_file(&id, "a").unwrap();
        assert_eq!(repo.read("a"), "1 stashed\n2\n3\n4\n5 later\n");
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("a"), "1\n2\n3\n4\n5 later\n");

        repo.write("a", "1 other\n2\n3\n4\n5\n");
        let error = repo.repo.stash_restore_file(&id, "a").unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(repo.read("a"), "1 other\n2\n3\n4\n5\n");
        assert_eq!(repo.repo.stashes().unwrap().len(), 1);
        assert!(repo.repo.stash_restore_file(&id, "missing").is_err());
    }

    #[test]
    fn a_branch_starts_where_the_stash_was_made() {
        let repo = TestRepo::new();
        let base = repo.commit("a", "1\n", "one");
        repo.write("a", "stashed\n");
        repo.repo.stash_push(None, false).unwrap();
        let id = repo.repo.stashes().unwrap()[0].id.clone();
        repo.commit("a", "went on\n", "two");
        assert!(repo.repo.stash_branch(&id, "-x").is_err());
        repo.repo.stash_branch(&id, "rescue").unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), base);
        assert_eq!(repo.git(&["branch", "--show-current"]), "rescue");
        assert_eq!(repo.read("a"), "stashed\n");
        assert!(repo.repo.stashes().unwrap().is_empty());
    }
}
