//! Describes what going back would do, without doing it.
//!
//! The same plan that undo and restore carry out is only read here, so the description cannot promise something else.

use std::{fs, path::PathBuf};

use super::{
    Record,
    apply::{Entry, Mode, Plan, WorktreePlan, tree_delta},
    is_local, is_sent,
    raw::Raw,
    state::State,
    worktree_key,
};
use crate::{error::Result, model::JournalEntry, repo::Repository};

/// What would change, as `from` and `to` of every item.
#[derive(Debug)]
pub(crate) struct Outline {
    pub entry: JournalEntry,
    pub files: Vec<(Raw, Option<Entry>, Option<Entry>)>,
    /// Staged entries that change.
    pub staged: usize,
    /// Local branches and tags by full name.
    pub refs: Vec<(String, Option<String>, Option<String>)>,
    /// The current branch as `ref: <name>`, or the commit when detached.
    pub head: Option<(String, String)>,
    /// Branches left alone, because another worktree has them checked out.
    pub kept: Vec<String>,
    /// Linked worktrees that come back or go away.
    pub returned: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    /// Operations whose effect is taken back, newest first.
    pub reverts: Vec<JournalEntry>,
    /// Where the remote branches were when the operation ended.
    pub remotes_then: Vec<String>,
    /// Stashes, settings or an unfinished operation change as well.
    pub other: bool,
    /// A push or a deletion on a remote happened since.
    pub sent_since: bool,
    pub digest: String,
}

fn text(entry: Option<&Entry>) -> String {
    entry.map_or_else(String::new, |(mode, oid)| format!("{mode} {oid}"))
}

/// Identifies what the plan does. Edits it leaves alone do not matter, so they do not void a preview.
pub(super) fn digest(repo: &Repository, record: &Record, plan: &Plan) -> Result<String> {
    let mut lines = format!("{}\n", record.entry.id);
    if let Some(WorktreePlan { from, to }) = &plan.worktree {
        for (path, (old, new)) in tree_delta(repo, from, to)? {
            lines.push_str(&format!(
                "file {path:?} {} -> {}\n",
                text(old.as_ref()),
                text(new.as_ref())
            ));
        }
    }
    lines.push_str(&format!("index {:?}\n", plan.index));
    for (name, value) in &plan.refs {
        let from = plan.current_refs.get(name);
        lines.push_str(&format!("ref {name} {from:?} -> {value:?}\n"));
    }
    lines.push_str(&format!("head {:?}\nlinked {:?}\n", plan.head, plan.linked));
    lines.push_str(&plan.other_changes());
    fingerprint(repo, lines)
}

/// Hashes a description with git, which saves a dependency on a hash library.
pub(crate) fn fingerprint(repo: &Repository, text: String) -> Result<String> {
    Ok(repo
        .git()
        .args(["hash-object", "--stdin"])
        .stdin(text.into_bytes())
        .run()?
        .line())
}

pub(super) fn describe(
    repo: &Repository,
    records: &[Record],
    record: &Record,
    current: &State,
    plan: &Plan,
    mode: Mode,
) -> Result<Outline> {
    let key = worktree_key(repo)?;
    let since: Vec<&JournalEntry> = records
        .iter()
        .skip_while(|other| other.entry.id != record.entry.id)
        .filter(|other| other.worktree == key || !is_local(&other.entry))
        .map(|other| &other.entry)
        .collect();
    let reverts = match mode {
        Mode::Undo => vec![record.entry.clone()],
        Mode::Restore => since
            .iter()
            .rev()
            .filter(|entry| is_local(entry) && entry.undone_by.is_none() && entry.action != "undo")
            .map(|entry| (*entry).clone())
            .collect(),
    };
    let remotes_then = match (mode, &record.after) {
        (Mode::Undo, Some(after)) => super::state::load(repo, after)?
            .state
            .refs
            .into_iter()
            .filter(|(name, value)| name.starts_with("refs/remotes/") && !value.starts_with("ref: "))
            .map(|(_, value)| value)
            .collect(),
        _ => vec![],
    };
    let files = match &plan.worktree {
        Some(WorktreePlan { from, to }) => tree_delta(repo, from, to)?
            .into_iter()
            .map(|(path, (old, new))| (path, old, new))
            .collect(),
        None => vec![],
    };
    let refs = plan
        .refs
        .iter()
        .filter(|(name, _)| name.starts_with("refs/heads/") || name.starts_with("refs/tags/"))
        .map(|(name, value)| (name.clone(), plan.current_refs.get(name).cloned(), value.clone()))
        .filter(|(_, from, to)| from != to)
        .collect();
    let (mut returned, mut removed) = (vec![], vec![]);
    for (name, value) in &plan.linked {
        let place = match value {
            Some(path) => PathBuf::from(path),
            None => plan
                .current_linked
                .get(name)
                .map_or_else(|| PathBuf::from(name), PathBuf::from),
        };
        if value.is_some() {
            returned.push(place);
        } else {
            removed.push(place);
        }
    }
    Ok(Outline {
        entry: record.entry.clone(),
        files,
        staged: plan.index.len(),
        refs,
        head: plan
            .head
            .clone()
            .filter(|head| *head != current.head)
            .map(|head| (current.head.clone(), head)),
        kept: plan.kept.clone(),
        returned,
        removed,
        reverts,
        remotes_then,
        other: plan.has_other_changes(),
        sent_since: since.iter().any(|entry| is_sent(entry)),
        digest: digest(repo, record, plan)?,
    })
}

/// The size and time of a file, for noticing that it was edited in the meantime.
pub(crate) fn stamp(path: &std::path::Path) -> String {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return "absent".into();
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_nanos());
    format!("{} {modified}", metadata.len())
}
