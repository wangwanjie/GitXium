//! What was done in one worktree, step by step, as far as the snapshots prove it.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::{HAND_OVER, REPLY, inspect::load, nul_split, read};
use crate::{
    error::{GitError, Result},
    model::{Actor, JournalEntry, Oid},
    repo::Repository,
};

/// Latest operations examined. Each one costs reading up to two snapshots.
const EXAMINED: usize = 200;
/// File names kept per step; the count is always complete.
const NAMED: usize = 50;

/// Files that differ between two snapshots of the folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Changed {
    pub count: usize,
    /// The first few names.
    pub paths: Vec<String>,
}

/// One recorded operation, with what happened around it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Step {
    #[serde(flatten)]
    pub entry: JournalEntry,
    /// False when it was interrupted; what it did until then is not known.
    pub finished: bool,
    /// The commit checked out before it.
    pub head_before: Option<Oid>,
    /// Commits this operation itself made, newest first. Commits it only brought in are not listed.
    pub commits: Vec<Oid>,
    /// Files it changed on disk.
    pub files: Changed,
    /// Files something other than GitXium changed since the operation before. Nobody recorded who did.
    pub outside: Changed,
}

/// Oldest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Steps {
    pub steps: Vec<Step>,
    /// Older operations exist that were not examined.
    pub truncated: bool,
}

/// The part of a snapshot that is compared.
#[derive(Debug, Clone, Default, Deserialize)]
struct Seen {
    head: String,
    refs: HashMap<String, String>,
    /// The files on disk as a tree.
    worktree: Option<Oid>,
}

impl Seen {
    fn branch(&self) -> Option<&str> {
        self.head.strip_prefix("ref: refs/heads/")
    }

    fn commit(&self) -> Option<Oid> {
        match self.head.strip_prefix("ref: ") {
            Some(name) => self.refs.get(name).cloned(),
            None => Some(self.head.clone()).filter(|head| !head.is_empty()),
        }
    }
}

/// What is on record about a worktree as a whole.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Activity {
    /// An agent did something there.
    pub agent: bool,
    /// When the latest operation started.
    pub last: i64,
}

/// The activity in every worktree, by its key.
pub(crate) fn activity(repo: &Repository) -> Result<HashMap<String, Activity>> {
    let mut found: HashMap<String, Activity> = HashMap::new();
    for record in read(repo)? {
        // Answers are written from another folder than the one they are about
        if is_note(&record.entry.action) {
            continue;
        }
        let activity = found.entry(record.worktree).or_default();
        activity.agent |= record.entry.actor == Actor::Agent;
        activity.last = activity.last.max(record.entry.time);
    }
    Ok(found)
}

fn is_note(action: &str) -> bool {
    matches!(action, HAND_OVER | REPLY)
}

impl Repository {
    /// Operations in the worktree with this key while `branch` was checked out, or HEAD was detached for `None`.
    pub(crate) fn steps_of(&self, key: &str, branch: Option<&str>) -> Result<Steps> {
        let mut records = read(self)?;
        records.retain(|record| record.worktree == key && !is_note(&record.entry.action));
        let skipped = records.len().saturating_sub(EXAMINED);
        let records = &records[skipped..];
        let snapshots: Vec<&Oid> = records
            .iter()
            .flat_map(|record| [&record.before].into_iter().chain(&record.after))
            .collect();
        let seen: HashMap<Oid, Seen> = load(self, &snapshots)?;
        let unknown = Seen::default();
        let mut steps = vec![];
        let mut pairs = vec![];
        let mut last: Option<Oid> = None;
        for record in records {
            let before = seen.get(&record.before).unwrap_or(&unknown);
            let after = record.after.as_ref().and_then(|after| seen.get(after));
            let previous = std::mem::replace(&mut last, after.and_then(|after| after.worktree.clone()));
            let there = [Some(before), after]
                .into_iter()
                .flatten()
                .any(|seen| !seen.head.is_empty() && seen.branch() == branch);
            if !there {
                continue;
            }
            // Only differences are looked up; most steps leave the files alone
            let mut pair = |from: Option<Oid>, to: Option<Oid>| match (from, to) {
                (Some(from), Some(to)) if from != to => {
                    pairs.push((from, to));
                    Some(pairs.len() - 1)
                }
                _ => None,
            };
            let outside = pair(previous, before.worktree.clone());
            let inside = pair(
                before.worktree.clone(),
                after.and_then(|after| after.worktree.clone()),
            );
            steps.push((
                Step {
                    entry: record.entry.clone(),
                    finished: record.finished,
                    head_before: before.commit(),
                    commits: self.made_by(
                        &record.entry.action,
                        before.commit(),
                        after.and_then(Seen::commit),
                    )?,
                    files: Changed::default(),
                    outside: Changed::default(),
                },
                inside,
                outside,
            ));
        }
        let changes = self.compare_trees(&pairs)?;
        let changed = |ix: Option<usize>| ix.and_then(|ix| changes.get(ix).cloned()).unwrap_or_default();
        Ok(Steps {
            steps: steps
                .into_iter()
                .map(|(step, inside, outside)| Step {
                    files: changed(inside),
                    outside: changed(outside),
                    ..step
                })
                .collect(),
            truncated: skipped > 0,
        })
    }

    /// The commits an operation created. A merge may only have moved the branch to existing commits, and so may the
    /// end of a rebase, so nothing is claimed for those.
    fn made_by(&self, action: &str, before: Option<Oid>, after: Option<Oid>) -> Result<Vec<Oid>> {
        let Some(after) = after.filter(|after| Some(after) != before.as_ref()) else {
            return Ok(vec![]);
        };
        match (action, before) {
            ("commit" | "commit.amend", _) => Ok(vec![after]),
            ("cherry_pick" | "revert", Some(before)) => Ok(self
                .git()
                .args(["rev-list", "--first-parent", &after, &format!("^{before}")])
                .run()?
                .text()
                .lines()
                .map(str::to_owned)
                .collect()),
            _ => Ok(vec![]),
        }
    }

    /// Names of the files that differ within each pair of trees, in one run of git.
    fn compare_trees(&self, pairs: &[(Oid, Oid)]) -> Result<Vec<Changed>> {
        if pairs.is_empty() {
            return Ok(vec![]);
        }
        let headers: Vec<String> = pairs.iter().map(|(from, to)| format!("{from} {to}\n")).collect();
        let output = self
            .git()
            .args(["diff-tree", "--stdin", "-r", "-z", "--name-only", "--no-renames"])
            .stdin(headers.concat())
            .run()?
            .stdout;
        let mut rest = &output[..];
        let mut found = vec![];
        for (ix, header) in headers.iter().enumerate() {
            rest = rest
                .strip_prefix(header.as_bytes())
                .ok_or_else(|| GitError::invalid("unexpected diff-tree output"))?;
            // Every name ends with NUL, and the header of the next pair follows directly
            let next = headers.get(ix + 1).map(String::as_bytes);
            let mut end = 0;
            while end < rest.len() && next.is_none_or(|next| !rest[end..].starts_with(next)) {
                let name = rest[end..].iter().position(|byte| *byte == 0);
                end = name.map_or(rest.len(), |length| end + length + 1);
            }
            let (names, tail) = rest.split_at(end);
            let mut changed = Changed::default();
            for name in nul_split(names) {
                changed.count += 1;
                if changed.paths.len() < NAMED {
                    changed.paths.push(name.text());
                }
            }
            found.push(changed);
            rest = tail;
        }
        Ok(found)
    }
}
