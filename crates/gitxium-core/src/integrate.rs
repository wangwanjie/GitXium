//! Merge, rebase, cherry-pick and revert. Conflicts return `Conflict` and leave the operation in progress.

use crate::{error::Result, model::Oid, repo::Repository};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MergeMode {
    #[default]
    Auto,
    FastForwardOnly,
    NoFastForward,
    /// Squash into staged changes without creating a commit.
    Squash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RebaseAction {
    Pick,
    Reword,
    Squash,
    Fixup,
    Drop,
}

/// One step of an interactive rebase, ordered oldest to newest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseStep {
    pub action: RebaseAction,
    pub commit: Oid,
    /// New message for `Reword` and `Squash`.
    pub message: Option<String>,
}

impl Repository {
    /// Merges into the current branch.
    pub fn merge(&self, revision: &str, mode: MergeMode) -> Result<()> {
        let _ = (revision, mode);
        Err(crate::pending("merge"))
    }

    /// Rebases the current branch onto `onto`.
    pub fn rebase(&self, onto: &str) -> Result<()> {
        let _ = (onto,);
        Err(crate::pending("rebase"))
    }

    /// Runs an interactive rebase from steps without opening an editor. `base` itself is not rewritten.
    pub fn rebase_interactive(&self, base: &str, steps: &[RebaseStep]) -> Result<()> {
        let _ = (base, steps);
        Err(crate::pending("rebase_interactive"))
    }

    /// Cherry-picks commits, oldest to newest.
    pub fn cherry_pick(&self, commits: &[String]) -> Result<()> {
        let _ = (commits,);
        Err(crate::pending("cherry_pick"))
    }

    /// Reverts commits; merge commits are reverted against their first parent.
    pub fn revert(&self, commits: &[String]) -> Result<()> {
        let _ = (commits,);
        Err(crate::pending("revert"))
    }

    /// Continues the ongoing operation without opening an editor.
    pub fn continue_ongoing(&self) -> Result<()> {
        Err(crate::pending("continue_ongoing"))
    }

    /// Skips the current commit (rebase, cherry-pick).
    pub fn skip_ongoing(&self) -> Result<()> {
        Err(crate::pending("skip_ongoing"))
    }

    /// Aborts the ongoing operation.
    pub fn abort_ongoing(&self) -> Result<()> {
        Err(crate::pending("abort_ongoing"))
    }
}
