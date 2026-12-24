//! Stashes.

use crate::{error::Result, model::Stash, repo::Repository};

impl Repository {
    /// Lists stashes.
    pub fn stashes(&self) -> Result<Vec<Stash>> {
        Err(crate::pending("stashes"))
    }

    /// Stashes the current changes.
    pub fn stash_push(&self, message: Option<&str>, include_untracked: bool) -> Result<()> {
        let _ = (message, include_untracked);
        Err(crate::pending("stash_push"))
    }

    /// Applies a stash; when `pop` is true, drops it on success.
    pub fn stash_apply(&self, index: usize, pop: bool) -> Result<()> {
        let _ = (index, pop);
        Err(crate::pending("stash_apply"))
    }

    /// Drops a stash.
    pub fn stash_drop(&self, index: usize) -> Result<()> {
        let _ = (index,);
        Err(crate::pending("stash_drop"))
    }
}
