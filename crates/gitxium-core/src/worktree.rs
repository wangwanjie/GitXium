//! Worktrees, often used to let several agents work in parallel.

use std::path::{Path, PathBuf};

use crate::{
    error::{ErrorCode, GitError, Result},
    journal,
    model::Worktree,
    repo::Repository,
    runner::Git,
};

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
    /// The folder is moved into the git directory instead of being deleted, so undo restores it completely.
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<()> {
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
            .with_hint("Unlock it first: git worktree unlock <path>"));
        }
        self.mutate("worktree.remove", &worktree.path.to_string_lossy(), |git| {
            if !force && real.is_dir() {
                let status = Git::at(&real)
                    .args(["status", "--porcelain", "--untracked-files=normal"])
                    .run()?;
                if !status.stdout.is_empty() {
                    return Err(GitError::new(
                        ErrorCode::DirtyWorktree,
                        "the worktree contains uncommitted changes",
                    )
                    .with_hint("Commit them there, or force the removal."));
                }
            }
            let name = journal::linked_worktrees(self)
                .into_iter()
                .find(|(_, candidate)| canonical(candidate) == real)
                .map(|(name, _)| name)
                .ok_or_else(|| {
                    GitError::new(ErrorCode::NotFound, format!("no worktree at {}", full.display()))
                })?;
            if journal::retire_worktree(self, &name, &real).is_err() {
                // Another disk or a file in use: fall back to deleting, which the journal records as final
                git.args(["worktree", "remove", "--force", "--"])
                    .arg(&worktree.path)
                    .run()?;
            }
            Ok(())
        })
    }
}

/// Compares paths despite links such as `/tmp` on macOS; missing folders are compared by their parent.
fn canonical(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    match (path.parent().map(Path::canonicalize), path.file_name()) {
        (Some(Ok(parent)), Some(name)) => parent.join(name),
        _ => path.to_owned(),
    }
}
