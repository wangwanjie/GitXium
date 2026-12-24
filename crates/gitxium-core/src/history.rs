//! Commit history: streaming load, compact storage and in-memory search.

use crate::{
    error::Result,
    model::{CommitDetail, DiffSource},
    repo::Repository,
    runner::Cancel,
};

/// History query.
#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    /// Starting points; when empty, all branches, tags and HEAD, excluding internal snapshot refs.
    pub revisions: Vec<String>,
    /// Only history touching this path; follows renames for a single file.
    pub path: Option<String>,
    pub first_parent: bool,
    pub limit: Option<usize>,
}

/// One history row. Designed for millions of commits; bodies are read on demand through `commit_detail`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Commit {
    pub id: crate::model::Oid,
    pub parents: Vec<crate::model::Oid>,
    pub author: std::sync::Arc<str>,
    pub email: std::sync::Arc<str>,
    pub time: i64,
    pub subject: String,
}

impl Repository {
    /// Calls back in topological order: a fast first batch of about 200 commits, then about 5000 each. Stops when it returns `false`.
    pub fn history(
        &self,
        query: &HistoryQuery,
        cancel: &Cancel,
        on_batch: &mut dyn FnMut(Vec<Commit>) -> bool,
    ) -> Result<()> {
        let _ = (query, cancel, on_batch);
        Err(crate::pending("history"))
    }

    /// Full commit information and its files, relative to the first parent.
    pub fn commit_detail(&self, revision: &str) -> Result<CommitDetail> {
        let _ = (revision,);
        Err(crate::pending("commit_detail"))
    }

    /// Searches changed content (`git log -S`), reporting commit IDs newest first.
    pub fn search_content(
        &self,
        text: &str,
        cancel: &Cancel,
        on_hit: &mut dyn FnMut(String) -> bool,
    ) -> Result<()> {
        let _ = (text, cancel, on_hit);
        Err(crate::pending("search_content"))
    }

    /// Reads a file: `Staged` from the index, `Worktree` and `Unstaged` from disk, `Commit` from that commit, `Range` from `to`.
    pub fn read_file(&self, source: &DiffSource, path: &str) -> Result<Vec<u8>> {
        let _ = (source, path);
        Err(crate::pending("read_file"))
    }
}
