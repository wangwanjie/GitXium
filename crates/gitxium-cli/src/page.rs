//! Opaque, resumable cursors: each is bound to the query that produced it and to the version of the data.

use std::{
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
};

use gitxium_core::{ErrorCode, GitError, Result};
use serde::Serialize;
use serde_json::{Map, Value};

/// The most items one reply holds.
pub const LIST_LIMIT: usize = 200;

/// Changing the layout of cursors must change this, so old ones are refused instead of misread.
const FORMAT: &str = "gx1";

pub fn hash(value: impl Hash) -> u64 {
    // Fixed keys: a cursor written by one `gitxium` process is read by the next one
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// What a cursor belongs to.
#[derive(Debug, Clone)]
pub struct Key {
    kind: String,
    query: u64,
}

impl Key {
    /// `kind` names the list; `params` is everything that decides which items it holds and in which order.
    pub fn new(kind: impl Into<String>, root: &Path, params: impl Hash) -> Self {
        Self {
            kind: kind.into(),
            query: hash((root, params)),
        }
    }

    pub fn cursor(&self, version: u64, position: &[usize]) -> String {
        let mut cursor = format!("{FORMAT}.{}.{:016x}.{version:016x}", self.kind, self.query);
        for number in position {
            cursor.push('.');
            cursor.push_str(&number.to_string());
        }
        cursor
    }

    /// The position to continue at, or all zeros for the first page.
    pub fn resume<const N: usize>(&self, cursor: Option<&str>, version: u64) -> Result<[usize; N]> {
        let Some(cursor) = cursor else {
            return Ok([0; N]);
        };
        let mut fields = cursor.split('.');
        let mut next = || fields.next().ok_or_else(unknown);
        let (format, kind, query, seen) = (next()?, next()?, next()?, next()?);
        if format != FORMAT {
            return Err(unknown());
        }
        let query = u64::from_str_radix(query, 16).map_err(|_| unknown())?;
        let seen = u64::from_str_radix(seen, 16).map_err(|_| unknown())?;
        let mut position = [0; N];
        for slot in &mut position {
            *slot = next()?.parse().map_err(|_| unknown())?;
        }
        if fields.next().is_some() {
            return Err(unknown());
        }
        if kind != self.kind || query != self.query {
            return Err(GitError::invalid("this cursor belongs to a different query")
                .with_hint("Repeat the call with the same arguments, or leave out the cursor."));
        }
        if seen != version {
            return Err(stale());
        }
        Ok(position)
    }
}

/// The data a cursor was reading is not what it was, so joining the pages would mix two versions.
pub fn stale() -> GitError {
    GitError::new(ErrorCode::StalePlan, "changed since the previous page was read")
        .with_hint("Start again without a cursor and discard the earlier pages.")
}

fn unknown() -> GitError {
    GitError::invalid("unknown cursor; use next_cursor from the previous page")
}

/// The list a cursor points into, for replies that hold several.
pub fn kind_of(cursor: &str) -> Result<&str> {
    cursor.split('.').nth(1).ok_or_else(unknown)
}

/// One page of a list.
#[derive(Debug, Serialize)]
pub struct Page {
    pub total: usize,
    pub items: Vec<Value>,
    /// Pass back to read the next page; absent on the last one.
    pub next_cursor: Option<String>,
    /// Items after this page.
    pub omitted: usize,
    /// Why they are not in this reply.
    pub omitted_reason: Option<&'static str>,
}

pub fn values<T: Serialize>(items: &[T]) -> Result<Vec<Value>> {
    items
        .iter()
        .map(|item| {
            serde_json::to_value(item).map_err(|error| GitError::new(ErrorCode::Io, error.to_string()))
        })
        .collect()
}

/// The page of `items` the cursor points at. `seed` adds what the items alone do not show, such as a commit id.
/// Callers cap `limit`; the command line may already have shown more than `LIST_LIMIT` items.
pub fn list(
    key: &Key,
    mut items: Vec<Value>,
    seed: &str,
    cursor: Option<&str>,
    limit: usize,
) -> Result<Page> {
    let mut hasher = DefaultHasher::new();
    seed.hash(&mut hasher);
    for item in &items {
        item.to_string().hash(&mut hasher);
    }
    let version = hasher.finish();
    let [start] = key.resume(cursor, version)?;
    let total = items.len();
    let start = start.min(total);
    let end = start.saturating_add(limit).min(total);
    items.truncate(end);
    let items = items.split_off(start);
    Ok(Page {
        total,
        items,
        next_cursor: (end < total).then(|| key.cursor(version, &[end])),
        omitted: total - end,
        omitted_reason: (end < total).then_some("page_limit"),
    })
}

/// Several lists in one reply. With a cursor only the list it points into is returned.
pub fn lists(
    tool: &str,
    root: &Path,
    groups: Vec<(&str, Vec<Value>)>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<Map<String, Value>> {
    let wanted = cursor.map(kind_of).transpose()?;
    let mut reply = Map::new();
    for (name, items) in groups {
        let key = Key::new(format!("{tool}-{name}"), root, ());
        if wanted.is_some_and(|wanted| wanted != key.kind) {
            continue;
        }
        let page = list(&key, items, "", cursor, limit.clamp(1, LIST_LIMIT))?;
        let page =
            serde_json::to_value(page).map_err(|error| GitError::new(ErrorCode::Io, error.to_string()))?;
        reply.insert(name.to_owned(), page);
    }
    if reply.is_empty() && cursor.is_some() {
        return Err(GitError::invalid("this cursor belongs to a different query"));
    }
    Ok(reply)
}
