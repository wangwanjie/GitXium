//! Commit history: streaming load, compact storage and in-memory search.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use crate::{
    content::{ContentSource, is_missing_object},
    diff::{UNCOUNTED, check_path, lossy, parse_changes, parse_entries},
    error::{ErrorCode, GitError, Result, was_repacked},
    model::{CommitDetail, DiffSource, FileChange, Oid, Signature},
    repo::{Repository, check_revision},
    runner::{Cancel, Git},
};

/// Enough rows to fill the first screen.
const FIRST_BATCH: usize = 200;
const BATCH: usize = 5000;
/// Filtering by path can take long between hits, so partial batches are delivered after this time.
const FLUSH_AFTER: Duration = Duration::from_millis(150);
/// All branches, tags and HEAD. Leaves out stashes, notes and our own snapshots; HEAD may not exist yet.
pub(crate) const ALL_REFS: &[&str] = &["--ignore-missing", "--branches", "--tags", "--remotes", "HEAD"];

/// How commits are sorted. A commit always comes before its parents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HistoryOrder {
    /// Keeps the commits of one line of work together.
    #[default]
    Topology,
    /// Newest first, whatever branch it is on.
    Date,
}

/// History query.
#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    /// Starting points; when empty, all branches, tags and HEAD, excluding internal snapshot refs.
    pub revisions: Vec<String>,
    /// Only history touching this path; follows renames for a single file.
    /// Commits keep their real parents, which may be missing from the result, so do not draw a graph for it.
    pub path: Option<String>,
    pub first_parent: bool,
    /// Treats a file as new where it was renamed, instead of continuing with its old name.
    pub no_follow: bool,
    pub order: HistoryOrder,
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
    /// Calls back in the order of the query: a fast first batch of about 200 commits, then about 5000 each. Stops when it returns `false`.
    ///
    /// Without a commit-graph file git has to read the whole history before it can print the first commit in
    /// topological order. The first batch therefore uses date order, which git prints at once, and the rest
    /// follows in topological order. Only wrong commit clocks can put a parent before its child in date order. If
    /// that happens within the first batch, everything uses topological order instead; a child dated older than the
    /// whole first batch cannot be noticed in time and is listed after its parent.
    pub fn history(
        &self,
        query: &HistoryQuery,
        cancel: &Cancel,
        on_batch: &mut dyn FnMut(Vec<Commit>) -> bool,
    ) -> Result<()> {
        for revision in &query.revisions {
            check_revision(revision)?;
        }
        let limit = query.limit.unwrap_or(usize::MAX);
        if limit == 0 {
            return Ok(());
        }
        let mut reader = CommitReader::default();
        if query.path.is_some() {
            let git = self.log_command(query, &[], query.limit)?.cancel(cancel);
            let result = unless_seen(on_batch, |on_batch| {
                reader.read(git.clone(), FIRST_BATCH, on_batch)
            });
            return self.empty_when_unborn(query, result);
        }

        let first = limit.min(FIRST_BATCH);
        let mut prefix = vec![];
        let git = self.log_command(query, &[], Some(first))?.cancel(cancel);
        let result = unless_seen(&mut |_| true, |_| {
            prefix.clear();
            reader.read(git.clone(), first, &mut |batch| {
                prefix.extend(batch);
                true
            })
        });
        self.empty_when_unborn(query, result)?;
        if prefix.is_empty() {
            return Ok(());
        }
        let ordered = is_topological(&prefix);
        let complete = prefix.len() < first || first == limit;
        let mut shown = HashSet::new();
        if ordered {
            if !complete {
                shown = prefix.iter().map(|commit| commit.id.clone()).collect();
            }
            if !on_batch(prefix) || complete {
                return Ok(());
            }
        }

        // Git otherwise flushes after every commit when writing to a pipe
        let order = match query.order {
            HistoryOrder::Topology => "--topo-order",
            HistoryOrder::Date => "--date-order",
        };
        let git = self
            .log_command(query, &[order], None)?
            .env("GIT_FLUSH", "0")
            .cancel(cancel);
        let size = if ordered { BATCH } else { FIRST_BATCH };
        unless_seen(on_batch, |on_batch| {
            reader.left = limit - shown.len();
            reader.skip.clone_from(&shown);
            reader.read(git.clone(), size, on_batch)
        })
    }

    /// Full commit information and its files, relative to the first parent.
    pub fn commit_detail(&self, revision: &str) -> Result<CommitDetail> {
        match self.commit_with(revision, &["--raw", "--numstat", "-z"], parse_changes) {
            Err(error) if self.is_offline() && is_missing_object(&error) => {
                self.commit_with(revision, &UNCOUNTED, parse_entries)
            }
            detail => detail,
        }
    }

    fn commit_with(
        &self,
        revision: &str,
        args: &[&str],
        parse: fn(&[u8]) -> Vec<FileChange>,
    ) -> Result<CommitDetail> {
        const FIELDS: usize = 10;
        let format = "%H%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%s%x00%b%x00";
        let output = self.show_command(revision, format, args, &[])?.run()?;
        let mut fields = output.stdout.splitn(FIELDS + 1, |byte| *byte == 0);
        let mut next = || lossy(fields.next().unwrap_or_default());
        let id = next();
        let parents = next().split_whitespace().map(str::to_owned).collect();
        let mut signature = || Signature {
            name: next(),
            email: next(),
            time: next().parse().unwrap_or(0),
        };
        let author = signature();
        let committer = signature();
        let subject = next();
        let body = next().trim_end().to_owned();
        Ok(CommitDetail {
            id,
            parents,
            author,
            committer,
            subject,
            body,
            files: parse(fields.next().unwrap_or_default()),
        })
    }

    /// Reads a file: `Staged` from the index, `Worktree` and `Unstaged` from disk, `Commit` from that commit, `Range` from `to`.
    /// Symbolic links yield their target, as git stores them.
    pub fn read_file(&self, source: &DiffSource, path: &str) -> Result<Vec<u8>> {
        check_path(path)?;
        let object = match source {
            DiffSource::Unstaged | DiffSource::Worktree => return self.read_worktree_file(path),
            DiffSource::Staged => format!(":0:{path}"),
            DiffSource::Commit { id: revision }
            | DiffSource::Range { to: revision, .. }
            | DiffSource::Restoring { id: revision } => {
                check_revision(revision)?;
                // `<revision>:<path>` must not be split at a colon inside the revision
                format!("{}:{path}", self.resolve(revision)?)
            }
            DiffSource::Local { .. } => match self.content_sides(source)?.1 {
                ContentSource::Worktree => return self.read_worktree_file(path),
                ContentSource::Index => format!(":0:{path}"),
                ContentSource::Commit { id } => format!("{id}:{path}"),
            },
        };
        let output = self.git().args(["cat-file", "blob", &object]).run();
        Ok(output
            .map_err(|mut error| {
                if error.message.contains("does not exist") || error.message.contains("but not in") {
                    error.code = ErrorCode::NotFound;
                }
                error
            })?
            .stdout)
    }

    fn read_worktree_file(&self, path: &str) -> Result<Vec<u8>> {
        let full = self.root().join(path);
        let read = || -> std::io::Result<Option<Vec<u8>>> {
            // A symbolic link among the parent folders could lead outside the repository
            let parent = dunce::canonicalize(full.parent().unwrap_or(self.root()))?;
            if !parent.starts_with(dunce::canonicalize(self.root())?) {
                return Ok(None);
            }
            // Behind a link is another file
            if crate::journal::blocker(self.root(), &crate::journal::Raw::from(path)).is_some() {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            if full.symlink_metadata()?.is_symlink() {
                let target = std::fs::read_link(&full)?;
                return Ok(Some(target.into_os_string().into_encoded_bytes()));
            }
            std::fs::read(&full).map(Some)
        };
        match read() {
            Ok(Some(data)) => Ok(data),
            Ok(None) => Err(GitError::invalid(format!("path leaves the worktree: {path:?}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(GitError::new(
                ErrorCode::NotFound,
                format!("file not found: {path}"),
            )
            .with_hint("The file may have been deleted or renamed.")),
            Err(error) => Err(error.into()),
        }
    }

    fn log_command(&self, query: &HistoryQuery, args: &[&str], limit: Option<usize>) -> Result<Git> {
        let mut git = self
            .git()
            .args(["--literal-pathspecs", "-c", "log.showSignature=false"])
            .args(["-c", "log.follow=false"])
            .args(["log", "-z", "--no-show-signature", "--encoding=UTF-8"])
            .arg("--format=%H %at %P%x00%an%x00%ae%x00%s")
            .args(args);
        if let Some(limit) = limit {
            git = git.arg(format!("--max-count={limit}"));
        }
        if query.first_parent {
            git = git.arg("--first-parent");
        }
        let path = query.path.as_deref().map(|path| path.trim_end_matches('/'));
        if let Some(path) = path {
            check_path(path)?;
            // Following renames only works for single files
            if !query.no_follow && !self.root().join(path).is_dir() {
                git = git.arg("--follow");
            }
        }
        git = if query.revisions.is_empty() {
            git.args(ALL_REFS)
        } else {
            git.args(&query.revisions)
        };
        git = git.arg("--");
        Ok(match path {
            Some(path) => git.arg(path),
            None => git,
        })
    }

    /// Asking for HEAD explicitly fails before the first commit, but an empty history is the right answer.
    fn empty_when_unborn(&self, query: &HistoryQuery, result: Result<()>) -> Result<()> {
        if result.is_err()
            && !query.revisions.is_empty()
            && query.revisions.iter().all(|revision| revision == "HEAD")
            && self.head_commit()?.is_none()
        {
            return Ok(());
        }
        result
    }
}

/// Reads a second time when a repack in the background got in the way, provided nothing was passed on yet.
fn unless_seen(
    on_batch: &mut dyn FnMut(Vec<Commit>) -> bool,
    mut read: impl FnMut(&mut dyn FnMut(Vec<Commit>) -> bool) -> Result<()>,
) -> Result<()> {
    let mut seen = false;
    let result = read(&mut |batch| {
        seen = true;
        on_batch(batch)
    });
    match result {
        Err(error) if !seen && was_repacked(&error.message) => read(on_batch),
        result => result,
    }
}

/// Parents must come after all their children.
fn is_topological(commits: &[Commit]) -> bool {
    let mut seen = HashSet::new();
    commits.iter().all(|commit| {
        seen.insert(commit.id.as_str());
        !commit.parents.iter().any(|parent| seen.contains(parent.as_str()))
    })
}

/// Turns `git log -z` output into batches.
struct CommitReader {
    /// Shared names and emails; a repository has far fewer people than commits.
    names: HashMap<Box<[u8]>, Arc<str>>,
    skip: HashSet<Oid>,
    left: usize,
}

impl Default for CommitReader {
    fn default() -> Self {
        Self {
            names: HashMap::new(),
            skip: HashSet::new(),
            left: usize::MAX,
        }
    }
}

impl CommitReader {
    fn intern(&mut self, name: &[u8]) -> Arc<str> {
        if let Some(name) = self.names.get(name) {
            return name.clone();
        }
        let shared: Arc<str> = String::from_utf8_lossy(name).into();
        self.names.insert(name.into(), shared.clone());
        shared
    }

    fn read(
        &mut self,
        git: Git,
        first_size: usize,
        on_batch: &mut dyn FnMut(Vec<Commit>) -> bool,
    ) -> Result<()> {
        let mut size = first_size;
        let mut batch = Vec::with_capacity(size.min(BATCH));
        let mut flushed = Instant::now();
        let mut stopped = false;
        let mut field = 0;
        let mut id = String::new();
        let mut parents = vec![];
        let mut time = 0;
        let mut author: Arc<str> = Arc::from("");
        let mut email = author.clone();
        // Four NUL-terminated fields per commit. The caller knows whether this may be repeated
        git.once().stream(0, |record| {
            match field {
                0 => {
                    let head = String::from_utf8_lossy(record);
                    let mut parts = head.split_ascii_whitespace();
                    id = parts.next().unwrap_or_default().to_owned();
                    time = parts.next().and_then(|part| part.parse().ok()).unwrap_or(0);
                    parents = parts.map(str::to_owned).collect();
                }
                1 => author = self.intern(record),
                2 => email = self.intern(record),
                _ => {
                    field = 0;
                    if self.skip.remove(&id) {
                        return true;
                    }
                    if batch.is_empty() {
                        // Do not count the time git needs before its first output
                        flushed = Instant::now();
                    }
                    batch.push(Commit {
                        id: std::mem::take(&mut id),
                        parents: std::mem::take(&mut parents),
                        author: author.clone(),
                        email: email.clone(),
                        time,
                        subject: lossy(record),
                    });
                    self.left -= 1;
                    if batch.len() >= size || flushed.elapsed() >= FLUSH_AFTER {
                        size = BATCH;
                        stopped = !on_batch(std::mem::replace(&mut batch, Vec::with_capacity(BATCH)));
                    }
                    stopped |= self.left == 0;
                    return !stopped;
                }
            }
            field += 1;
            true
        })?;
        // `left == 0` also stops the stream but still leaves a partial batch to deliver
        if !batch.is_empty() {
            on_batch(batch);
        }
        Ok(())
    }
}

/// Rows per segment. Full segments never change, so background searches can share them with the UI thread.
/// Small, so that filling one takes no large blocks: allocators keep those for later instead of returning them.
const SEGMENT: usize = 512;
/// Longest object ID in bytes (SHA-256).
const MAX_ID: usize = 32;
/// Longer subjects are cut in the store; this keeps text offsets within a segment in 32 bits.
const MAX_SUBJECT: usize = 64 * 1024;
const EMPTY: u32 = u32::MAX;
/// Marks a parent that is not in the store (yet); the other bits index `HistoryStore::missing`.
const MISSING: u32 = 1 << 31;

/// Object ID in binary, padded with zeros.
type RawId = [u8; MAX_ID];

#[derive(Debug, Clone, Default)]
struct Segment {
    ids: Vec<u8>,
    times: Vec<i64>,
    /// Index into `HistoryStore::people`.
    people: Vec<u32>,
    /// All subjects back to back, and where each one ends.
    text: String,
    ends: Vec<u32>,
}

impl Segment {
    fn len(&self) -> usize {
        self.times.len()
    }

    fn start(&self, row: usize) -> usize {
        if row == 0 { 0 } else { self.ends[row - 1] as usize }
    }

    fn subject(&self, row: usize) -> &str {
        &self.text[self.start(row)..self.ends[row] as usize]
    }

    fn shrink(&mut self) {
        self.ids.shrink_to_fit();
        self.times.shrink_to_fit();
        self.people.shrink_to_fit();
        self.text.shrink_to_fit();
        self.ends.shrink_to_fit();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Person {
    name: Arc<str>,
    email: Arc<str>,
}

/// Compact in-memory history for the UI: append in batches, read by row, look up by ID.
///
/// Costs about 50 bytes per commit plus the subject, against several hundred for `Vec<Commit>`.
#[derive(Debug, Default)]
pub struct HistoryStore {
    /// Bytes per object ID, set by the first commit.
    id_len: usize,
    len: usize,
    segments: Vec<Arc<Segment>>,
    people: Arc<Vec<Person>>,
    person_index: HashMap<Person, u32>,
    /// Parents of all rows back to back: a row number, or `MISSING` plus an index into `missing`.
    parents: Vec<u32>,
    parent_ends: Vec<u32>,
    /// Open addressing table of row numbers. IDs are hashes already, so their first bytes pick the slot.
    index: Vec<u32>,
    missing: Vec<RawId>,
    free_missing: Vec<u32>,
    /// Entries of `missing` by ID, with the positions in `parents` to fix once the commit arrives.
    waiting: HashMap<RawId, (u32, Vec<u32>)>,
}

/// Borrowed view of one row.
#[derive(Clone, Copy)]
pub struct CommitRow<'a> {
    store: &'a HistoryStore,
    segment: &'a Segment,
    row: usize,
}

impl<'a> CommitRow<'a> {
    fn local(&self) -> usize {
        self.row % SEGMENT
    }

    fn person(&self) -> &'a Person {
        &self.store.people[self.segment.people[self.local()] as usize]
    }

    pub fn id(&self) -> Oid {
        encode_id(self.store.id_bytes(self.row))
    }

    pub fn author(&self) -> &'a Arc<str> {
        &self.person().name
    }

    pub fn email(&self) -> &'a Arc<str> {
        &self.person().email
    }

    pub fn time(&self) -> i64 {
        self.segment.times[self.local()]
    }

    pub fn subject(&self) -> &'a str {
        self.segment.subject(self.local())
    }

    /// Whether the ID starts with these digits, without writing it out.
    pub fn id_starts_with(&self, digits: &str) -> bool {
        let id = self.store.id_bytes(self.row);
        digits.len() <= id.len() * 2
            && is_hex(digits)
            && digits.bytes().enumerate().all(|(at, digit)| {
                let byte = id[at / 2];
                nibble(digit) == if at % 2 == 0 { byte >> 4 } else { byte & 15 }
            })
    }

    pub fn is_merge(&self) -> bool {
        self.store.parent_slots(self.row).len() > 1
    }

    pub fn parents(&self) -> Vec<Oid> {
        self.store
            .parent_slots(self.row)
            .iter()
            .map(|slot| {
                if slot & MISSING == 0 {
                    encode_id(self.store.id_bytes(*slot as usize))
                } else {
                    let id = &self.store.missing[(slot & !MISSING) as usize];
                    encode_id(&id[..self.store.id_len])
                }
            })
            .collect()
    }

    /// Rows of the parents; `None` for parents that are not loaded.
    pub fn parent_rows(&self) -> impl Iterator<Item = Option<usize>> + 'a {
        self.store
            .parent_slots(self.row)
            .iter()
            .map(|slot| (slot & MISSING == 0).then_some(*slot as usize))
    }
}

impl HistoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes room for this many rows at once, instead of leaving outgrown blocks behind on the way.
    pub fn with_capacity(rows: usize) -> Self {
        let index = (rows * 4).div_ceil(3).next_power_of_two().max(1024);
        Self {
            segments: Vec::with_capacity(rows.div_ceil(SEGMENT)),
            parents: Vec::with_capacity(rows + rows / 4),
            parent_ends: Vec::with_capacity(rows),
            index: vec![EMPTY; index],
            ..Self::default()
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Appends a batch, usually straight from `Repository::history`. IDs must be hexadecimal and unique.
    pub fn extend(&mut self, commits: impl IntoIterator<Item = Commit>) {
        for commit in commits {
            self.push(&commit);
        }
    }

    pub fn push(&mut self, commit: &Commit) {
        if self.id_len == 0 {
            self.id_len = (commit.id.len() / 2).min(MAX_ID);
        }
        let id = decode_id(&commit.id);
        let row = self.len;
        debug_assert!(row < MISSING as usize, "too many commits");
        self.reserve_index();

        let person = self.person(commit);
        if row.is_multiple_of(SEGMENT) {
            if let Some(full) = self.segments.last_mut() {
                Arc::make_mut(full).shrink();
            }
            self.segments.push(Arc::default());
        }
        let last = self.segments.len() - 1;
        // Copies the segment only while a searcher still holds it
        let segment = Arc::make_mut(&mut self.segments[last]);
        segment.ids.extend_from_slice(&id[..self.id_len]);
        segment.times.push(commit.time);
        segment.people.push(person);
        let cut = commit.subject.floor_char_boundary(MAX_SUBJECT);
        segment.text.push_str(&commit.subject[..cut]);
        segment.ends.push(segment.text.len() as u32);
        self.len += 1;
        self.insert_index(row as u32, &id);

        if let Some((entry, positions)) = self.waiting.remove(&id) {
            for position in positions {
                self.parents[position as usize] = row as u32;
            }
            self.free_missing.push(entry);
        }
        for parent in &commit.parents {
            let slot = self.parent_slot(&decode_id(parent));
            self.parents.push(slot);
        }
        self.parent_ends.push(self.parents.len() as u32);
    }

    /// An owned copy of a row.
    pub fn get(&self, row: usize) -> Option<Commit> {
        let row = self.row(row)?;
        Some(Commit {
            id: row.id(),
            parents: row.parents(),
            author: row.author().clone(),
            email: row.email().clone(),
            time: row.time(),
            subject: row.subject().to_owned(),
        })
    }

    pub fn row(&self, row: usize) -> Option<CommitRow<'_>> {
        if row >= self.len {
            return None;
        }
        Some(CommitRow {
            store: self,
            segment: &self.segments[row / SEGMENT],
            row,
        })
    }

    pub fn iter(&self) -> impl Iterator<Item = CommitRow<'_>> {
        (0..self.len).filter_map(|row| self.row(row))
    }

    /// Gives back spare room once nothing more is added.
    pub fn shrink_to_fit(&mut self) {
        if let Some(last) = self.segments.last_mut() {
            Arc::make_mut(last).shrink();
        }
        self.segments.shrink_to_fit();
        self.parents.shrink_to_fit();
        self.parent_ends.shrink_to_fit();
        self.missing.shrink_to_fit();
        self.free_missing.shrink_to_fit();
    }

    /// Row of a full commit ID.
    pub fn find(&self, id: &str) -> Option<usize> {
        if id.len() != self.id_len * 2 || !is_hex(id) {
            return None;
        }
        self.find_raw(&decode_id(id))
    }

    /// A cheap snapshot that can be searched on another thread while this store keeps growing.
    pub fn searcher(&self) -> HistorySearcher {
        HistorySearcher {
            id_len: self.id_len,
            segments: self.segments.clone(),
            people: self.people.clone(),
        }
    }

    /// Searches on several threads; see [`HistorySearcher::search`].
    pub fn search(&self, text: &str, cancel: &Cancel) -> Vec<usize> {
        self.searcher().search(text, cancel)
    }

    /// Approximate heap usage in bytes.
    pub fn memory_usage(&self) -> usize {
        fn bytes<T>(vec: &Vec<T>) -> usize {
            vec.capacity() * size_of::<T>()
        }
        let segments: usize = self
            .segments
            .iter()
            .map(|segment| {
                bytes(&segment.ids)
                    + bytes(&segment.times)
                    + bytes(&segment.people)
                    + bytes(&segment.ends)
                    + segment.text.capacity()
            })
            .sum();
        let people: usize = self
            .people
            .iter()
            .map(|person| 3 * size_of::<Person>() + person.name.len() + person.email.len())
            .sum();
        segments
            + people
            + bytes(&self.parents)
            + bytes(&self.parent_ends)
            + bytes(&self.index)
            + bytes(&self.missing)
            + bytes(&self.free_missing)
            + self.waiting.capacity() * (size_of::<RawId>() + 40)
    }

    fn person(&mut self, commit: &Commit) -> u32 {
        let person = Person {
            name: commit.author.clone(),
            email: commit.email.clone(),
        };
        if let Some(index) = self.person_index.get(&person) {
            return *index;
        }
        let index = self.people.len() as u32;
        Arc::make_mut(&mut self.people).push(person.clone());
        self.person_index.insert(person, index);
        index
    }

    fn parent_slot(&mut self, id: &RawId) -> u32 {
        if let Some(row) = self.find_raw(id) {
            return row as u32;
        }
        let position = self.parents.len() as u32;
        let (missing, free) = (&mut self.missing, &mut self.free_missing);
        let (entry, positions) = self.waiting.entry(*id).or_insert_with(|| {
            let entry = free.pop().unwrap_or_else(|| {
                missing.push(*id);
                missing.len() as u32 - 1
            });
            missing[entry as usize] = *id;
            (entry, vec![])
        });
        positions.push(position);
        MISSING | *entry
    }

    fn parent_slots(&self, row: usize) -> &[u32] {
        let start = if row == 0 { 0 } else { self.parent_ends[row - 1] };
        &self.parents[start as usize..self.parent_ends[row] as usize]
    }

    fn id_bytes(&self, row: usize) -> &[u8] {
        let start = row % SEGMENT * self.id_len;
        &self.segments[row / SEGMENT].ids[start..start + self.id_len]
    }

    fn slot(&self, id: &[u8]) -> usize {
        let mut head = [0; 8];
        let len = id.len().min(8);
        head[..len].copy_from_slice(&id[..len]);
        u64::from_le_bytes(head) as usize & (self.index.len() - 1)
    }

    fn find_raw(&self, id: &RawId) -> Option<usize> {
        if self.index.is_empty() {
            return None;
        }
        let id = &id[..self.id_len];
        let mut slot = self.slot(id);
        loop {
            let row = self.index[slot];
            if row == EMPTY {
                return None;
            }
            if self.id_bytes(row as usize) == id {
                return Some(row as usize);
            }
            slot = (slot + 1) & (self.index.len() - 1);
        }
    }

    fn insert_index(&mut self, row: u32, id: &[u8]) {
        let mut slot = self.slot(&id[..self.id_len]);
        while self.index[slot] != EMPTY {
            slot = (slot + 1) & (self.index.len() - 1);
        }
        self.index[slot] = row;
    }

    /// Keeps the table at most three quarters full.
    fn reserve_index(&mut self) {
        if (self.len + 1) * 4 <= self.index.len() * 3 {
            return;
        }
        let size = (self.index.len() * 2).max(1024);
        self.index = vec![EMPTY; size];
        for row in 0..self.len {
            let mut id = [0; MAX_ID];
            id[..self.id_len].copy_from_slice(self.id_bytes(row));
            self.insert_index(row as u32, &id);
        }
    }
}

fn is_hex(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn nibble(byte: u8) -> u8 {
    match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => 0,
    }
}

fn decode_id(text: &str) -> RawId {
    let mut id = [0; MAX_ID];
    for (byte, pair) in id.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = nibble(pair[0]) << 4 | nibble(pair[1]);
    }
    id
}

fn encode_id(id: &[u8]) -> Oid {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(id.len() * 2);
    for byte in id {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 15)]));
    }
    text
}

/// Immutable view of a `HistoryStore` for searching in the background.
#[derive(Debug, Clone)]
pub struct HistorySearcher {
    id_len: usize,
    segments: Vec<Arc<Segment>>,
    people: Arc<Vec<Person>>,
}

impl HistorySearcher {
    /// Finds rows whose subject, author or email contains the text, ignoring case, or whose ID starts with it
    /// (at least 4 digits). Rows are ascending. Blank text matches nothing; a cancelled search returns what it has.
    pub fn search(&self, text: &str, cancel: &Cancel) -> Vec<usize> {
        let text = text.trim();
        if text.is_empty() {
            return vec![];
        }
        let needle = Needle::new(text);
        let people: Vec<bool> = self
            .people
            .iter()
            .map(|person| needle.matches(&person.name) || needle.matches(&person.email))
            .collect();
        let query = Query {
            id_len: self.id_len,
            needle: &needle,
            any_person: people.contains(&true),
            people: &people,
            prefix: IdPrefix::parse(text, self.id_len),
        };
        let next = AtomicUsize::new(0);
        let work = || {
            let mut found = vec![];
            while !cancel.is_cancelled() {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(segment) = self.segments.get(index) else {
                    break;
                };
                let rows = query.search_segment(segment, index * SEGMENT);
                if !rows.is_empty() {
                    found.push(rows);
                }
            }
            found
        };
        let workers = thread::available_parallelism()
            .map_or(4, usize::from)
            .min(self.segments.len());
        let mut found = if workers <= 1 {
            work()
        } else {
            thread::scope(|scope| {
                let handles: Vec<_> = (0..workers).map(|_| scope.spawn(work)).collect();
                handles
                    .into_iter()
                    .flat_map(|handle| match handle.join() {
                        Ok(found) => found,
                        Err(panic) => std::panic::resume_unwind(panic),
                    })
                    .collect()
            })
        };
        // Every list is non-empty and covers its own segment
        found.sort_unstable_by_key(|rows| rows[0]);
        found.concat()
    }
}

struct Query<'a> {
    id_len: usize,
    needle: &'a Needle,
    people: &'a [bool],
    any_person: bool,
    prefix: Option<IdPrefix>,
}

impl Query<'_> {
    fn search_segment(&self, segment: &Segment, first_row: usize) -> Vec<usize> {
        let mut hits = vec![false; segment.len()];
        self.needle.search_subjects(segment, &mut hits);
        if self.any_person {
            for (hit, person) in hits.iter_mut().zip(&segment.people) {
                *hit |= self.people[*person as usize];
            }
        }
        if let Some(prefix) = &self.prefix {
            for (hit, id) in hits.iter_mut().zip(segment.ids.chunks_exact(self.id_len)) {
                *hit |= prefix.matches(id);
            }
        }
        hits.iter()
            .enumerate()
            .filter_map(|(row, hit)| hit.then_some(first_row + row))
            .collect()
    }
}

struct IdPrefix {
    bytes: Vec<u8>,
    /// The last digit when their number is odd.
    half: Option<u8>,
}

impl IdPrefix {
    fn parse(text: &str, id_len: usize) -> Option<Self> {
        // Shorter words such as `add` would match far too many IDs; git also requires 4 digits
        if text.len() < 4 || text.len() > id_len * 2 || !is_hex(text) {
            return None;
        }
        Some(Self {
            bytes: decode_id(text)[..text.len() / 2].to_vec(),
            half: (text.len() % 2 == 1).then(|| nibble(text.as_bytes()[text.len() - 1])),
        })
    }

    fn matches(&self, id: &[u8]) -> bool {
        id.starts_with(&self.bytes) && self.half.is_none_or(|half| id[self.bytes.len()] >> 4 == half)
    }
}

/// Search text prepared for case-insensitive matching.
enum Needle {
    /// Only ASCII letters have case, so bytes can be compared directly. Covers English and Chinese.
    Bytes {
        text: Vec<u8>,
        /// Position of the byte that is probably rarest in the haystack, in both cases.
        pivot: usize,
        lower: u8,
        upper: u8,
    },
    /// Contains other letters with case, such as `É` or `Я`; every haystack must be lowercased.
    Unicode(String),
}

impl Needle {
    fn new(text: &str) -> Self {
        let cased = |c: char| !c.is_ascii() && (!c.to_lowercase().eq([c]) || !c.to_uppercase().eq([c]));
        if text.chars().any(cased) {
            return Self::Unicode(text.to_lowercase());
        }
        let bytes = text.as_bytes().to_vec();
        let pivot = (0..bytes.len()).max_by_key(|at| rarity(bytes[*at])).unwrap_or(0);
        Self::Bytes {
            pivot,
            lower: bytes[pivot].to_ascii_lowercase(),
            upper: bytes[pivot].to_ascii_uppercase(),
            text: bytes,
        }
    }

    fn matches(&self, text: &str) -> bool {
        match self {
            Self::Bytes { .. } => self.find(text.as_bytes(), 0).is_some(),
            Self::Unicode(needle) => text.to_lowercase().contains(needle.as_str()),
        }
    }

    /// Next match at or after `from`; byte matching only.
    fn find(&self, haystack: &[u8], from: usize) -> Option<usize> {
        let Self::Bytes {
            text,
            pivot,
            lower,
            upper,
        } = self
        else {
            return None;
        };
        let mut at = from + pivot;
        while at < haystack.len() {
            let rest = &haystack[at..];
            at += if lower == upper {
                memchr::memchr(*lower, rest)?
            } else {
                memchr::memchr2(*lower, *upper, rest)?
            };
            let start = at - pivot;
            if haystack
                .get(start..start + text.len())?
                .eq_ignore_ascii_case(text)
            {
                return Some(start);
            }
            at += 1;
        }
        None
    }

    fn search_subjects(&self, segment: &Segment, hits: &mut [bool]) {
        let Self::Bytes { text, .. } = self else {
            for (row, hit) in hits.iter_mut().enumerate() {
                *hit = self.matches(segment.subject(row));
            }
            return;
        };
        // Scan all subjects as one text, which is much faster than starting over for every row
        let haystack = segment.text.as_bytes();
        let mut from = 0;
        while let Some(start) = self.find(haystack, from) {
            let row = segment.ends.partition_point(|end| *end as usize <= start);
            let end = segment.ends[row] as usize;
            if start + text.len() <= end {
                hits[row] = true;
                from = end;
            } else {
                // The match runs into the next subject
                from = start + 1;
            }
        }
    }
}

/// Higher means rarer in typical commit subjects.
fn rarity(byte: u8) -> usize {
    const COMMON: &[u8] = b" etaoinrsdlcumpfhgbvwykxjqz";
    match byte {
        // Lead bytes repeat across most Chinese characters, continuation bytes vary
        0xc0.. => 10,
        0x80..0xc0 => 30,
        _ => COMMON
            .iter()
            .position(|common| *common == byte.to_ascii_lowercase())
            .unwrap_or(20),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{graph::tests::random, testing::TestRepo};

    fn load(repo: &Repository, query: &HistoryQuery) -> Vec<Commit> {
        let mut commits = vec![];
        repo.history(query, &Cancel::new(), &mut |batch| {
            assert!(!batch.is_empty());
            commits.extend(batch);
            true
        })
        .unwrap();
        commits
    }

    fn subjects(commits: &[Commit]) -> Vec<&str> {
        commits.iter().map(|commit| commit.subject.as_str()).collect()
    }

    /// Imports commits given as `(time, parents)`, oldest first; parents are indices into the list.
    fn import(repo: &TestRepo, commits: &[(i64, Vec<usize>)]) {
        let mut stream = String::new();
        let parents: HashSet<_> = commits.iter().flat_map(|(_, parents)| parents).collect();
        for (index, (time, _)) in commits.iter().enumerate() {
            // Only commits without children need a branch of their own to stay reachable
            let branch = if parents.contains(&index) {
                "main".into()
            } else {
                format!("tip{index}")
            };
            let parents = &commits[index].1;
            stream += &format!(
                "commit refs/heads/{branch}\nmark :{}\ncommitter 作者{} <a{}@x.com> {time} +0800\n",
                index + 1,
                index % 7,
                index % 7
            );
            let subject = format!("commit {index}");
            stream += &format!("data {}\n{subject}\n", subject.len());
            for (at, parent) in parents.iter().enumerate() {
                let verb = if at == 0 { "from" } else { "merge" };
                stream += &format!("{verb} :{}\n", parent + 1);
            }
            stream += "\n";
        }
        repo.repo
            .git()
            .writes()
            .args(["fast-import", "--quiet"])
            .stdin(stream)
            .run()
            .unwrap();
    }

    #[test]
    fn empty_repository_has_no_history() {
        let repo = TestRepo::new();
        assert!(load(&repo.repo, &HistoryQuery::default()).is_empty());
        let head = HistoryQuery {
            revisions: vec!["HEAD".into()],
            ..HistoryQuery::default()
        };
        assert!(load(&repo.repo, &head).is_empty());
        let missing = HistoryQuery {
            revisions: vec!["nope".into()],
            ..HistoryQuery::default()
        };
        let error = repo
            .repo
            .history(&missing, &Cancel::new(), &mut |_| true)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
    }

    #[test]
    fn fields_and_shared_names() {
        let repo = TestRepo::new();
        let one = repo.commit("a", "1", "第一次 \"引号\"\n\nbody");
        let two = repo.commit("a", "2", "two\nlines");
        repo.git(&["commit", "-q", "--allow-empty", "--allow-empty-message", "-m", ""]);
        let commits = load(&repo.repo, &HistoryQuery::default());
        assert_eq!(subjects(&commits), ["", "two lines", "第一次 \"引号\""]);
        assert_eq!(commits[1].id, two);
        assert_eq!(commits[1].parents, [one]);
        assert_eq!(&*commits[1].author, "测试者");
        assert_eq!(&*commits[1].email, "test@example.com");
        assert!(commits[1].time > 1_600_000_000);
        assert!(Arc::ptr_eq(&commits[0].author, &commits[2].author));
    }

    #[test]
    fn covers_all_refs_except_internal_ones() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "base");
        for (name, reference) in [
            ("branch", "refs/heads/x"),
            ("tag", "refs/tags/t"),
            ("remote", "refs/remotes/o/x"),
            ("snapshot", "refs/gitxium/snapshots/1"),
            ("note", "refs/notes/commits"),
        ] {
            let id = repo.git(&["commit-tree", "-p", "HEAD", "-m", name, "HEAD^{tree}"]);
            repo.git(&["update-ref", reference, &id]);
        }
        repo.write("a", "stashed");
        repo.git(&["stash", "push", "-q"]);
        repo.git(&["checkout", "-q", "--detach"]);
        repo.commit("a", "2", "detached");
        let commits = load(&repo.repo, &HistoryQuery::default());
        let mut names = subjects(&commits);
        names.sort_unstable();
        assert_eq!(names, ["base", "branch", "detached", "remote", "tag"]);
    }

    #[test]
    fn large_history_is_complete_and_topological() {
        let mut next = random(11);
        let commits: Vec<_> = (0..12_000usize)
            .map(|index| {
                let count = if index == 0 {
                    0
                } else {
                    1 + usize::from(next(5) == 0)
                };
                let mut parents: Vec<_> = (0..count).map(|_| index - 1 - next(index.min(8))).collect();
                parents.dedup();
                (1_600_000_000 + index as i64, parents)
            })
            .collect();
        let repo = TestRepo::new();
        import(&repo, &commits);
        let mut sizes = vec![];
        let mut all = vec![];
        repo.repo
            .history(&HistoryQuery::default(), &Cancel::new(), &mut |batch| {
                sizes.push(batch.len());
                all.extend(batch);
                true
            })
            .unwrap();
        assert_eq!(sizes[0], FIRST_BATCH);
        assert_eq!(all.len(), commits.len());
        assert_eq!(
            all.iter().map(|commit| &commit.id).collect::<HashSet<_>>().len(),
            all.len()
        );
        assert!(is_topological(&all));
        assert_eq!(all[0].subject, "commit 11999");
        for limit in [1, 199, 200, 201, 7000] {
            let query = HistoryQuery {
                limit: Some(limit),
                ..HistoryQuery::default()
            };
            assert_eq!(load(&repo.repo, &query), all[..limit]);
        }
    }

    #[test]
    fn wrong_clocks_do_not_break_the_order() {
        // A straight line, plus a second child of commit 590 that claims to be older by the given time
        for (skew, noticed) in [(30, true), (10_000_000, false)] {
            let time = 1_600_000_000;
            let mut commits: Vec<_> = (0..600usize)
                .map(|index| (time + index as i64, index.checked_sub(1).into_iter().collect()))
                .collect();
            commits.push((time + 590 - skew, vec![590]));
            let repo = TestRepo::new();
            import(&repo, &commits);
            let all = load(&repo.repo, &HistoryQuery::default());
            let unique: HashSet<_> = all.iter().map(|commit| &commit.id).collect();
            assert_eq!((all.len(), unique.len()), (601, 601));
            assert_eq!(is_topological(&all), noticed);
        }
    }

    #[test]
    fn path_history_follows_renames() {
        let repo = TestRepo::new();
        repo.commit("dir/old[1]", "1\n2\n3\n", "create");
        repo.commit("other", "x", "unrelated");
        repo.git(&["mv", "dir/old[1]", "dir/新 名"]);
        repo.git(&["commit", "-qm", "rename"]);
        repo.commit("dir/新 名", "1\n2\n3\n4\n", "edit");
        let query = |path: &str| HistoryQuery {
            path: Some(path.into()),
            ..HistoryQuery::default()
        };
        let file = load(&repo.repo, &query("dir/新 名"));
        assert_eq!(subjects(&file), ["edit", "rename", "create"]);
        let folder = load(&repo.repo, &query("dir/"));
        assert_eq!(subjects(&folder), ["edit", "rename", "create"]);
        assert!(load(&repo.repo, &query("dir/*")).is_empty());
    }

    #[test]
    fn orders_differ_only_beyond_the_first_batch() {
        let repo = TestRepo::new();
        // Two lines of work in parallel, whose commits alternate in time
        let count = 700;
        let commits: Vec<(i64, Vec<usize>)> = (0..count)
            .map(|ix| (ix as i64, if ix < 2 { vec![] } else { vec![ix - 2] }))
            .chain([(count as i64, vec![count - 1, count - 2])])
            .collect();
        import(&repo, &commits);
        let read = |order| {
            let query = HistoryQuery {
                order,
                ..HistoryQuery::default()
            };
            let commits = load(&repo.repo, &query);
            assert_eq!(commits.len(), count + 1);
            assert!(is_topological(&commits));
            commits
        };
        let by_date = read(HistoryOrder::Date);
        assert!(by_date.windows(2).all(|pair| pair[0].time >= pair[1].time));
        let by_line = read(HistoryOrder::Topology);
        assert_ne!(by_date, by_line);
        assert_eq!(by_date[..200], by_line[..200]);
    }

    #[test]
    fn first_parent_stopping_and_cancelling() {
        let repo = TestRepo::new();
        repo.commit("a", "1", "base");
        repo.git(&["checkout", "-qb", "side"]);
        repo.commit("b", "1", "side");
        repo.git(&["checkout", "-q", "main"]);
        repo.git(&["merge", "-q", "--no-ff", "-m", "merge", "side"]);
        let query = HistoryQuery {
            revisions: vec!["main".into()],
            first_parent: true,
            ..HistoryQuery::default()
        };
        assert_eq!(subjects(&load(&repo.repo, &query)), ["merge", "base"]);
        let cancel = Cancel::new();
        cancel.cancel();
        let error = repo
            .repo
            .history(&HistoryQuery::default(), &cancel, &mut |_| true)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Cancelled);
        let bad = HistoryQuery {
            revisions: vec!["--all".into()],
            ..HistoryQuery::default()
        };
        let error = repo
            .repo
            .history(&bad, &Cancel::new(), &mut |_| true)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn callback_can_stop_a_long_history() {
        let commits: Vec<_> = (0..6000usize)
            .map(|index| {
                (
                    1_600_000_000 + index as i64,
                    index.checked_sub(1).into_iter().collect(),
                )
            })
            .collect();
        let repo = TestRepo::new();
        import(&repo, &commits);
        for stop_after in [1, 2] {
            let mut calls = 0;
            repo.repo
                .history(&HistoryQuery::default(), &Cancel::new(), &mut |_| {
                    calls += 1;
                    calls < stop_after
                })
                .unwrap();
            assert_eq!(calls, stop_after);
        }
    }

    #[test]
    fn commit_details() {
        let repo = TestRepo::new();
        let root = repo.commit("a 'b'", "1\n", "标题\n\n正文 1\n\n正文 2");
        let detail = repo.repo.commit_detail("HEAD").unwrap();
        assert_eq!(detail.id, root);
        assert!(detail.parents.is_empty());
        assert_eq!(
            (detail.subject.as_str(), detail.body.as_str()),
            ("标题", "正文 1\n\n正文 2")
        );
        assert_eq!(detail.author.name, "测试者");
        assert_eq!(detail.committer.email, "test@example.com");
        assert_eq!(
            (detail.files[0].path.as_str(), detail.files[0].additions),
            ("a 'b'", Some(1))
        );
        repo.git(&["tag", "-a", "v1", "-m", "tag message"]);
        assert_eq!(repo.repo.commit_detail("v1").unwrap().subject, "标题");
        repo.git(&["commit", "-q", "--allow-empty", "-m", "empty"]);
        let empty = repo.repo.commit_detail("HEAD").unwrap();
        assert_eq!((empty.subject.as_str(), empty.body.as_str()), ("empty", ""));
        assert_eq!(empty.parents, [root]);
        assert!(empty.files.is_empty());
        assert_eq!(
            repo.repo.commit_detail("nope").unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[test]
    fn reads_files_from_every_source() {
        let repo = TestRepo::new();
        repo.commit("d/文 件", "one", "one");
        repo.commit("d/文 件", "two", "two");
        repo.write("d/文 件", "three");
        repo.git(&["add", "-A"]);
        repo.write("d/文 件", b"\xff\0");
        let read = |source| repo.repo.read_file(&source, "d/文 件").unwrap();
        assert_eq!(read(DiffSource::Commit { id: "HEAD~1".into() }), b"one");
        let range = DiffSource::Range {
            from: "HEAD~1".into(),
            to: "HEAD".into(),
            three_dot: true,
        };
        assert_eq!(read(range), b"two");
        assert_eq!(read(DiffSource::Staged), b"three");
        assert_eq!(read(DiffSource::Unstaged), b"\xff\0");
        for source in [
            DiffSource::Staged,
            DiffSource::Worktree,
            DiffSource::Commit { id: "HEAD".into() },
        ] {
            assert_eq!(
                repo.repo.read_file(&source, "nope").unwrap_err().code,
                ErrorCode::NotFound
            );
            for path in ["../x", "/etc/passwd", ".git/config", ""] {
                assert_eq!(
                    repo.repo.read_file(&source, path).unwrap_err().code,
                    ErrorCode::InvalidArgument
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_do_not_leave_the_worktree() {
        let repo = TestRepo::new();
        std::fs::write(repo.sibling("secret"), "secret").unwrap();
        std::os::unix::fs::symlink("../secret", repo.path().join("link")).unwrap();
        std::os::unix::fs::symlink("..", repo.path().join("up")).unwrap();
        assert_eq!(
            repo.repo.read_file(&DiffSource::Worktree, "link").unwrap(),
            b"../secret"
        );
        let error = repo
            .repo
            .read_file(&DiffSource::Worktree, "up/secret")
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    fn sample(index: usize, parents: &[usize], subject: &str) -> Commit {
        // Spread the leading digits like real hashes
        let id = |index: usize| {
            let spread = (index as u64 + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
            format!("{spread:016x}{index:024x}")
        };
        Commit {
            id: id(index),
            parents: parents.iter().map(|parent| id(*parent)).collect(),
            author: format!("Author {}", index % 3).into(),
            email: format!("a{}@Example.com", index % 3).into(),
            time: index as i64,
            subject: subject.to_owned(),
        }
    }

    #[test]
    fn store_returns_exactly_what_was_added() {
        let mut next = random(5);
        let commits: Vec<_> = (0..10_000usize)
            .map(|index| {
                let parents: Vec<_> = (0..next(4)).map(|_| index + 1 + next(50)).collect();
                sample(index, &parents, &"标题 x".repeat(next(4)))
            })
            .collect();
        let mut store = HistoryStore::new();
        assert!(store.is_empty() && store.get(0).is_none() && store.find("00").is_none());
        for batch in commits.chunks(777) {
            store.extend(batch.iter().cloned());
            // Parents must read back correctly even before they arrive
            let last = store.len() - 1;
            assert_eq!(store.get(last).as_ref(), Some(&commits[last]));
        }
        assert_eq!(store.len(), commits.len());
        for (row, commit) in commits.iter().enumerate() {
            assert_eq!(store.get(row).as_ref(), Some(commit));
            assert_eq!(store.find(&commit.id), Some(row));
            let expected: Vec<_> = commit.parents.iter().map(|id| store.find(id)).collect();
            assert_eq!(
                store.row(row).unwrap().parent_rows().collect::<Vec<_>>(),
                expected
            );
        }
        assert_eq!(store.find(&"f".repeat(40)), None);
        assert_eq!(store.find("zz"), None);
        assert!(store.memory_usage() / store.len() < 120);
    }

    #[test]
    fn store_supports_sha256() {
        let mut store = HistoryStore::new();
        let mut commit = sample(0, &[], "x");
        commit.id = "ab".repeat(32);
        commit.parents = vec!["cd".repeat(32)];
        store.push(&commit);
        assert_eq!(store.get(0), Some(commit));
        assert_eq!(store.find(&"ab".repeat(32)), Some(0));
    }

    #[test]
    fn search_covers_all_fields() {
        let mut store = HistoryStore::new();
        let subjects = [
            "Fix LOGIN bug",
            "修复登录问题",
            "ab",
            "cd",
            "Été à Paris",
            "ДОБАВИТЬ",
            "",
        ];
        store.extend(
            subjects
                .iter()
                .enumerate()
                .map(|(index, subject)| sample(index, &[], subject)),
        );
        let search = |text: &str| store.search(text, &Cancel::new());
        assert_eq!(search("login"), [0]);
        assert_eq!(search("  Login BUG "), [0]);
        assert_eq!(search("登录"), [1]);
        // Neither matches across neighbouring subjects nor inside characters
        assert_eq!(search("bc"), [0usize; 0]);
        assert_eq!(search("abcd"), [0usize; 0]);
        assert_eq!(search("cd"), [3]);
        assert_eq!(search("été"), [4]);
        assert_eq!(search("добав"), [5]);
        assert_eq!(search("author 1"), [1, 4]);
        assert_eq!(search("A2@example"), [2, 5]);
        let id = store.row(3).unwrap().id();
        for length in [4, 5, 11, 39, 40] {
            assert_eq!(search(&id[..length].to_uppercase()), [3]);
        }
        assert!(search(&id[..3]).is_empty());
        assert!(search("  ").is_empty());
        assert!(HistoryStore::new().search("x", &Cancel::new()).is_empty());
    }

    #[test]
    fn search_agrees_with_a_simple_scan() {
        let mut next = random(3);
        let words = ["Fix", "fix", "修复", "登", "登录", "ab", "AB", " ", "é", "É", "x"];
        let commits: Vec<_> = (0..9000usize)
            .map(|index| {
                let subject: String = (0..next(6)).map(|_| words[next(words.len())]).collect();
                let mut commit = sample(index, &[], &subject);
                commit.author = "-".into();
                commit.email = "-".into();
                commit
            })
            .collect();
        let mut store = HistoryStore::new();
        store.extend(commits.iter().cloned());
        for text in ["fix", "FIXfix", "登录", "复登", "bA", "é", "xÉ", "abfix", "x"] {
            let expected: Vec<_> = (0..commits.len())
                .filter(|row| {
                    commits[*row]
                        .subject
                        .to_lowercase()
                        .contains(&text.to_lowercase())
                })
                .collect();
            assert!(!expected.is_empty());
            assert_eq!(store.search(text, &Cancel::new()), expected, "{text}");
        }
    }

    #[test]
    fn searcher_is_a_stable_snapshot() {
        let mut store = HistoryStore::new();
        store.push(&sample(0, &[1], "one"));
        let searcher = store.searcher();
        store.push(&sample(1, &[], "one"));
        assert_eq!(searcher.search("one", &Cancel::new()), [0]);
        assert_eq!(store.search("one", &Cancel::new()), [0, 1]);
        let cancel = Cancel::new();
        cancel.cancel();
        assert!(store.search("one", &cancel).is_empty());
    }
}
