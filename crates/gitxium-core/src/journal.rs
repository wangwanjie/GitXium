//! Operation journal, checkpoints and undo.

use crate::{error::Result, model::JournalEntry, repo::Repository};

/// Handle for an operation that has started.
pub struct Pending {}

/// Records the state before an operation. Called by `Repository::mutate`.
pub(crate) fn begin(repo: &Repository, action: &str, target: &str) -> Result<Pending> {
    let _ = (repo, action, target);
    Ok(Pending {})
}

/// Records the outcome of an operation.
pub(crate) fn finish(repo: &Repository, pending: Pending, success: bool) -> Result<()> {
    let _ = (repo, pending, success);
    Ok(())
}

impl Repository {
    /// Recent operations, newest first.
    pub fn journal(&self, limit: usize) -> Result<Vec<JournalEntry>> {
        let _ = limit;
        Err(crate::pending("journal"))
    }

    /// Manual checkpoint: saves the full state, including uncommitted and untracked files, without touching the worktree or history.
    pub fn checkpoint(&self, name: &str) -> Result<JournalEntry> {
        let _ = name;
        Err(crate::pending("checkpoint"))
    }

    /// Restores the state before an entry ran, or a checkpoint's content. Restoring adds a new entry, so it can be undone too.
    pub fn restore_snapshot(&self, id: &str) -> Result<JournalEntry> {
        let _ = id;
        Err(crate::pending("restore_snapshot"))
    }

    /// Undoes the latest operation that has not been undone.
    pub fn undo(&self) -> Result<JournalEntry> {
        Err(crate::pending("undo"))
    }

    /// Redoes the latest undo.
    pub fn redo(&self) -> Result<JournalEntry> {
        Err(crate::pending("redo"))
    }

    /// Prunes old snapshots, keeping the latest `keep`; returns how many were removed.
    pub fn prune_journal(&self, keep: usize) -> Result<usize> {
        let _ = keep;
        Err(crate::pending("prune_journal"))
    }
}
