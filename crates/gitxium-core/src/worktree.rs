//! Worktrees, often used to let several agents work in parallel.

use std::path::{Path, PathBuf};

use crate::{
    error::{ErrorCode, GitError, Result},
    journal,
    model::Worktree,
    repo::Repository,
};

mod family;
mod manage;
mod overview;

pub use family::*;
pub use manage::*;
pub use overview::*;

impl Repository {
    /// Lists worktrees.
    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        let output = self.git().args(["worktree", "list", "--porcelain"]).run()?.text();
        let mut worktrees: Vec<Worktree> = vec![];
        for line in output.lines() {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            if key == "worktree" {
                worktrees.push(Worktree {
                    path: PathBuf::from(value),
                    head: None,
                    branch: None,
                    // Git always lists the main worktree first
                    is_main: worktrees.is_empty(),
                    locked: false,
                    prunable: false,
                });
                continue;
            }
            let Some(current) = worktrees.last_mut() else {
                continue;
            };
            match key {
                "HEAD" => {
                    current.head = Some(value.to_owned()).filter(|id| id.bytes().any(|byte| byte != b'0'));
                }
                "branch" => {
                    current.branch = Some(value.strip_prefix("refs/heads/").unwrap_or(value).to_owned());
                }
                "locked" => current.locked = true,
                "prunable" => current.prunable = true,
                _ => {}
            }
        }
        Ok(worktrees)
    }

    /// Adds a worktree; creates a new branch when `create` is true. Relative paths start at the repository root.
    pub fn add_worktree(&self, path: &Path, branch: &str, create: bool) -> Result<()> {
        self.check_ref_name("refs/heads/", branch)?;
        let full = self.root().join(path);
        self.mutate("worktree.add", &full.to_string_lossy(), |git| {
            let git = git.args(["worktree", "add", "-q"]);
            if create {
                git.args(["-b", branch, "--"]).arg(&full)
            } else {
                git.arg("--").arg(&full).arg(branch)
            }
            .run()?;
            Ok(())
        })
    }

    /// Removes a worktree; fails when it has uncommitted changes and `force` is false.
    ///
    /// The folder is moved into the git directory instead of being deleted, so undo restores it completely. Where that
    /// is impossible, on another disk for example, only `force` deletes it for good.
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<()> {
        self.take_away_worktree(path, force, force)
    }

    /// `may_delete` allows deleting the folder for good when it cannot be moved.
    fn take_away_worktree(&self, path: &Path, force: bool, may_delete: bool) -> Result<()> {
        let full = self.root().join(path);
        let real = canonical(&full);
        let worktree = self
            .worktrees()?
            .into_iter()
            .find(|worktree| canonical(&worktree.path) == real)
            .ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("no worktree at {}", full.display()))
                    .with_hint("Refresh the list; it may have been removed already.")
            })?;
        if worktree.is_main {
            return Err(GitError::invalid("the main worktree cannot be removed"));
        }
        if real == canonical(self.root()) {
            return Err(GitError::invalid("a worktree cannot remove itself")
                .with_hint("Open the main repository and remove it from there."));
        }
        if worktree.locked {
            return Err(GitError::new(
                ErrorCode::Locked,
                format!("the worktree {} is locked", full.display()),
            )
            .with_hint("Unlock it first."));
        }
        self.mutate("worktree.remove", &worktree.path.to_string_lossy(), |git| {
            if !force && real.is_dir() && self.uncommitted_in(&real)? > 0 {
                return Err(GitError::new(
                    ErrorCode::DirtyWorktree,
                    "the worktree contains uncommitted changes",
                )
                .with_hint("Commit them there, or force the removal."));
            }
            let name = journal::linked_worktrees(self)
                .into_iter()
                .find(|(_, candidate)| canonical(candidate) == real)
                .map(|(name, _)| name)
                .ok_or_else(|| {
                    GitError::new(ErrorCode::NotFound, format!("no worktree at {}", full.display()))
                })?;
            if let Err(error) = journal::retire_worktree(self, &name, &real) {
                if !may_delete {
                    return Err(error.with_hint(
                        "Nothing was removed. The folder cannot be kept for undo; forcing the removal deletes it for good.",
                    ));
                }
                // Another disk or a file in use: fall back to deleting, which the journal records as final
                git.args(["worktree", "remove", "--force", "--"])
                    .arg(&worktree.path)
                    .run()?;
            }
            Ok(())
        })
    }

    /// Counts files in one of this repository's worktrees that differ from its last commit, including new ones.
    /// An error means that nobody can tell, which must never be taken for "none".
    pub(crate) fn uncommitted_in(&self, path: &Path) -> Result<usize> {
        let status = self
            .open_worktree(path)?
            .git()
            .args(["status", "--porcelain", "--untracked-files=normal"])
            // Settings such as `diff.ignoreSubmodules` must not hide anything
            .arg("--ignore-submodules=none")
            .run()?;
        Ok(status.text().lines().count())
    }

    /// Opens a worktree of this repository. A folder that lost its `.git` file is refused; Git would answer for
    /// whatever repository lies around it.
    pub(crate) fn open_worktree(&self, path: &Path) -> Result<Repository> {
        let repo = Self::open(path)?;
        let is_ours = canonical(repo.common_dir()) == canonical(self.common_dir())
            && (repo.is_bare() || canonical(repo.root()) == canonical(path));
        if is_ours {
            return Ok(repo.with_actor(self.actor()));
        }
        Err(GitError::new(
            ErrorCode::NotFound,
            format!("{} is no longer a worktree of this repository", path.display()),
        )
        .with_hint("Look at the folder yourself before removing anything."))
    }
}

/// Compares paths despite links such as `/tmp` on macOS; missing folders are compared by their parent.
pub(crate) fn canonical(path: &Path) -> PathBuf {
    if let Ok(real) = dunce::canonicalize(path) {
        return real;
    }
    match (path.parent().map(dunce::canonicalize), path.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    #[test]
    fn adds_lists_and_removes() {
        let repo = TestRepo::new();
        let head = repo.commit("a", "a", "one");
        let path = repo.sibling("并行 agent");
        repo.repo.add_worktree(&path, "agent/一", true).unwrap();
        let list = repo.repo.worktrees().unwrap();
        assert_eq!(list.len(), 2);
        assert!(list[0].is_main && !list[1].is_main);
        assert_eq!(list[1].branch.as_deref(), Some("agent/一"));
        assert_eq!(list[1].head.as_ref(), Some(&head));
        let again = repo.repo.add_worktree(&repo.sibling("x"), "agent/一", false);
        assert!(again.is_err(), "a branch can only be checked out once");
        repo.git(&["worktree", "lock", &path.to_string_lossy()]);
        assert!(repo.repo.worktrees().unwrap()[1].locked);
        assert_eq!(
            repo.repo.remove_worktree(&path, true).unwrap_err().code,
            ErrorCode::Locked
        );
        repo.git(&["worktree", "unlock", &path.to_string_lossy()]);
        repo.repo.remove_worktree(&path, false).unwrap();
        assert!(!path.exists());
        assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
        assert!(repo.repo.remove_worktree(repo.path(), true).is_err());
        assert_eq!(
            repo.repo.remove_worktree(&path, true).unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn removes_worktrees_whose_folder_is_gone() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let path = repo.sibling("gone");
        repo.repo.add_worktree(&path, "gone", true).unwrap();
        std::fs::remove_dir_all(&path).unwrap();
        assert!(repo.repo.worktrees().unwrap()[1].prunable);
        repo.repo.remove_worktree(&path, false).unwrap();
        assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
    }
}
