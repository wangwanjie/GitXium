//! Staging, unstaging and discarding.

use crate::{error::Result, model::LineSelection, repo::Repository};

impl Repository {
    /// Stages paths, including additions and deletions; an empty list means everything.
    pub fn stage(&self, paths: &[String]) -> Result<()> {
        let _ = (paths,);
        Err(crate::pending("stage"))
    }

    /// Unstages paths; an empty list means everything. Works before the first commit.
    pub fn unstage(&self, paths: &[String]) -> Result<()> {
        let _ = (paths,);
        Err(crate::pending("unstage"))
    }

    /// Discards unstaged changes; untracked files are deleted (recoverable from the snapshot).
    pub fn discard(&self, paths: &[String]) -> Result<()> {
        let _ = (paths,);
        Err(crate::pending("discard"))
    }

    /// Stages hunks or lines; indices refer to `file_diff(Unstaged, path)` with default options.
    pub fn stage_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        let _ = (path, selection);
        Err(crate::pending("stage_lines"))
    }

    /// Unstages hunks or lines; indices refer to `file_diff(Staged, path)`.
    pub fn unstage_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        let _ = (path, selection);
        Err(crate::pending("unstage_lines"))
    }

    /// Discards hunks or lines; indices refer to `file_diff(Unstaged, path)`.
    pub fn discard_lines(&self, path: &str, selection: &LineSelection) -> Result<()> {
        let _ = (path, selection);
        Err(crate::pending("discard_lines"))
    }
}
