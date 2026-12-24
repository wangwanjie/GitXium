//! Read-only views of the journal for the rescue tools. Nothing here writes, not even a worktree key.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, de::DeserializeOwned};

use super::{Record, next_undo, read, state};
use crate::{error::Result, model::Oid, repo::Repository};

/// Operations examined for lost commits. Each one costs reading up to two snapshots.
const EXAMINED: usize = 400;
/// Snapshots held in memory at a time; in a repository with many refs each takes megabytes.
const CHUNK: usize = 50;

/// A commit the journal remembers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Trace {
    pub id: Oid,
    /// The branch it was on, or `HEAD`; the name of the checkpoint for checkpoints.
    pub name: String,
    /// The operation that brought it in or left it behind; `None` when that happened outside GitXium.
    pub action: Option<String>,
    pub time: i64,
    /// The snapshot is still there.
    pub kept: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Traces {
    /// Newest first, one per commit.
    pub operations: Vec<Trace>,
    pub checkpoints: Vec<Trace>,
    /// Older operations exist that were not examined.
    pub truncated: bool,
}

/// The part of a snapshot that names commits.
#[derive(Debug, Clone, Default, Deserialize)]
struct Tips {
    head: String,
    refs: BTreeMap<String, String>,
}

impl Tips {
    /// Branches, and HEAD when it is detached.
    fn named(self) -> (BTreeMap<String, Oid>, Option<Oid>) {
        let branches = self
            .refs
            .into_iter()
            .filter(|(_, id)| !id.starts_with("ref: "))
            .filter_map(|(name, id)| Some((name.strip_prefix("refs/heads/")?.to_owned(), id)))
            .collect();
        let detached = Some(self.head).filter(|head| !head.is_empty() && !head.starts_with("ref: "));
        (branches, detached)
    }

    fn head_commit(&self) -> Option<Oid> {
        match self.head.strip_prefix("ref: ") {
            Some(name) => self.refs.get(name).cloned(),
            None => Some(self.head.clone()).filter(|head| !head.is_empty()),
        }
    }
}

/// Every branch tip and detached HEAD seen in the snapshots, and the commit below each checkpoint.
pub(crate) fn traces(repo: &Repository) -> Result<Traces> {
    let records = read(repo)?;
    let (checkpoints, operations): (Vec<_>, Vec<_>) = records
        .into_iter()
        .partition(|record| record.entry.action == "checkpoint");
    let skipped = operations.len().saturating_sub(EXAMINED);
    let mut found = Traces {
        truncated: skipped > 0,
        ..Traces::default()
    };
    let mut trail = Trail::default();
    for chunk in operations[skipped..].chunks(CHUNK) {
        let snapshots: Vec<&Oid> = chunk
            .iter()
            .flat_map(|record| [&record.before].into_iter().chain(&record.after))
            .collect();
        let tips: HashMap<Oid, Tips> = load(repo, &snapshots)?;
        for record in chunk {
            if let Some(before) = tips.get(&record.before) {
                // Whatever differs from the last known state was changed by another program
                trail.follow(record, before.clone(), None);
            }
            if let Some(after) = record.after.as_ref().and_then(|after| tips.get(after)) {
                trail.follow(record, after.clone(), Some(&record.entry.action));
            }
        }
    }
    found.operations = trail.found.into_values().collect();
    found
        .operations
        .sort_by(|a, b| (b.time, &b.id).cmp(&(a.time, &a.id)));
    for chunk in checkpoints.rchunks(CHUNK) {
        let snapshots: Vec<&Oid> = chunk.iter().map(|record| &record.before).collect();
        let tips: HashMap<Oid, Tips> = load(repo, &snapshots)?;
        for record in chunk.iter().rev() {
            let commit = match tips.get(&record.before) {
                Some(tips) => match tips.head_commit() {
                    Some(commit) => Some(commit),
                    // Taken before the first commit: there is nothing a branch could point to
                    None => continue,
                },
                None => None,
            };
            found.checkpoints.push(Trace {
                kept: commit.is_some(),
                id: commit.unwrap_or_else(|| record.before.clone()),
                name: record.entry.target.clone(),
                action: None,
                time: record.entry.time,
            });
        }
    }
    Ok(found)
}

/// The action undo would take back in this worktree.
pub(crate) fn next_undo_action(repo: &Repository) -> Result<Option<String>> {
    let key = if repo.git_dir() == repo.common_dir() {
        "main".to_owned()
    } else {
        // No key yet means that nothing was ever recorded there
        match std::fs::read_to_string(repo.git_dir().join("gitxium").join("key")) {
            Ok(key) => key,
            Err(_) => return Ok(None),
        }
    };
    let records = read(repo)?;
    let own = records.iter().rev().filter(|record| record.worktree == key);
    Ok(next_undo(own.map(|record| &record.entry)).map(|entry| entry.action.clone()))
}

/// Follows the tips from snapshot to snapshot, remembering the latest event for each commit.
#[derive(Default)]
struct Trail {
    branches: BTreeMap<String, Oid>,
    /// Detached HEADs by worktree; branches are shared between them.
    heads: HashMap<String, Oid>,
    found: HashMap<Oid, Trace>,
}

impl Trail {
    fn follow(&mut self, record: &Record, tips: Tips, action: Option<&str>) {
        let (branches, head) = tips.named();
        let names: BTreeSet<&String> = self.branches.keys().chain(branches.keys()).collect();
        let mut events = vec![];
        for name in names {
            let (old, new) = (self.branches.get(name), branches.get(name));
            if old != new {
                // The new tip goes last: when one commit is both, where it is now matters more
                events.extend(old.into_iter().chain(new).map(|id| (id.clone(), name.clone())));
            }
        }
        let old_head = self.heads.get(&record.worktree);
        if old_head != head.as_ref() {
            events.extend(
                old_head
                    .into_iter()
                    .chain(&head)
                    .map(|id| (id.clone(), "HEAD".to_owned())),
            );
        }
        for (id, name) in events {
            self.found.insert(
                id.clone(),
                Trace {
                    id,
                    name,
                    action: action.map(str::to_owned),
                    time: record.entry.time,
                    kept: true,
                },
            );
        }
        self.branches = branches;
        match head {
            Some(head) => self.heads.insert(record.worktree.clone(), head),
            None => self.heads.remove(&record.worktree),
        };
    }
}

/// Reads the states of several snapshots at once; missing and damaged ones are left out.
pub(super) fn load<T: DeserializeOwned + Clone>(
    repo: &Repository,
    snapshots: &[&Oid],
) -> Result<HashMap<Oid, T>> {
    let input: String = snapshots.iter().map(|id| format!("{id}:state\n")).collect();
    let output = repo
        .git()
        .args(["cat-file", "--batch-check=%(objectname)"])
        .stdin(input)
        .run()?
        .text();
    // Answers come in the order of the questions
    let blobs: Vec<(Oid, Oid)> = snapshots
        .iter()
        .zip(output.lines())
        .filter(|(_, line)| line.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(|(snapshot, line)| ((*snapshot).clone(), line.to_owned()))
        .collect();
    let ids: Vec<Oid> = blobs
        .iter()
        .map(|(_, blob)| blob.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let states: HashMap<Oid, T> = state::read_objects(repo, &ids)?
        .into_iter()
        .filter_map(|(id, content)| Some((id, serde_json::from_slice(&content.0).ok()?)))
        .collect();
    Ok(blobs
        .into_iter()
        .filter_map(|(snapshot, blob)| Some((snapshot, states.get(&blob)?.clone())))
        .collect())
}
