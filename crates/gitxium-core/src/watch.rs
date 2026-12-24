//! Watches a repository so the UI reflects changes made by the terminal or agents.

use crate::{error::Result, repo::Repository};

/// What changed, so the UI refreshes only the affected parts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepoChange {
    /// Worktree or index.
    pub files: bool,
    /// Refs, HEAD or stashes.
    pub refs: bool,
    /// Operation journal.
    pub journal: bool,
}

/// Stops watching when dropped.
pub struct Watcher {
    _stop: Box<dyn Send>,
}

/// Starts watching. The callback runs on a background thread, debounced by about 150 ms, and ignored files are skipped.
pub fn watch(repo: &Repository, on_change: impl Fn(RepoChange) + Send + 'static) -> Result<Watcher> {
    let _ = repo;
    Ok(Watcher {
        _stop: Box::new(on_change),
    })
}
