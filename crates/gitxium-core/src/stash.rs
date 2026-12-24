//! Stashes.

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Stash,
    repo::Repository,
};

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

    fn stash_tip(&self) -> Result<Option<String>> {
        let output = self
            .git()
            .args(["rev-parse", "-q", "--verify", "refs/stash"])
            .output()?;
        Ok((output.code == 0).then(|| output.line()))
    }

    /// Stashes the current changes.
    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<()> {
        let message = message.map(str::trim).filter(|message| !message.is_empty());
        self.mutate("stash.push", message.unwrap_or_default(), |git| {
            self.refuse_unsaveable_changes()?;
            let before = self.stash_tip()?;
            let mut git = git.args(["stash", "push", "-q"]);
            if include_untracked {
                git = git.arg("--include-untracked");
            }
            if let Some(message) = message {
                git = git.args(["-m", message]);
            }
            git.run()?;
            // Git reports success even when there was nothing to save
            if self.stash_tip()? == before {
                return Err(
                    GitError::new(ErrorCode::NothingToCommit, "there are no changes to stash")
                        .with_hint("Include untracked files if only new files exist."),
                );
            }
            Ok(())
        })
    }

    /// Applies a stash; when `pop` is true, drops it on success.
    pub fn stash_apply(&self, index: usize, pop: bool) -> Result<()> {
        let stash = self.stash_at(index)?;
        self.guard_ignored_stash(&stash.id)?;
        let action = if pop { "stash.pop" } else { "stash.apply" };
        self.mutate(action, &stash.message, |git| {
            self.same_stash(&stash)?;
            let name = format!("stash@{{{index}}}");
            let apply = |git: crate::runner::Git, options: &[&str]| {
                git.args(["stash", "apply", "-q"]).args(options).arg(&name).run()
            };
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
        })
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
        let stash = self.stash_at(index)?;
        self.mutate("stash.drop", &stash.message, |git| {
            self.same_stash(&stash)?;
            git.args(["stash", "drop", "-q", &format!("stash@{{{index}}}")])
                .run()?;
            Ok(())
        })
    }

    fn stash_at(&self, index: usize) -> Result<Stash> {
        self.stashes()?.into_iter().nth(index).ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, format!("there is no stash {index}"))
                .with_hint("The list may have changed. Refresh it.")
        })
    }

    /// Positions shift when another process adds or drops a stash, so the entry is checked again under the lock.
    fn same_stash(&self, expected: &Stash) -> Result<()> {
        if self.stash_at(expected.index)?.id == expected.id {
            return Ok(());
        }
        Err(
            GitError::new(ErrorCode::NotFound, "the stash list changed in the meantime")
                .with_hint("Refresh the list and try again."),
        )
    }

    /// Files a stash adds must not replace ignored ones.
    fn guard_ignored_stash(&self, id: &str) -> Result<()> {
        let output = self
            .git()
            .args([
                "diff",
                "--name-only",
                "--no-renames",
                "--no-ext-diff",
                "--diff-filter=A",
            ])
            .args([&format!("{id}^1"), id, "--"])
            .run()?;
        if output.stdout.is_empty() {
            return Ok(());
        }
        self.guard_ignored(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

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
}
