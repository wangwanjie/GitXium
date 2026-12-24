//! Line-by-line blame.

use crate::{error::Result, model::BlameLine, repo::Repository};

impl Repository {
    /// When `revision` is empty, includes uncommitted worktree lines.
    pub fn blame(&self, path: &str, revision: Option<&str>) -> Result<Vec<BlameLine>> {
        let _ = (path, revision);
        Err(crate::pending("blame"))
    }
}
