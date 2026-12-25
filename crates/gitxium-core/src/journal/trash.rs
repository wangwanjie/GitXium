//! Removed worktrees are moved aside instead of deleted, so even their ignored files can come back.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use crate::{
    error::{ErrorCode, GitError, Result},
    repo::Repository,
    runner::Cancel,
};

/// Worktrees can be huge (build output), so only a few are kept. Records without files do not count.
pub(super) const KEEP: usize = 3;

fn root(repo: &Repository) -> PathBuf {
    repo.common_dir().join("gitxium").join("trash")
}

/// Trashed copies as `(sequence, name, path)`, oldest first.
fn list(repo: &Repository) -> Vec<(u64, String, PathBuf)> {
    let mut found: Vec<_> = fs::read_dir(root(repo))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file_name = entry.file_name().to_string_lossy().into_owned();
            let (sequence, name) = file_name.split_once('-')?;
            Some((sequence.parse().ok()?, name.to_owned(), entry.path()))
        })
        .collect();
    found.sort();
    found
}

/// Whether the slot has files, rather than only the record of a worktree whose folder was gone already.
fn has_files(slot: &Path) -> bool {
    slot.join("tree").symlink_metadata().is_ok()
}

pub(super) fn is_empty(repo: &Repository) -> bool {
    list(repo).is_empty()
}

/// Number of the removed worktrees whose files are still kept, and the size of everything in here.
pub(super) fn usage(repo: &Repository, cancel: &Cancel) -> (usize, u64) {
    fn size(path: &Path, cancel: &Cancel) -> u64 {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return 0;
        };
        if !metadata.is_dir() || cancel.is_cancelled() {
            return metadata.len();
        }
        let entries = fs::read_dir(path).into_iter().flatten().flatten();
        entries.map(|entry| size(&entry.path(), cancel)).sum()
    }
    let all = list(repo);
    let total = all.iter().map(|(_, _, slot)| size(slot, cancel)).sum();
    (all.iter().filter(|(_, _, slot)| has_files(slot)).count(), total)
}

pub(super) fn has(repo: &Repository, name: &str) -> bool {
    list(repo).iter().any(|(_, trashed, _)| trashed == name)
}

/// Moves a linked worktree and its administrative files into the trash.
pub(super) fn put(repo: &Repository, name: &str, path: &Path) -> Result<()> {
    let slot = root(repo).join(format!("{:016}-{name}", super::now().as_micros()));
    fs::create_dir_all(&slot)?;
    let admin = repo.common_dir().join("worktrees").join(name);
    if path.exists()
        && let Err(error) = fs::rename(path, slot.join("tree"))
    {
        let _ = fs::remove_dir(&slot);
        return Err(error.into());
    }
    if let Err(error) = fs::rename(&admin, slot.join("admin")) {
        let _ = fs::rename(slot.join("tree"), path);
        let _ = fs::remove_dir(&slot);
        return Err(error.into());
    }
    Ok(())
}

/// Moves the most recent copy back to where it was.
pub(super) fn take(repo: &Repository, name: &str, path: &Path) -> Result<()> {
    let slot = list(repo)
        .into_iter()
        .rfind(|(_, trashed, _)| trashed == name)
        .map(|(_, _, slot)| slot)
        .ok_or_else(|| {
            GitError::new(
                ErrorCode::NotFound,
                format!("worktree {name} is no longer available"),
            )
        })?;
    let admin = repo.common_dir().join("worktrees").join(name);
    if let Some(parent) = admin.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if slot.join("tree").exists() {
        fs::rename(slot.join("tree"), path)?;
    }
    fs::rename(slot.join("admin"), admin)?;
    fs::remove_dir(slot)?;
    Ok(())
}

/// Deletes all but the newest few. `fresh` names what the current operation has just put here: without it, that
/// operation could not be undone.
pub(super) fn sweep(repo: &Repository, fresh: &HashSet<&str>) {
    let slots = list(repo);
    let newest: HashMap<&str, &Path> = slots
        .iter()
        .map(|(_, name, slot)| (name.as_str(), slot.as_path()))
        .collect();
    let trees: Vec<_> = slots.iter().filter(|(_, _, slot)| has_files(slot)).collect();
    for (_, name, slot) in trees.iter().take(trees.len().saturating_sub(KEEP)) {
        let is_fresh = fresh.contains(name.as_str()) && newest.get(name.as_str()) == Some(&slot.as_path());
        if !is_fresh {
            let _ = fs::remove_dir_all(slot);
        }
    }
}

/// Deletes records without files from before the oldest entry of the journal, since no undo leads there any more.
pub(super) fn forget_records(repo: &Repository, oldest: u64) {
    for (sequence, _, slot) in list(repo) {
        if sequence < oldest && !has_files(&slot) {
            let _ = fs::remove_dir_all(slot);
        }
    }
}
