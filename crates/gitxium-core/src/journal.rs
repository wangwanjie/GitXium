//! Operation journal, checkpoints and undo.
//!
//! Every mutation is bracketed by two snapshots. The first makes any loss recoverable; the second tells what the
//! operation changed, so undo reverts exactly that and leaves later edits alone. Snapshots are commits below
//! `refs/gitxium/snapshots`, invisible to pushes, and `journal.jsonl` lists the operations.

mod apply;
mod files;
mod inspect;
mod known;
mod outline;
mod raw;
mod retention;
mod shadow;
mod state;
mod steps;
#[cfg(test)]
mod tests;
mod trash;

use std::{
    collections::HashSet,
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

pub use self::steps::{Changed, Step, Steps};
use self::{
    apply::Mode,
    state::{Captured, Snapshot, State},
};
pub(crate) use self::{
    files::index_entries,
    inspect::{next_undo_action, traces},
    outline::{Outline, stamp},
    raw::{Blockers, Raw, blocker, nul_joined, nul_split},
    retention::{clean, plan as plan_cleaning, usage},
    shadow::{copy_index, unsaveable},
    state::{IndexEntry, read_objects},
    steps::{Activity, activity},
};
use crate::{
    error::{ErrorCode, GitError, Result},
    model::{Actor, JournalEntry, Oid},
    repo::{Repository, wait_for_index},
};

const REFS: &str = "refs/gitxium/snapshots";
/// Beyond this many entries the oldest are removed automatically; checkpoints are spared.
const LIMIT: usize = 1000;
const KEPT_WHEN_FULL: usize = LIMIT * 4 / 5;
const LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// Undo skips these: they only change what is known about a remote, or nothing at all.
const PASSIVE: [&str; 14] = [
    "fetch",
    "fetch.unshallow",
    "push",
    "remote.branch.delete",
    "remote.tag.delete",
    // Snapshots do not reach into other repositories, and these only bring content to where Git expects it
    "submodule.update",
    "submodule.update_latest",
    "submodule.fetch",
    "submodule.sync",
    "lfs.pull",
    "worktree.repair",
    "checkpoint",
    HAND_OVER,
    REPLY,
];
/// A statement about finished work, and an answer to one. Both only leave a note.
pub(crate) const HAND_OVER: &str = "handover";
pub(crate) const REPLY: &str = "handover.reply";

/// Handle for an operation that has started. Other processes cannot write until it is dropped.
pub struct Pending {
    _lock: fs::File,
    id: String,
    action: String,
    before: Snapshot,
}

/// A line in `journal.jsonl`. The file is append-only; later lines amend earlier ones.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "event")]
enum Line {
    Begin {
        id: String,
        time: i64,
        actor: Actor,
        action: String,
        target: String,
        worktree: String,
        before: Oid,
        /// The commit this snapshot shares with others, which belongs to GitXium as well.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tips: Option<Oid>,
        config: String,
        /// Identifies the request of an agent, to find out later what became of it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request: Option<String>,
        /// The plan that was carried out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_id: Option<String>,
        /// What the caller named the request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        request_id: Option<String>,
    },
    Finish {
        id: String,
        success: bool,
        changed: bool,
        undoable: bool,
        reason: Option<String>,
        after: Option<Oid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tips: Option<Oid>,
        config: Option<String>,
    },
    Undone {
        id: String,
        by: Option<String>,
    },
}

/// A journal entry with the details needed to revert it.
#[derive(Debug, Clone)]
struct Record {
    entry: JournalEntry,
    worktree: String,
    before: Oid,
    after: Option<Oid>,
    /// What the snapshots share with others.
    tips: Vec<Oid>,
    /// Why undo is impossible.
    reason: Option<String>,
    configs: Vec<String>,
    request: Option<String>,
    /// The end of the operation was recorded.
    finished: bool,
}

/// What became of an operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub entry: JournalEntry,
    /// False when it was interrupted; what it did until then is not known.
    pub finished: bool,
}

pub(crate) fn now() -> Duration {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default()
}

/// Passes on a panic of a scoped thread instead of hiding it.
fn joined<T>(handle: std::thread::ScopedJoinHandle<'_, T>) -> T {
    handle
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

pub(crate) fn folder(repo: &Repository) -> PathBuf {
    repo.common_dir().join("gitxium")
}

fn file(repo: &Repository) -> PathBuf {
    folder(repo).join("journal.jsonl")
}

/// Waits for other writers, then makes sure the operation still acts on what was previewed.
pub(crate) fn lock(repo: &Repository) -> Result<fs::File> {
    let lock = wait_for_lock(repo)?;
    repo.check_basis()?;
    Ok(lock)
}

/// Serializes writers across processes; the operating system releases the locks if one of them crashes.
///
/// Whoever waits holds the second lock meanwhile, which every writer needs first. A writer that has just finished can
/// therefore not start again before the one that has been waiting; with slow operations the others would time out.
fn wait_for_lock(repo: &Repository) -> Result<fs::File> {
    fs::create_dir_all(folder(repo))?;
    let start = Instant::now();
    let first_in_line = wait_for(&folder(repo).join("queue"), start)?;
    let lock = wait_for(&folder(repo).join("lock"), start)?;
    // Closing the file is not enough: a process another thread is just starting may hold a copy of it for a moment
    let _ = first_in_line.unlock();
    Ok(lock)
}

fn wait_for(path: &Path, start: Instant) -> Result<fs::File> {
    let file = fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(fs::TryLockError::WouldBlock) if start.elapsed() < LOCK_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(fs::TryLockError::WouldBlock) => {
                return Err(GitError::new(
                    ErrorCode::Locked,
                    "another GitXium process is still changing this repository",
                )
                .with_hint("Wait for it to finish and retry."));
            }
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

/// The key of a worktree that has one. A linked worktree without a key has no entries yet.
pub(crate) fn known_key(repo: &Repository) -> Option<String> {
    if repo.git_dir() == repo.common_dir() {
        return Some("main".into());
    }
    fs::read_to_string(repo.git_dir().join("gitxium").join("key")).ok()
}

/// Identifies the worktree an entry belongs to. Linked worktrees get a unique key, because git reuses their names.
fn worktree_key(repo: &Repository) -> Result<String> {
    if let Some(key) = known_key(repo) {
        return Ok(key);
    }
    let path = repo.git_dir().join("gitxium").join("key");
    let name = repo
        .git_dir()
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let key = format!("{name}-{}", now().as_micros());
    fs::create_dir_all(repo.git_dir().join("gitxium"))?;
    fs::write(path, &key)?;
    Ok(key)
}

fn append(repo: &Repository, line: &Line) -> Result<()> {
    let mut data = serde_json::to_vec(line).map_err(|error| GitError::invalid(error.to_string()))?;
    data.push(b'\n');
    let mut file = fs::File::options()
        .create(true)
        .read(true)
        .append(true)
        .open(file(repo))?;
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        file.read_exact(&mut last)?;
        if last != *b"\n" {
            // A crash cut the last line short; keep the damage to that line
            data.insert(0, b'\n');
        }
    }
    file.write_all(&data)?;
    Ok(())
}

/// Reads all entries, oldest first. Damaged lines are skipped.
fn read(repo: &Repository) -> Result<Vec<Record>> {
    let data = match fs::read(file(repo)) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    let mut records: Vec<Record> = vec![];
    // Amendments almost always concern recent entries
    fn find<'a>(records: &'a mut [Record], id: &str) -> Option<&'a mut Record> {
        records.iter_mut().rfind(|record| record.entry.id == id)
    }
    for line in data.split(|byte| *byte == b'\n') {
        match serde_json::from_slice(line) {
            Ok(Line::Begin {
                id,
                time,
                actor,
                action,
                target,
                worktree,
                before,
                tips,
                config,
                request,
                plan_id,
                request_id,
            }) => records.push(Record {
                entry: JournalEntry {
                    id,
                    time,
                    actor,
                    action,
                    target,
                    success: false,
                    undone_by: None,
                    undoable: false,
                    changed: true,
                    plan_id,
                    request_id,
                },
                worktree,
                before,
                after: None,
                tips: tips.into_iter().collect(),
                reason: Some("the operation was interrupted".into()),
                configs: vec![config],
                request,
                finished: false,
            }),
            Ok(Line::Finish {
                id,
                success,
                changed,
                undoable,
                reason,
                after,
                tips,
                config,
            }) => {
                if let Some(record) = find(&mut records, &id) {
                    record.entry.success = success;
                    record.entry.undoable = undoable;
                    record.entry.changed = changed;
                    record.finished = true;
                    record.reason = reason;
                    record.after = after;
                    record.tips.extend(tips);
                    record.configs.extend(config);
                }
            }
            Ok(Line::Undone { id, by }) => {
                if let Some(record) = find(&mut records, &id) {
                    record.entry.undone_by = by;
                }
            }
            Err(_) => {}
        }
    }
    Ok(records)
}

/// Keeps IDs increasing even when the clock moves backwards.
fn next_id(records: &[Record]) -> String {
    let last = records
        .last()
        .and_then(|record| record.entry.id.parse::<u128>().ok())
        .unwrap_or(0);
    format!("{:016}", now().as_micros().max(last + 1))
}

/// Records the state before an operation. Called by `Repository::mutate`.
pub(crate) fn begin(repo: &Repository, action: &str, target: &str) -> Result<Pending> {
    let lock = lock(repo)?;
    // Before the snapshot: what the other program does until it lets go is not part of this operation, and undoing this
    // one must not take it back
    wait_for_index(&repo.git_dir().join("index.lock"));
    let mut records = read(repo)?;
    if records.len() >= LIMIT {
        prune(repo, &records, KEPT_WHEN_FULL, true)?;
        records = read(repo)?;
    }
    let id = next_id(&records);
    let before = state::snapshot(repo, &id, None)?;
    record(repo, lock, id, action, target, before)
}

fn record(
    repo: &Repository,
    lock: fs::File,
    id: String,
    action: &str,
    target: &str,
    before: Snapshot,
) -> Result<Pending> {
    append(
        repo,
        &Line::Begin {
            id: id.clone(),
            time: i64::try_from(now().as_secs()).unwrap_or(i64::MAX),
            actor: repo.actor(),
            action: action.to_owned(),
            target: target.to_owned(),
            worktree: worktree_key(repo)?,
            before: before.commit.clone(),
            tips: before.tips.clone(),
            config: before.state.config.clone(),
            request: repo
                .execution()
                .and_then(|execution| execution.request())
                .map(str::to_owned),
            plan_id: repo.execution().and_then(|execution| execution.plan_id.clone()),
            request_id: repo
                .execution()
                .and_then(|execution| execution.request_id.clone()),
        },
    )?;
    if let Some(execution) = repo.execution() {
        execution.started(&id);
    }
    Ok(Pending {
        _lock: lock,
        id,
        action: action.to_owned(),
        before,
    })
}

/// Records the outcome of an operation.
pub(crate) fn finish(repo: &Repository, pending: Pending, success: bool) -> Result<()> {
    let line = match state::snapshot(repo, &pending.id, Some(&pending.before.commit)) {
        Ok(after) => {
            let linked = &pending.before.state.linked;
            let retired = linked
                .keys()
                .filter(|name| !after.state.linked.contains_key(*name));
            trash::sweep(repo, &retired.map(String::as_str).collect());
            let changed = pending.before.state != after.state;
            let reason = incomplete(repo, &pending.before.state, &after.state);
            // Undoing a redo is offered on the original entry
            let skipped = PASSIVE.contains(&pending.action.as_str()) || pending.action == "redo";
            Line::Finish {
                id: pending.id.clone(),
                success,
                changed,
                undoable: changed && reason.is_none() && !skipped,
                reason,
                after: Some(after.commit),
                tips: after.tips,
                config: Some(after.state.config),
            }
        }
        // The operation itself is done; failing it now would be misleading, so only undo is given up
        Err(error) => Line::Finish {
            id: pending.id.clone(),
            success,
            changed: true,
            undoable: false,
            reason: Some(format!("the state afterwards could not be recorded: {error}")),
            after: None,
            tips: None,
            config: None,
        },
    };
    append(repo, &line)
}

/// Explains why the previous state cannot be restored completely, if so.
fn incomplete(repo: &Repository, before: &State, after: &State) -> Option<String> {
    for (path, stamp) in &before.omitted {
        if shadow::stamp(&path.under(repo.root())).as_ref() != Some(stamp) {
            return Some(format!(
                "{} is too large or unreadable, so its content was not saved",
                path.text()
            ));
        }
    }
    before
        .linked
        .iter()
        .find(|(name, _)| !after.linked.contains_key(*name) && !trash::has(repo, name))
        .map(|(_, path)| format!("the files of the worktree {path} could not be kept"))
}

/// Whether the entry changed a remote, where undo does not reach.
fn is_sent(entry: &JournalEntry) -> bool {
    entry.success
        && matches!(
            entry.action.as_str(),
            "push" | "remote.branch.delete" | "remote.tag.delete"
        )
}

/// Whether something was sent to a remote since the entry; `entries` are the newest first.
pub fn sent_since(entries: &[JournalEntry], id: &str) -> bool {
    entries.iter().take_while(|entry| entry.id != id).any(is_sent)
}

fn is_local(entry: &JournalEntry) -> bool {
    entry.changed && !PASSIVE.contains(&entry.action.as_str())
}

/// The entry `undo` takes back; `entries` are the newest first. It may turn out not to be undoable.
pub fn next_undo<'a>(entries: impl IntoIterator<Item = &'a JournalEntry>) -> Option<&'a JournalEntry> {
    entries.into_iter().find(|entry| {
        is_local(entry) && entry.undone_by.is_none() && !matches!(entry.action.as_str(), "undo" | "redo")
    })
}

/// The undo that `redo` takes back; `entries` are the newest first.
pub fn next_redo<'a>(entries: impl IntoIterator<Item = &'a JournalEntry>) -> Option<&'a JournalEntry> {
    entries
        .into_iter()
        // Operations undone since then are part of the same undo chain
        .find(|entry| is_local(entry) && entry.action != "redo" && entry.undone_by.is_none())
        .filter(|entry| entry.action == "undo" && entry.success)
}

fn not_restorable(reason: &str) -> GitError {
    GitError::new(
        ErrorCode::ConfirmationRequired,
        format!("the previous state cannot be restored completely: {reason}"),
    )
    .with_hint("Nothing was changed.")
}

/// Removes old entries and their snapshots; the journal lock must be held.
fn prune(repo: &Repository, records: &[Record], keep: usize, spare_checkpoints: bool) -> Result<usize> {
    let cut = records.len().saturating_sub(keep);
    let gone: HashSet<&str> = records[..cut]
        .iter()
        .filter(|record| !(spare_checkpoints && record.entry.action == "checkpoint"))
        .map(|record| record.entry.id.as_str())
        .collect();
    forget(repo, records, &gone)?;
    Ok(gone.len())
}

/// Removes entries and their snapshots; the journal lock must be held.
fn forget(repo: &Repository, records: &[Record], gone: &HashSet<&str>) -> Result<()> {
    if gone.is_empty() {
        return Ok(());
    }
    // The journal goes first: a leftover ref is harmless, an entry without its snapshot is not
    let data = fs::read(file(repo))?;
    let mut kept = vec![];
    for line in data.split(|byte| *byte == b'\n') {
        let Ok(parsed) = serde_json::from_slice::<Line>(line) else {
            continue;
        };
        let (Line::Begin { id, .. } | Line::Finish { id, .. } | Line::Undone { id, .. }) = &parsed;
        if !gone.contains(id.as_str()) {
            kept.extend_from_slice(line);
            kept.push(b'\n');
        }
    }
    let draft = folder(repo).join("journal.new");
    fs::write(&draft, kept)?;
    fs::rename(draft, file(repo))?;
    let input: String = gone.iter().map(|id| format!("delete {REFS}/{id}\n")).collect();
    repo.git()
        .writes()
        .args(["update-ref", "--stdin"])
        .stdin(input)
        .run()?;
    let left = || {
        records
            .iter()
            .filter(|record| !gone.contains(record.entry.id.as_str()))
    };
    let oldest = left().next().and_then(|record| record.entry.id.parse().ok());
    trash::forget_records(repo, oldest.unwrap_or(u64::MAX));
    let used: HashSet<&str> = left()
        .flat_map(|record| record.configs.iter().map(String::as_str))
        .collect();
    for entry in fs::read_dir(folder(repo).join("config"))?.flatten() {
        if !used.contains(entry.file_name().to_string_lossy().as_ref()) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

/// Moves a linked worktree into the trash, so undo can bring it back. Called inside `mutate`.
pub(crate) fn retire_worktree(repo: &Repository, name: &str, path: &Path) -> Result<()> {
    trash::put(repo, name, path)
}

/// Whether undo could still bring back a removed worktree.
pub(crate) fn keeps_worktrees(repo: &Repository) -> bool {
    !trash::is_empty(repo)
}

/// Linked worktrees as `(administrative name, path)`.
pub(crate) fn linked_worktrees(repo: &Repository) -> Vec<(String, PathBuf)> {
    linked_worktrees_in(repo.common_dir())
}

/// The same for a Git directory that is shared by worktrees.
pub(crate) fn linked_worktrees_in(common_dir: &Path) -> Vec<(String, PathBuf)> {
    state::linked_worktrees_in(common_dir)
        .into_iter()
        .map(|(name, path)| (name, PathBuf::from(path)))
        .collect()
}

impl Repository {
    /// Recent operations of this worktree, newest first.
    pub fn journal(&self, limit: usize) -> Result<Vec<JournalEntry>> {
        // Reading must not write a key
        let Some(key) = known_key(self) else {
            return Ok(vec![]);
        };
        Ok(read(self)?
            .into_iter()
            .rev()
            .filter(|record| record.worktree == key)
            .take(limit)
            .map(|record| record.entry)
            .collect())
    }

    /// Names this worktree for as long as it exists; another one created later in the same place gets another name.
    pub fn worktree_id(&self) -> Result<String> {
        worktree_key(self)
    }

    /// What became of the operation with this journal ID.
    pub fn operation(&self, id: &str) -> Result<Outcome> {
        self.find_operation(|record| record.entry.id == id)?
            .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("no journal entry {id}")))
    }

    /// The latest operation started for a request, if it got that far.
    pub fn operation_of_request(&self, request: &str) -> Result<Option<Outcome>> {
        self.find_operation(|record| record.request.as_deref() == Some(request))
    }

    fn find_operation(&self, matches: impl Fn(&Record) -> bool) -> Result<Option<Outcome>> {
        Ok(read(self)?
            .into_iter()
            .rfind(|record| matches(record))
            .map(|record| Outcome {
                entry: record.entry,
                finished: record.finished,
            }))
    }

    /// Whether taking back entry `id`, or restoring the state it saved, would move one of these branches.
    pub fn reverting_moves(&self, id: &str, restore: bool, branches: &[String]) -> Result<bool> {
        let Some(record) = read(self)?.into_iter().find(|record| record.entry.id == id) else {
            return Err(GitError::new(
                ErrorCode::NotFound,
                format!("no journal entry {id}"),
            ));
        };
        let after = match (&record.after, restore) {
            (_, true) => self
                .git()
                .args(["for-each-ref", "--format=%(refname) %(objectname)", "refs/heads"])
                .run()?
                .text()
                .lines()
                .filter_map(|line| line.split_once(' '))
                .map(|(name, id)| (name.to_owned(), id.to_owned()))
                .collect(),
            (Some(after), false) => state::load(self, after)?.state.refs,
            // Unknown, so assume the worst
            (None, false) => return Ok(true),
        };
        let before = state::load(self, &record.before)?.state.refs;
        // Ignores case, because file systems that do so let another spelling reach the same branch
        let names: HashSet<String> = branches
            .iter()
            .map(|branch| format!("refs/heads/{branch}").to_lowercase())
            .collect();
        Ok(before
            .keys()
            .chain(after.keys())
            .any(|name| names.contains(&name.to_lowercase()) && before.get(name) != after.get(name)))
    }

    /// Manual checkpoint: saves the full state, including uncommitted and untracked files, without touching the worktree or history.
    pub fn checkpoint(&self, name: &str) -> Result<JournalEntry> {
        let _guard = self.exclusive();
        let pending = begin(self, "checkpoint", name)?;
        let id = pending.id.clone();
        // Nothing runs in between, so the state afterwards is the same snapshot
        append(
            self,
            &Line::Finish {
                id: id.clone(),
                success: true,
                changed: false,
                undoable: false,
                reason: None,
                after: Some(pending.before.commit.clone()),
                tips: None,
                config: None,
            },
        )?;
        self.entry(&id)
    }

    /// Restores the state before an entry ran, or a checkpoint's content. Restoring adds a new entry, so it can be undone too.
    pub fn restore_snapshot(&self, id: &str) -> Result<JournalEntry> {
        self.restore_snapshot_as(id, None)
    }

    /// Restores only while that still does what `expected`, the digest of an outline, stands for.
    pub(crate) fn restore_snapshot_as(&self, id: &str, expected: Option<&str>) -> Result<JournalEntry> {
        let _guard = self.exclusive();
        let lock = lock(self)?;
        let records = read(self)?;
        let record = self.snapshot_record(&records, id)?;
        let target = if record.entry.action == "checkpoint" {
            &record.entry.target
        } else {
            &record.entry.action
        };
        self.go_back(lock, &records, record, "restore", target, Mode::Restore, expected)
    }

    fn snapshot_record<'a>(&self, records: &'a [Record], id: &str) -> Result<&'a Record> {
        let record = records
            .iter()
            .find(|record| record.entry.id == id)
            .ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("no journal entry {id}"))
                    .with_hint("Old entries are removed over time. Choose a newer one.")
            })?;
        if record.worktree != worktree_key(self)? {
            return Err(GitError::invalid("this snapshot belongs to another worktree")
                .with_hint("Open that worktree and restore it there."));
        }
        Ok(record)
    }

    /// Undoes the latest operation that has not been undone.
    ///
    /// Only what the operation changed is reverted; later edits elsewhere stay. Fetches, pushes and checkpoints are
    /// skipped, because there is nothing local to take back.
    pub fn undo(&self) -> Result<JournalEntry> {
        self.undo_as(None, None)
    }

    /// Undoes only while `id` is still the entry to undo, and only what `expected` stands for.
    pub(crate) fn undo_as(&self, id: Option<&str>, expected: Option<&str>) -> Result<JournalEntry> {
        let _guard = self.exclusive();
        let lock = lock(self)?;
        let records = read(self)?;
        let record = self.undo_record(&records, id)?;
        self.go_back(
            lock,
            &records,
            record,
            "undo",
            &record.entry.action,
            Mode::Undo,
            expected,
        )
    }

    fn undo_record<'a>(&self, records: &'a [Record], id: Option<&str>) -> Result<&'a Record> {
        let key = worktree_key(self)?;
        let own = || records.iter().rev().filter(|record| record.worktree == key);
        let next = next_undo(own().map(|record| &record.entry)).ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, "nothing to undo")
                .with_hint("Operations appear here once you change something.")
        })?;
        if id.is_some_and(|id| id != next.id) {
            return Err(GitError::stale("the operation that undo takes back"));
        }
        own()
            .find(|record| record.entry.id == next.id)
            .ok_or_else(|| GitError::new(ErrorCode::NotFound, "nothing to undo"))
    }

    /// Redoes the latest undo. A new operation after the undo makes it final.
    pub fn redo(&self) -> Result<JournalEntry> {
        let _guard = self.exclusive();
        let lock = lock(self)?;
        let records = read(self)?;
        let key = worktree_key(self)?;
        let own = || records.iter().rev().filter(|record| record.worktree == key);
        let record = next_redo(own().map(|record| &record.entry))
            .and_then(|next| own().find(|record| record.entry.id == next.id))
            .ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, "nothing to redo")
                    .with_hint("Redo is available right after an undo.")
            })?;
        self.go_back(
            lock,
            &records,
            record,
            "redo",
            &record.entry.target,
            Mode::Undo,
            None,
        )
    }

    /// Prunes old snapshots, keeping the latest `keep`; returns how many were removed.
    pub fn prune_journal(&self, keep: usize) -> Result<usize> {
        let _guard = self.exclusive();
        let _lock = lock(self)?;
        prune(self, &read(self)?, keep, false)
    }

    fn entry(&self, id: &str) -> Result<JournalEntry> {
        read(self)?
            .into_iter()
            .rfind(|record| record.entry.id == id)
            .map(|record| record.entry)
            .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("no journal entry {id}")))
    }

    /// Works out what undoing (`Mode::Undo`) or restoring a record would do. Everything that can be refused is
    /// refused here, before the first change.
    fn plan_return(
        &self,
        records: &[Record],
        record: &Record,
        mode: Mode,
    ) -> Result<(String, Captured, apply::Plan)> {
        let wanted = match mode {
            Mode::Undo => record.after.as_ref(),
            Mode::Restore => None,
        };
        let mut loaded = state::load_all(self, [&record.before].into_iter().chain(wanted))?;
        let after = wanted.and_then(|_| loaded.pop());
        let Some(before) = loaded.pop() else {
            return Err(GitError::invalid("no snapshot was read"));
        };
        let id = next_id(records);
        let current = state::capture(self)?;
        let after = match mode {
            Mode::Undo => {
                if let Some(reason) = &record.reason {
                    return Err(not_restorable(reason));
                }
                after
                    .ok_or_else(|| not_restorable("the state after the operation is unknown"))?
                    .state
            }
            Mode::Restore => {
                if let Some(reason) = incomplete(
                    self,
                    &State {
                        linked: Default::default(),
                        ..before.state.clone()
                    },
                    &current.state,
                ) {
                    return Err(not_restorable(&reason));
                }
                current.state.clone()
            }
        };
        let plan = apply::plan(self, &before, &after, &current, mode)?;
        Ok((id, current, plan))
    }

    /// Describes going back without doing it. Only GitXium's own cache is written.
    pub(crate) fn outline_return(&self, id: &str, undo: bool) -> Result<Outline> {
        let _guard = self.exclusive();
        let _lock = lock(self)?;
        let records = read(self)?;
        let (record, mode) = if undo {
            (self.undo_record(&records, Some(id))?, Mode::Undo)
        } else {
            (self.snapshot_record(&records, id)?, Mode::Restore)
        };
        let (_, current, plan) = self.plan_return(&records, record, mode)?;
        outline::describe(self, &records, record, &current.state, &plan, mode)
    }

    #[allow(clippy::too_many_arguments)]
    fn go_back(
        &self,
        lock: fs::File,
        records: &[Record],
        record: &Record,
        action: &str,
        target: &str,
        mode: Mode,
        expected: Option<&str>,
    ) -> Result<JournalEntry> {
        let (id, current, plan) = self.plan_return(records, record, mode)?;
        if let Some(expected) = expected
            && outline::digest(self, record, &plan)? != expected
        {
            return Err(GitError::stale("what this step would restore"));
        }
        let current = state::save(self, &id, None, current)?;
        let pending = self::record(self, lock, id.clone(), action, target, current)?;
        let submodules = self.submodules_to_follow(crate::submodule::original_action(&record.entry));
        let result = apply::apply(self, &plan);
        if let Some(before) = submodules.filter(|_| result.is_ok() && mode == Mode::Undo) {
            crate::submodule::follow_return(self, &before);
        }
        if result.is_ok() && mode == Mode::Undo {
            append(
                self,
                &Line::Undone {
                    id: record.entry.id.clone(),
                    by: Some(id.clone()),
                },
            )?;
            if action == "redo" {
                // The operation this undo reverted is in effect again
                for original in records
                    .iter()
                    .filter(|other| other.entry.undone_by.as_ref() == Some(&record.entry.id))
                {
                    append(
                        self,
                        &Line::Undone {
                            id: original.entry.id.clone(),
                            by: None,
                        },
                    )?;
                }
            }
        }
        let recorded = finish(self, pending, result.is_ok());
        result.map_err(|error| {
            let code = error.code;
            GitError::new(code, error.message).with_hint(format!(
                "The repository may be partly restored. The state before this attempt is saved as snapshot {id}."
            ))
        })?;
        recorded?;
        self.entry(&id)
    }
}
