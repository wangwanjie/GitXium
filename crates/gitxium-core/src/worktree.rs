//! Worktrees, often used to let several agents work in parallel.

use std::path::Path;

use crate::{error::Result, model::Worktree, repo::Repository};

impl Repository {
    /// Lists worktrees.
    pub fn worktrees(&self) -> Result<Vec<Worktree>> {
        Err(crate::pending("worktrees"))
    }

    /// Adds a worktree; creates a new branch when `create` is true.
    pub fn add_worktree(&self, path: &Path, branch: &str, create: bool) -> Result<()> {
        let _ = (path, branch, create);
        Err(crate::pending("add_worktree"))
    }

    /// Removes a worktree; fails when it has uncommitted changes and `force` is false.
    pub fn remove_worktree(&self, path: &Path, force: bool) -> Result<()> {
        let _ = (path, force);
        Err(crate::pending("remove_worktree"))
    }
}
