//! Reading conflicted files in bounded pieces, and resolving them without losing what was not read.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    conflict::{Resolution, lock_file},
    model::{ConflictFile, ConflictPart},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::page::{self, Key};

/// Lines kept at each end of a long unchanged passage in the overview.
const CONTEXT_LINES: usize = 20;
const PARTS_NOTE: &str = "Parts of this file are not shown. Resolve with `choices`, \
or read it with `full: true` to the last page before sending `content`.";

/// What to keep of one conflicting hunk.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, rmcp::schemars::JsonSchema, clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum Take {
    Ours,
    Theirs,
    /// The common ancestor, which undoes both changes.
    Base,
    /// Ours followed by theirs.
    Both,
}

/// A way to resolve, as a caller names it.
#[derive(Debug)]
pub enum Request {
    Ours,
    Theirs,
    Delete,
    Content(String),
    Choices(Vec<Take>),
}

/// A resolution and the version it must still find.
#[derive(Debug)]
pub struct Plan {
    pub resolution: Resolution,
    pub expected: Option<String>,
}

impl Plan {
    fn unchecked(resolution: Resolution) -> Self {
        Self {
            resolution,
            expected: None,
        }
    }
}

/// Given out once the whole text has been delivered. It cannot be derived from the other form, so
/// holding it shows that the last page was reached.
pub fn complete_version(version: &str) -> String {
    format!("{version}-{:016x}", page::hash((version, "complete")))
}

fn shorten(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    (lines.len() > CONTEXT_LINES * 2).then(|| {
        format!(
            "{}… [{} unchanged lines]\n{}",
            lines[..CONTEXT_LINES].concat(),
            lines.len() - CONTEXT_LINES * 2,
            lines[lines.len() - CONTEXT_LINES..].concat()
        )
    })
}

struct Overview {
    parts: Vec<Value>,
    omitted: usize,
    shortened: usize,
}

/// The parts that fit in `budget` bytes, with long unchanged passages shortened.
fn overview(conflict: &ConflictFile, mut budget: usize) -> Result<Overview> {
    let mut overview = Overview {
        parts: Vec::new(),
        omitted: 0,
        shortened: 0,
    };
    let mut hunk = 0usize;
    for part in &conflict.parts {
        let mut part = part.clone();
        let (size, number) = match &mut part {
            ConflictPart::Common { text } => {
                if let Some(short) = shorten(text) {
                    *text = short;
                    overview.shortened += 1;
                }
                (text.len(), None)
            }
            ConflictPart::Conflict { ours, base, theirs } => {
                hunk += 1;
                let size = ours.len() + theirs.len() + base.as_ref().map_or(0, String::len);
                (size, Some(hunk - 1))
            }
        };
        if size > budget {
            budget = 0;
            overview.omitted += 1;
            continue;
        }
        budget -= size;
        let mut value = serde_json::to_value(&part).map_err(io)?;
        if let Some(number) = number {
            value["hunk"] = json!(number);
        }
        overview.parts.push(value);
    }
    Ok(overview)
}

fn io(error: serde_json::Error) -> GitError {
    GitError::new(ErrorCode::Io, error.to_string())
}

fn hunks(conflict: &ConflictFile) -> usize {
    conflict
        .parts
        .iter()
        .filter(|part| matches!(part, ConflictPart::Conflict { .. }))
        .count()
}

fn header(conflict: &ConflictFile) -> Value {
    json!({
        "path": conflict.path,
        "binary": conflict.binary,
        "ours_label": conflict.ours_label,
        "theirs_label": conflict.theirs_label,
        "ours_deleted": conflict.ours_deleted,
        "theirs_deleted": conflict.theirs_deleted,
        "hunks": hunks(conflict),
    })
}

/// The first look at a conflict: every part within the budget.
pub fn view(repo: &Repository, path: &str, budget: usize) -> Result<Value> {
    // Taken before reading: a change in between makes the resolution stale rather than wrong
    let version = repo.conflict_version(path)?;
    let conflict = repo.conflict(path)?;
    let overview = overview(&conflict, budget)?;
    let complete = overview.omitted == 0 && overview.shortened == 0;
    let mut data = header(&conflict);
    // Git filled the file on disk in itself, because the same conflict was resolved before
    data["remembered"] = json!(repo.conflict_details(path)?.remembered);
    data["generated_by"] = json!(lock_file(path).map(|file| file.command));
    data["parts"] = json!(overview.parts);
    data["omitted_parts"] = json!(overview.omitted);
    data["shortened_parts"] = json!(overview.shortened);
    data["complete"] = json!(complete);
    data["version"] = json!(if complete {
        complete_version(&version)
    } else {
        version
    });
    if !complete {
        data["note"] = json!(PARTS_NOTE);
    }
    Ok(data)
}

#[derive(Debug, Serialize)]
struct Segment<'a> {
    /// `common`, `ours`, `base` or `theirs`.
    side: &'static str,
    /// Which conflicting hunk; absent for unchanged text.
    hunk: Option<usize>,
    text: &'a str,
    /// The same piece goes on in the next segment.
    continues: bool,
}

fn pieces(conflict: &ConflictFile) -> Vec<(&'static str, Option<usize>, &str)> {
    let mut pieces = Vec::new();
    let mut hunk = 0;
    for part in &conflict.parts {
        match part {
            ConflictPart::Common { text } => pieces.push(("common", None, text.as_str())),
            ConflictPart::Conflict { ours, base, theirs } => {
                pieces.push(("ours", Some(hunk), ours.as_str()));
                if let Some(base) = base {
                    pieces.push(("base", Some(hunk), base.as_str()));
                }
                pieces.push(("theirs", Some(hunk), theirs.as_str()));
                hunk += 1;
            }
        }
    }
    pieces
}

/// How much of `text` fits, preferring to end after a line.
fn fitting(text: &str, budget: usize) -> usize {
    if text.len() <= budget {
        return text.len();
    }
    let mut end = budget;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].rfind('\n').map_or(end, |newline| newline + 1)
}

/// The whole text, page by page. Only the last page hands out the version that allows sending `content`.
pub fn full_page(repo: &Repository, path: &str, cursor: Option<&str>, budget: usize) -> Result<Value> {
    let version = repo.conflict_version(path)?;
    let conflict = repo.conflict(path)?;
    let key = Key::new("conflict", repo.root(), path);
    let seed = page::hash(&version);
    let [mut index, mut offset] = key.resume(cursor, seed)?;
    let pieces = pieces(&conflict);
    let mut segments = Vec::new();
    // Every page has room for at least one character
    let mut left = budget.max(4);
    while let Some((side, hunk, text)) = pieces.get(index).copied() {
        // Skipping silently would hand out the complete version for text that was never sent
        let rest = text
            .get(offset..)
            .ok_or_else(|| GitError::invalid("unknown cursor; use next_cursor from the previous page"))?;
        let size = fitting(rest, left);
        if (size == 0 && !rest.is_empty()) || left == 0 {
            break;
        }
        let continues = size < rest.len();
        segments.push(Segment {
            side,
            hunk,
            text: &rest[..size],
            continues,
        });
        // An empty side still costs something, so a page cannot hold any number of them
        left = left.saturating_sub(size + 40);
        if continues {
            offset += size;
            break;
        }
        index += 1;
        offset = 0;
    }
    let more = index < pieces.len();
    let mut data = header(&conflict);
    data["segments"] = serde_json::to_value(&segments).map_err(io)?;
    data["next_cursor"] = json!(more.then(|| key.cursor(seed, &[index, offset])));
    data["complete"] = json!(!more);
    data["version"] = json!(if more { version } else { complete_version(&version) });
    Ok(data)
}

fn outdated(path: &str) -> GitError {
    GitError::stale(format!("the conflicted file {path}"))
        .with_hint("Nothing was changed. Call get_conflict again and use the new version.")
}

/// Puts the file together from the chosen side of every hunk.
fn assemble(conflict: &ConflictFile, takes: &[Take]) -> Result<String> {
    if conflict.binary || conflict.ours_deleted || conflict.theirs_deleted {
        return Err(GitError::invalid(
            "this conflict has no hunks to choose from; take ours, theirs or delete",
        ));
    }
    let count = hunks(conflict);
    if takes.len() != count {
        return Err(GitError::invalid(format!(
            "expected one choice for each of the {count} hunks, got {}",
            takes.len()
        )));
    }
    let mut takes = takes.iter();
    let mut text = String::new();
    for part in &conflict.parts {
        match part {
            ConflictPart::Common { text: common } => text.push_str(common),
            ConflictPart::Conflict { ours, base, theirs } => match takes.next() {
                Some(Take::Ours) | None => text.push_str(ours),
                Some(Take::Theirs) => text.push_str(theirs),
                Some(Take::Base) => text.push_str(base.as_deref().unwrap_or_default()),
                Some(Take::Both) => {
                    text.push_str(ours);
                    // Only the end of a file can lack the newline that keeps the two apart
                    if !ours.is_empty() && !ours.ends_with('\n') && !theirs.is_empty() {
                        text.push_str(if ours.contains("\r\n") { "\r\n" } else { "\n" });
                    }
                    text.push_str(theirs);
                }
            },
        }
    }
    Ok(text)
}

/// Turns a request into what to write. `overview_budget` is what the caller could see in one reply,
/// or `None` when it shows whole files.
pub fn plan(
    repo: &Repository,
    path: &str,
    request: Request,
    version: Option<&str>,
    overview_budget: Option<usize>,
) -> Result<Plan> {
    // Taking a whole side reads nothing, so without a version there is nothing to check
    if version.is_none() {
        match request {
            Request::Ours => return Ok(Plan::unchecked(Resolution::Ours)),
            Request::Theirs => return Ok(Plan::unchecked(Resolution::Theirs)),
            Request::Delete => return Ok(Plan::unchecked(Resolution::Delete)),
            Request::Content(_) | Request::Choices(_) => {}
        }
    }
    let current = repo.conflict_version(path)?;
    let complete = complete_version(&current);
    let read_completely = version == Some(complete.as_str());
    if let Some(version) = version
        && version != current
        && !read_completely
    {
        return Err(outdated(path));
    }
    let resolution = match request {
        Request::Ours => Resolution::Ours,
        Request::Theirs => Resolution::Theirs,
        Request::Delete => Resolution::Delete,
        Request::Choices(takes) => {
            if version.is_none() {
                return Err(GitError::invalid(
                    "`choices` needs the `version` from get_conflict",
                ));
            }
            Resolution::Content(assemble(&repo.conflict(path)?, &takes)?)
        }
        Request::Content(content) => {
            if let Some(budget) = overview_budget
                && !read_completely
            {
                let overview = overview(&repo.conflict(path)?, budget)?;
                if overview.omitted > 0 || overview.shortened > 0 {
                    return Err(GitError::invalid(
                        "parts of this conflict were not shown, so `content` could drop them",
                    )
                    .with_hint(PARTS_NOTE));
                }
            }
            Resolution::Content(content)
        }
    };
    Ok(Plan {
        resolution,
        expected: Some(current),
    })
}
