//! What the snapshots for undo take up, and removing old ones after showing what that costs.

use serde::Serialize;

use crate::{error::Result, journal, repo::Repository, runner::Cancel};

/// The snapshots of all worktrees of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SnapshotStorage {
    /// Recorded operations, each with the state before and after it.
    pub operations: usize,
    pub checkpoints: usize,
    /// From this many entries on, the oldest operations are removed automatically. Checkpoints never are.
    pub limit: usize,
    /// How many of the latest entries that leaves.
    pub kept_when_full: usize,
    /// Time of the oldest entry.
    pub oldest: Option<i64>,
    /// Estimated bytes that only the snapshots need; `None` when Git cannot tell.
    pub size: Option<u64>,
    /// Folders of removed worktrees that undo could bring back.
    pub removed_worktrees: usize,
    pub removed_worktrees_size: u64,
    pub removed_worktrees_limit: usize,
}

/// What cleaning would remove, and what is lost with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CleaningPlan {
    /// The number of latest operations that stay.
    pub keep: usize,
    /// IDs of the operations to forget, oldest first.
    pub operations: Vec<String>,
    /// How many of them could still have been undone or restored.
    pub undoable: usize,
    /// Time of the latest one: there is no way back to that time or before, except through checkpoints.
    pub newest: Option<i64>,
    /// Checkpoints, which all stay.
    pub checkpoints: usize,
    /// Commits only these snapshots still lead to.
    pub lost_commits: usize,
    /// Estimated bytes Git can free later; `None` when it cannot tell.
    pub size: Option<u64>,
}

impl Repository {
    /// Reads how much the snapshots take up. In a large repository this takes a while.
    pub fn snapshot_storage(&self, cancel: &Cancel) -> Result<SnapshotStorage> {
        journal::usage(self, cancel)
    }

    /// Works out what remains and what is lost when only the latest `keep` operations stay. Reads only.
    pub fn inspect_cleaning(&self, keep: usize, cancel: &Cancel) -> Result<CleaningPlan> {
        journal::plan_cleaning(self, keep, cancel)
    }

    /// Forgets the planned operations. Only the references to their content are removed: Git keeps the content itself
    /// until its own cleanup, so this is no way to destroy something confidential.
    pub fn clean_snapshots(&self, plan: &CleaningPlan) -> Result<()> {
        self.mutate("snapshots.clean", &plan.operations.len().to_string(), |_| {
            journal::clean(self, plan)
        })
    }
}

#[cfg(test)]
mod tests;
