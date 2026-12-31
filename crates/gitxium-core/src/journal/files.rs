//! Reads what git keeps in simple files of a documented format, where starting a process only to learn the same would
//! cost more: the index and the refs. Whatever does not look exactly as expected gives `None`, and git is asked.

use std::{collections::BTreeMap, fs, path::Path};

use serde::{Deserialize, Serialize};

use super::state::{IndexEntry, NAMESPACES, Stashed, parse_entries};
use crate::{error::Result, journal::Raw, model::Oid, repo::Repository};

/// Opening many small files takes longer than one process.
const MANY_REFS: usize = 1000;

/// Identifies the content of an index: its length and the checksum over everything before it that ends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct IndexKey {
    length: usize,
    checksum: Vec<u8>,
}

/// The entries of an index file, in its order.
pub(super) struct Index {
    pub entries: Vec<IndexEntry>,
    /// Paths added with `git add -N`; they are in the entries as well.
    pub intents: Vec<Raw>,
}

/// `None` when there is no index, or when `index.skipHash` left the checksum out.
pub(super) fn index_key(data: &[u8], hash: usize) -> Option<IndexKey> {
    let checksum = data.get(data.len().checked_sub(hash)?..)?;
    checksum.iter().any(|byte| *byte != 0).then(|| IndexKey {
        length: data.len(),
        checksum: checksum.to_vec(),
    })
}

/// Reads versions 2 to 4 (`gitformat-index`). Split and sparse indexes leave entries out, so git has to read them.
pub(super) fn parse_index(data: &[u8], hash: usize) -> Option<Index> {
    /// The times, numbers and sizes of the file, before the object.
    const STAT: usize = 40;
    let number = |at: usize| Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?));
    let end = data.len().checked_sub(hash)?;
    let version = number(4)?;
    if data.get(..4)? != b"DIRC" || !(2..=4).contains(&version) {
        return None;
    }
    let count = usize::try_from(number(8)?).ok()?;
    let mut entries = Vec::with_capacity(count.min(data.len() / STAT));
    let mut intents = vec![];
    let mut previous: Vec<u8> = vec![];
    let mut at = 12;
    for _ in 0..count {
        let start = at;
        let mode = number(start + 24)?;
        let oid = data.get(start + STAT..start + STAT + hash)?;
        at = start + STAT + hash;
        let flags = u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?);
        at += 2;
        let mut more = 0;
        if flags & 0x4000 != 0 {
            more = u16::from_be_bytes(data.get(at..at + 2)?.try_into().ok()?);
            at += 2;
        }
        if version == 4 {
            // Shares its beginning with the path before; the number says how much of that to drop
            let mut byte = *data.get(at)?;
            at += 1;
            let mut dropped = usize::from(byte & 0x7f);
            while byte & 0x80 != 0 {
                byte = *data.get(at)?;
                at += 1;
                dropped = dropped.checked_add(1)?.checked_mul(128)? + usize::from(byte & 0x7f);
            }
            previous.truncate(previous.len().checked_sub(dropped)?);
        } else {
            previous.clear();
        }
        let length = memchr::memchr(0, data.get(at..end)?)?;
        previous.extend_from_slice(&data[at..at + length]);
        at += length;
        // Older versions fill up with one to eight zeros
        at = if version == 4 {
            at + 1
        } else {
            start + (at - start + 8) / 8 * 8
        };
        let stage = u8::try_from(flags >> 12 & 3).ok()?;
        let skipped = more & 0x4000 != 0;
        let flag = match (stage, skipped) {
            (0, true) => b'S',
            (0, false) => b'H',
            _ => b'M',
        };
        let path = Raw(previous.clone());
        if more & 0x2000 != 0 {
            intents.push(path.clone());
        }
        entries.push(IndexEntry {
            flag: if flags & 0x8000 == 0 {
                flag
            } else {
                flag.to_ascii_lowercase()
            },
            mode: format!("{mode:06o}"),
            oid: hex(oid),
            stage,
            path,
        });
    }
    while at < end {
        // A lowercase name marks an extension that changes the meaning of the entries
        if !data.get(at)?.is_ascii_uppercase() {
            return None;
        }
        at = at
            .checked_add(8)?
            .checked_add(usize::try_from(number(at + 4)?).ok()?)?;
    }
    (at == end).then_some(Index { entries, intents })
}

/// What the user's index holds, read without a process where its format allows.
pub(crate) fn index_entries(repo: &Repository) -> Result<Vec<IndexEntry>> {
    let data = match fs::read(repo.git_dir().join("index")) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    // A wrong guess about the length of the IDs does not add up, and git is asked
    let config = fs::read_to_string(repo.common_dir().join("config")).unwrap_or_default();
    let hash = if config.to_ascii_lowercase().contains("sha256") {
        32
    } else {
        20
    };
    if let Some(index) = parse_index(&data, hash) {
        return Ok(index.entries);
    }
    let listed = repo.git().args(["ls-files", "-z", "-s", "-v"]).run()?;
    Ok(parse_entries(&listed.stdout))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let digit = |value: u8| char::from(DIGITS[usize::from(value)]);
    bytes
        .iter()
        .flat_map(|byte| [digit(byte >> 4), digit(byte & 15)])
        .collect()
}

pub(super) fn uses_reftable(repo: &Repository) -> bool {
    repo.common_dir().join("reftable").is_dir()
}

fn is_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// The refs below `NAMESPACES` in the form a snapshot has them, with `refs/stash`.
pub(super) fn read_refs(repo: &Repository) -> Option<BTreeMap<String, String>> {
    if uses_reftable(repo) {
        return None;
    }
    let mut refs = BTreeMap::new();
    // Loose refs first: one that is packed in between is then seen twice instead of never
    for namespace in NAMESPACES {
        let own = matches!(namespace, "refs/bisect" | "refs/rewritten" | "refs/worktree");
        let dir = if own { repo.git_dir() } else { repo.common_dir() };
        read_loose(&dir.join(namespace), namespace, &mut refs)?;
    }
    for (name, id) in packed(repo)? {
        let below = |namespace: &str| {
            name.strip_prefix(namespace)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        };
        if NAMESPACES.into_iter().any(below) {
            refs.entry(name).or_insert(id);
        }
    }
    let known = |value: &String| {
        value
            .strip_prefix("ref: ")
            .is_none_or(|target| refs.contains_key(target))
    };
    // What a ref elsewhere points to would go unnoticed
    refs.values().all(known).then_some(refs)
}

fn read_loose(path: &Path, name: &str, refs: &mut BTreeMap<String, String>) -> Option<()> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    if metadata.is_dir() {
        for entry in fs::read_dir(path).ok()? {
            let entry = entry.ok()?;
            let child = entry.file_name().into_string().ok()?;
            // Git skips these as well
            if !child.starts_with('.') && !child.ends_with(".lock") {
                read_loose(&entry.path(), &format!("{name}/{child}"), refs)?;
            }
        }
        return Some(());
    }
    if !metadata.is_file() || refs.len() >= MANY_REFS {
        return None;
    }
    let text = fs::read_to_string(path).ok()?;
    let text = text.trim_end();
    let value = match text.strip_prefix("ref:") {
        Some(target) => format!("ref: {}", target.trim_start()),
        None if is_id(text) => text.to_owned(),
        None => return None,
    };
    refs.insert(name.to_owned(), value);
    Some(())
}

fn packed(repo: &Repository) -> Option<Vec<(String, Oid)>> {
    let text = match fs::read_to_string(repo.common_dir().join("packed-refs")) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(vec![]),
        Err(_) => return None,
    };
    text.lines()
        // The header, and what the tag above points to
        .filter(|line| !line.starts_with(['#', '^']))
        .map(|line| {
            let (id, name) = line.split_once(' ')?;
            is_id(id).then(|| (name.to_owned(), id.to_owned()))
        })
        .collect()
}

/// The value of one ref outside `NAMESPACES`; not for reftable.
pub(super) fn read_ref(repo: &Repository, name: &str) -> Option<Oid> {
    match fs::read_to_string(repo.common_dir().join(name)) {
        Ok(text) => Some(text.trim_end().to_owned()),
        Err(_) => packed(repo)?
            .into_iter()
            .find_map(|(packed, id)| (packed == name).then_some(id)),
    }
}

/// The stashes, newest first, from the log of `refs/stash`; not for reftable.
pub(super) fn read_stashes(repo: &Repository) -> Option<Vec<Stashed>> {
    let text = fs::read_to_string(repo.common_dir().join("logs/refs/stash")).ok()?;
    text.lines()
        .rev()
        .map(|line| {
            // `old new name <email> time zone<TAB>message`
            let (head, message) = line.split_once('\t')?;
            let id = head.split(' ').nth(1).filter(|id| is_id(id))?;
            Some(Stashed {
                id: id.to_owned(),
                message: message.to_owned(),
            })
        })
        .collect()
}
