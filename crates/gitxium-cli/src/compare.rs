//! Comparing two places, and bringing one file back from one of them.

use gitxium_core::{
    GitError, Repository, Result,
    compare::{CompareMode, CompareSide},
    impact::Change,
    model::DiffOptions,
};
use serde_json::{Value, json};

use crate::{
    ops::{Operation, check_path},
    page::LIST_LIMIT,
    query,
};

/// Everything both entry points let one choose.
#[derive(Debug, Default)]
pub struct Request {
    pub from: String,
    pub to: To,
    /// Only what `to` changed since both split, instead of how the contents differ.
    pub since_split: bool,
    /// Which common ancestor counts, when there are several.
    pub base: Option<String>,
    pub paths: Vec<String>,
    /// Patches instead of the list of files.
    pub patch: bool,
    pub cursor: Option<String>,
    /// Lines per page of patches.
    pub max_lines: Option<usize>,
}

#[derive(Debug, Clone, Default)]
pub enum To {
    Revision(String),
    Index,
    #[default]
    Worktree,
}

pub fn view(repo: &Repository, request: &Request) -> Result<Value> {
    let revision = |name: &str| -> Result<CompareSide> {
        gitxium_core::repo::check_revision(name)?;
        Ok(CompareSide::Revision {
            name: name.to_owned(),
        })
    };
    let from = revision(&request.from)?;
    let to = match &request.to {
        To::Revision(name) => revision(name)?,
        To::Index => CompareSide::Index,
        To::Worktree => CompareSide::Worktree,
    };
    if let Some(base) = &request.base {
        gitxium_core::repo::check_revision(base)?;
        if !request.since_split {
            return Err(GitError::invalid(
                "a base only matters for changes since the split",
            ));
        }
    }
    let mode = if request.since_split {
        CompareMode::SinceBase
    } else {
        CompareMode::Contents
    };
    let found = repo.compare(&from, &to, mode, request.base.as_deref())?;
    let mut data = json!({
        "from": found.from,
        "to": found.to,
        "commits_only_in_from": found.only_from,
        "commits_only_in_to": found.only_to,
        "common_ancestors": found.bases,
        "base": found.base,
        "shallow": found.shallow,
        "untracked_not_compared": found.untracked,
    });
    let Some(source) = &found.source else {
        data["note"] = json!(if found.bases.is_empty() {
            "The two have no common ancestor, so there is no split to compare from. Compare the contents instead."
        } else {
            "There are several common ancestors. Name one of them as the base."
        });
        return Ok(data);
    };
    let page = if request.patch {
        serde_json::to_value(query::diff_page(
            repo,
            source,
            &request.paths,
            DiffOptions::default(),
            request.cursor.as_deref(),
            request
                .max_lines
                .unwrap_or(query::PAGE_LINES)
                .clamp(1, query::PAGE_LINES_MAX),
            query::PAGE_BYTES,
        )?)
        .map_err(|error| GitError::invalid(error.to_string()))?
    } else {
        query::stat_page(
            repo,
            source,
            &request.paths,
            request.cursor.as_deref(),
            LIST_LIMIT,
        )?
    };
    for (name, value) in page.as_object().into_iter().flatten() {
        data[name] = value.clone();
    }
    Ok(data)
}

/// Brings back one file as it was in a version, pinned to the commit the name stands for now.
pub fn restore(repo: &Repository, revision: &str, path: &str, staged: bool) -> Result<Operation> {
    gitxium_core::repo::check_revision(revision)?;
    check_path(path)?;
    let revision = repo.resolve(revision)?;
    let path = path.to_owned();
    let change = if staged {
        Change::StageFile { revision, path }
    } else {
        Change::RestoreFile { revision, path }
    };
    Ok(Operation::RestoreFile { change })
}
