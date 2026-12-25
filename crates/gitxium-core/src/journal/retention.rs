//! How much the snapshots take up, and removing old ones on request.

use std::collections::HashSet;

use super::{KEPT_WHEN_FULL, LIMIT, Record, forget, read, trash};
use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
    runner::{Cancel, Git},
    storage::{CleaningPlan, SnapshotStorage},
};

fn is_checkpoint(record: &Record) -> bool {
    record.entry.action == "checkpoint"
}

/// The commits GitXium made for an entry.
fn commits(record: &Record) -> impl Iterator<Item = &Oid> {
    [&record.before]
        .into_iter()
        .chain(&record.after)
        .chain(&record.tips)
}

pub(crate) fn usage(repo: &Repository, cancel: &Cancel) -> Result<SnapshotStorage> {
    let records = read(repo)?;
    let checkpoints = records.iter().filter(|record| is_checkpoint(record)).count();
    let all: Vec<&Record> = records.iter().collect();
    let (removed_worktrees, removed_worktrees_size) = trash::usage(repo, cancel);
    Ok(SnapshotStorage {
        operations: records.len() - checkpoints,
        checkpoints,
        limit: LIMIT,
        kept_when_full: KEPT_WHEN_FULL,
        oldest: records.iter().map(|record| record.entry.time).min(),
        size: size(repo, &all, &[], cancel)?,
        removed_worktrees,
        removed_worktrees_size,
        removed_worktrees_limit: trash::KEEP,
    })
}

/// Works out what keeping only the latest `keep` operations would lose. Checkpoints are never part of it.
pub(crate) fn plan(repo: &Repository, keep: usize, cancel: &Cancel) -> Result<CleaningPlan> {
    let records = read(repo)?;
    let mut operations: Vec<&Record> = records.iter().filter(|record| !is_checkpoint(record)).collect();
    operations.truncate(operations.len().saturating_sub(keep));
    let ids: HashSet<&str> = operations.iter().map(|record| record.entry.id.as_str()).collect();
    let kept: Vec<&Record> = records
        .iter()
        .filter(|record| !ids.contains(record.entry.id.as_str()))
        .collect();
    Ok(CleaningPlan {
        keep,
        undoable: operations.iter().filter(|record| record.entry.undoable).count(),
        newest: operations.iter().map(|record| record.entry.time).max(),
        checkpoints: kept.iter().filter(|record| is_checkpoint(record)).count(),
        lost_commits: lost_commits(repo, &operations, &kept, cancel)?,
        size: size(repo, &operations, &kept, cancel)?,
        operations: operations.iter().map(|record| record.entry.id.clone()).collect(),
    })
}

/// Removes the planned entries. The journal lock must be held, which is the case inside `mutate`.
pub(crate) fn clean(repo: &Repository, plan: &CleaningPlan) -> Result<()> {
    let records = read(repo)?;
    let planned: HashSet<&str> = plan.operations.iter().map(String::as_str).collect();
    // Entries the automatic limit removed in the meantime are simply no longer there
    let (gone, kept): (Vec<&Record>, Vec<&Record>) = records
        .iter()
        .partition(|record| planned.contains(record.entry.id.as_str()));
    if gone.iter().any(|record| is_checkpoint(record)) {
        return Err(GitError::invalid("checkpoints are not cleaned"));
    }
    // A branch deleted since the preview may have made an old snapshot the last place that has its commits
    if lost_commits(repo, &gone, &kept, &Cancel::new())? > plan.lost_commits {
        return Err(GitError::stale("the commits only old snapshots still have"));
    }
    let ids = gone.iter().map(|record| record.entry.id.as_str()).collect();
    forget(repo, &records, &ids)
}

/// Lists what only the given snapshots lead to: neither the kept ones, nor any branch, tag, stash or reflog.
fn exclusive(repo: &Repository, gone: &[&Record], kept: &[&Record], cancel: &Cancel) -> Git {
    let mut input = String::new();
    for id in gone.iter().flat_map(|record| commits(record)) {
        input.push_str(&format!("{id}\n"));
    }
    for id in kept.iter().flat_map(|record| commits(record)) {
        input.push_str(&format!("^{id}\n"));
    }
    repo.git()
        .env("GIT_NO_LAZY_FETCH", "1")
        .cancel(cancel)
        .args(["rev-list", "--ignore-missing", "--stdin", "--not"])
        .args(["--exclude=refs/gitxium/*", "--all", "--reflog"])
        .stdin(input)
}

/// Commits of the user, rather than snapshots, that nothing else leads to.
fn lost_commits(repo: &Repository, gone: &[&Record], kept: &[&Record], cancel: &Cancel) -> Result<usize> {
    if gone.is_empty() {
        return Ok(0);
    }
    let snapshots: HashSet<&str> = gone
        .iter()
        .flat_map(|record| commits(record))
        .map(String::as_str)
        .collect();
    let mut count = 0;
    exclusive(repo, gone, kept, cancel).stream(b'\n', |line| {
        if !snapshots.contains(String::from_utf8_lossy(line).as_ref()) {
            count += 1;
        }
        true
    })?;
    Ok(count)
}

/// Bytes on disk, or `None` when they cannot be determined; Git before 2.31 does not count them.
fn size(repo: &Repository, gone: &[&Record], kept: &[&Record], cancel: &Cancel) -> Result<Option<u64>> {
    if gone.is_empty() {
        return Ok(Some(0));
    }
    let counted = exclusive(repo, gone, kept, cancel)
        .args(["--objects", "--disk-usage"])
        .run();
    match counted {
        Ok(output) => Ok(output.line().parse().ok()),
        Err(error) if error.code == ErrorCode::Cancelled => Err(error),
        Err(_) => Ok(None),
    }
}
