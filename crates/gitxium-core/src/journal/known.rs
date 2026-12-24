//! What the latest snapshot of a worktree was made from, so that the next one works out only what changed since.
//!
//! Nothing here is trusted because of its age. Every part is used only while the content it was derived from is found
//! again, compared as a whole and never by time: the refs with their values, the index with its checksum. The objects
//! it names exist as long as the snapshot does, whose ref is looked up first.

use std::{fs, path::PathBuf};

use serde::{Deserialize, Serialize};

use super::{
    REFS,
    files::{self, IndexKey},
    state::{IndexState, Refs, State},
};
use crate::{model::Oid, repo::Repository};

/// Raised whenever the meaning of a field changes, so that another version of GitXium starts over.
const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Known {
    version: u32,
    /// The ref of the snapshot, and the snapshot.
    name: String,
    commit: Oid,
    config: String,
    refs: Refs,
    /// The user's index and what a snapshot says about it.
    index: Option<(IndexKey, IndexState)>,
    /// The shadow index and its tree.
    shadow: Option<(IndexKey, Oid)>,
}

/// Lies next to the shadow, because it is about one worktree. Only used while the journal lock is held.
fn file(repo: &Repository) -> PathBuf {
    repo.git_dir().join("gitxium").join("known.json")
}

impl Known {
    pub fn load(repo: &Repository) -> Option<Self> {
        let known: Self = serde_json::from_slice(&fs::read(file(repo)).ok()?).ok()?;
        (known.version == VERSION).then_some(known)
    }

    /// Remembers what belongs to the snapshot `commit` with this ID. Failing to is harmless: whatever is left behind
    /// has to prove itself again.
    pub fn store(
        repo: &Repository,
        id: &str,
        commit: &Oid,
        state: &State,
        refs: Refs,
        keys: (Option<IndexKey>, Option<IndexKey>),
    ) {
        let known = Self {
            version: VERSION,
            name: format!("{REFS}/{id}"),
            commit: commit.clone(),
            config: state.config.clone(),
            refs,
            index: keys.0.zip(state.index.clone()),
            shadow: keys.1.zip(state.worktree.clone()),
        };
        let path = file(repo);
        let draft = path.with_extension("new");
        let written = serde_json::to_vec(&known).is_ok_and(|data| {
            path.parent().is_some_and(|dir| fs::create_dir_all(dir).is_ok())
                && fs::write(&draft, data).is_ok()
        });
        if written {
            let _ = fs::rename(draft, path);
        }
    }

    /// Makes the next snapshot start from scratch. The shadow index goes as well: `git write-tree` answers from its
    /// cache without noticing that the tree was collected.
    pub fn forget(repo: &Repository) {
        let _ = fs::remove_file(file(repo));
        let _ = fs::remove_file(repo.git_dir().join("gitxium").join("shadow").join("index"));
    }

    pub fn anchor(&self) -> (&str, &Oid) {
        (&self.name, &self.commit)
    }

    /// Whether the snapshot still exists; `None` when only git can tell.
    pub fn is_alive(&self, repo: &Repository) -> Option<bool> {
        if files::uses_reftable(repo) {
            return None;
        }
        Some(files::read_ref(repo, &self.name).as_ref() == Some(&self.commit))
    }

    /// The refs, if every one of them and every stash is still the same.
    pub fn same_refs(&self, repo: &Repository, config: &str) -> Option<Refs> {
        // The settings decide how refs are stored
        if self.config != config {
            return None;
        }
        let mut now = files::read_refs(repo)?;
        let stashes = match now.remove("refs/stash") {
            Some(_) => files::read_stashes(repo)?,
            None => vec![],
        };
        (now == self.refs.map && stashes == self.refs.stashes).then(|| self.refs.clone())
    }

    /// The content of an annotated tag; an object never changes, and the next snapshot saves this text again.
    pub fn tag(&self, id: &str) -> Option<&super::Raw> {
        self.refs.tags.get(id)
    }

    pub fn index(&self, key: Option<&IndexKey>) -> Option<IndexState> {
        let (known, state) = self.index.as_ref()?;
        (Some(known) == key).then(|| state.clone())
    }

    pub fn shadow_tree(&self, key: Option<&IndexKey>) -> Option<Oid> {
        let (known, tree) = self.shadow.as_ref()?;
        (Some(known) == key).then(|| tree.clone())
    }
}
