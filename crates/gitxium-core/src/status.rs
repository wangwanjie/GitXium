//! Worktree status.

use crate::{error::Result, model::Status, repo::Repository};

impl Repository {
    /// Returns branch, files and ongoing operation in one call (`git status --porcelain=v2 -z`), with line counts.
    pub fn status(&self) -> Result<Status> {
        Err(crate::pending("status"))
    }
}
