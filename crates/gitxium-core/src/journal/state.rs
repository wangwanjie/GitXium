//! Captures and loads the complete repository state.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::{
    REFS,
    files::{self, Index, IndexKey, index_key, uses_reftable},
    joined,
    known::{Known, Tips},
    raw::{Raw, nul_split, pairs},
    shadow::Shadow,
};
use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
};

/// Ref namespaces that belong to the user. Internal snapshot refs are left out on purpose.
pub(super) const NAMESPACES: [&str; 9] = [
    "refs/heads",
    "refs/tags",
    "refs/remotes",
    "refs/notes",
    "refs/replace",
    "refs/stash",
    "refs/bisect",
    "refs/rewritten",
    "refs/worktree",
];

/// From this many tips on, snapshots share a commit that has them as parents.
const MANY_TIPS: usize = if cfg!(test) { 4 } else { 500 };

/// Files and directories in the git directory that describe an unfinished merge, rebase, cherry-pick or similar.
const ONGOING: [&str; 20] = [
    "MERGE_HEAD",
    "MERGE_MSG",
    "MERGE_MODE",
    "MERGE_RR",
    "MERGE_AUTOSTASH",
    "SQUASH_MSG",
    "AUTO_MERGE",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "REBASE_HEAD",
    "BISECT_START",
    "BISECT_LOG",
    "BISECT_TERMS",
    "BISECT_NAMES",
    "BISECT_EXPECTED_REV",
    "BISECT_ANCESTORS_OK",
    "BISECT_FIRST_PARENT",
    "sequencer",
    "rebase-merge",
    "rebase-apply",
];

/// Files in the git directory that say which part of the repository is checked out.
const SPARSE: [&str; 2] = ["info/sparse-checkout", "config.worktree"];

/// With reftable these live in the ref database instead of files.
const ROOT_REFS: [&str; 4] = ["AUTO_MERGE", "CHERRY_PICK_HEAD", "REVERT_HEAD", "REBASE_HEAD"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Stamp {
    pub size: u64,
    /// Nanoseconds since the Unix epoch.
    pub modified: u64,
}

pub(super) type Omitted = BTreeMap<Raw, Stamp>;

/// An index entry that a tree cannot express.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Special {
    /// Conflict stages as `(mode, object, stage)`.
    Unmerged(Vec<(String, Oid, u8)>),
    /// Added with `git add -N`.
    IntentToAdd,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct IndexState {
    pub tree: Oid,
    #[serde(with = "pairs")]
    pub special: BTreeMap<Raw, Special>,
    /// `a` for assume-unchanged, `s` for skip-worktree.
    #[serde(with = "pairs")]
    pub flags: BTreeMap<Raw, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stashed {
    pub id: Oid,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct State {
    /// `ref: <name>`, or an object ID when detached.
    pub head: String,
    /// Object ID, or `ref: <name>` for symbolic refs.
    pub refs: BTreeMap<String, String>,
    /// Newest first.
    pub stashes: Vec<Stashed>,
    /// `None` for bare repositories.
    pub index: Option<IndexState>,
    /// Tree with the exact bytes on disk.
    pub worktree: Option<Oid>,
    pub ongoing: BTreeMap<String, Raw>,
    /// Which folders are checked out; `None` in snapshots of versions that did not save it.
    #[serde(default)]
    pub sparse: Option<BTreeMap<String, Raw>>,
    /// Name of the configuration backup.
    pub config: String,
    /// Files too large or unreadable; only their size and time are known.
    #[serde(with = "pairs")]
    pub omitted: Omitted,
    /// Linked worktrees by administrative name.
    pub linked: BTreeMap<String, String>,
}

#[derive(Debug, Clone)]
pub(super) struct Snapshot {
    pub commit: Oid,
    pub state: State,
    /// The commit it shares with others, see `Tips`. Only known when the snapshot was just made.
    pub tips: Option<Oid>,
}

/// A state whose objects nothing refers to yet.
pub(super) struct Captured {
    pub state: State,
    /// The refs alone, for the next snapshot.
    refs: Refs,
    /// What the last snapshot shares with this one.
    tips: Option<Tips>,
    /// Objects named elsewhere, as in `Refs`.
    commits: BTreeSet<Oid>,
    others: BTreeMap<Oid, String>,
    keys: (Option<IndexKey>, Option<IndexKey>),
    /// Options for further work with the shadow while the lock is held.
    pub overrides: Vec<String>,
}

#[cfg(test)]
impl Captured {
    /// Everything the snapshot will keep alive besides its trees.
    pub fn objects(&self) -> (&Refs, &BTreeSet<Oid>, &BTreeMap<Oid, String>) {
        (&self.refs, &self.commits, &self.others)
    }
}

/// One line of `git ls-files -s -v`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IndexEntry {
    pub flag: u8,
    pub mode: String,
    pub oid: Oid,
    pub stage: u8,
    pub path: Raw,
}

impl IndexEntry {
    pub fn is_empty_blob(&self) -> bool {
        matches!(
            self.oid.as_str(),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
                | "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
        )
    }
}

pub(super) fn parse_entries(data: &[u8]) -> Vec<IndexEntry> {
    let mut entries = vec![];
    for record in data.split(|byte| *byte == 0) {
        let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
            continue;
        };
        let head = String::from_utf8_lossy(&record[..tab]);
        let mut fields = head.split(' ');
        let (Some(flag), Some(mode), Some(oid), Some(stage)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        entries.push(IndexEntry {
            flag: flag.bytes().next().unwrap_or(b'H'),
            mode: mode.to_owned(),
            oid: oid.to_owned(),
            stage: stage.parse().unwrap_or(0),
            path: record[tab + 1..].into(),
        });
    }
    entries
}

/// Refs plus everything needed to keep their objects alive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Refs {
    pub map: BTreeMap<String, String>,
    pub stashes: Vec<Stashed>,
    /// Annotated tags are saved as text, since a commit cannot reference them.
    pub tags: BTreeMap<Oid, Raw>,
    pub commits: BTreeSet<Oid>,
    /// Blobs and trees some ref points to.
    pub others: BTreeMap<Oid, String>,
}

impl Refs {
    /// The commits only branches here or stashes lead to directly. They move with every commit, unlike those of remote
    /// branches and tags.
    fn restless(&self) -> BTreeSet<Oid> {
        let (settled, own): (Vec<_>, Vec<_>) = self
            .map
            .iter()
            .partition(|(name, _)| name.starts_with("refs/remotes/") || name.starts_with("refs/tags/"));
        let settled: HashSet<&Oid> = settled.into_iter().map(|(_, id)| id).collect();
        own.into_iter()
            .map(|(_, id)| id)
            .chain(self.stashes.iter().map(|stash| &stash.id))
            .filter(|id| self.commits.contains(*id) && !settled.contains(id))
            .cloned()
            .collect()
    }
}

/// Reads the current state. Its files and index are in the object store then, but only `save` keeps them there. The
/// journal lock must be held.
pub(super) fn capture(repo: &Repository) -> Result<Captured> {
    let head = read_head(repo)?;
    let config = save_config(repo)?;
    // Without its snapshot, nothing says that the objects of the last time still exist
    let known = Known::load(repo).filter(|known| known.is_alive(repo) != Some(false));
    let known = known.as_ref();
    let (refs, files) = std::thread::scope(|scope| {
        let refs = scope.spawn(|| read_refs(repo, &config, known));
        let files = if repo.is_bare() {
            Ok(None)
        } else {
            read_files(repo, known).map(Some)
        };
        (joined(refs), files)
    });
    let ((refs, alive), mut files) = (refs?, files?);
    if known.is_some() && !alive && !repo.is_bare() {
        files = Some(read_files(repo, None)?);
    }
    let tips = known
        .filter(|_| alive)
        .and_then(|known| known.tips(&refs.commits));
    let mut captured = Captured {
        state: State {
            head,
            config,
            refs: refs.map.clone(),
            stashes: refs.stashes.clone(),
            ongoing: read_files_of(repo, &ONGOING)?,
            sparse: Some(read_files_of(repo, &SPARSE)?),
            linked: linked_worktrees(repo),
            ..State::default()
        },
        refs,
        tips,
        commits: BTreeSet::new(),
        others: BTreeMap::new(),
        keys: (None, None),
        overrides: vec![],
    };
    if let Some(files) = files {
        for special in files.index.special.values() {
            if let Special::Unmerged(stages) = special {
                for (mode, oid, _) in stages {
                    if mode != "160000" {
                        captured.others.insert(oid.clone(), "blob".into());
                    }
                }
            }
        }
        captured.state.index = Some(files.index);
        captured.state.worktree = Some(files.worktree);
        captured.state.omitted = files.omitted;
        captured.keys = files.keys;
        captured.overrides = files.overrides;
    }
    collect_ongoing_objects(repo, &mut captured)?;
    if !captured.state.head.starts_with("ref: ") {
        captured.commits.insert(captured.state.head.clone());
    }
    Ok(captured)
}

/// Captures and saves in one go.
pub(super) fn snapshot(repo: &Repository, id: &str, previous: Option<&Oid>) -> Result<Snapshot> {
    save(repo, id, previous, capture(repo)?).or_else(|_| {
        // Objects the shadow index relies on are gone, for example; everything is read and written again
        save(repo, id, previous, capture(repo)?)
    })
}

/// Turns a captured state into the snapshot with this ID: a commit that references every object involved.
pub(super) fn save(
    repo: &Repository,
    id: &str,
    previous: Option<&Oid>,
    captured: Captured,
) -> Result<Snapshot> {
    let (commit, tips) = store(repo, id, previous, &captured).inspect_err(|_| Known::forget(repo))?;
    let shared = tips.as_ref().map(|tips| tips.commit.clone());
    Known::store(
        repo,
        id,
        &commit,
        &captured.state,
        captured.refs,
        tips,
        captured.keys,
    );
    Ok(Snapshot {
        commit,
        state: captured.state,
        tips: shared,
    })
}

fn read_head(repo: &Repository) -> Result<String> {
    let text = fs::read_to_string(repo.git_dir().join("HEAD"))?;
    let text = text.trim();
    if !text.ends_with(".invalid") {
        return Ok(text.to_owned());
    }
    // Reftable leaves a placeholder in the file
    let symbolic = repo.git().args(["symbolic-ref", "-q", "HEAD"]).output()?;
    if symbolic.code == 0 {
        return Ok(format!("ref: {}", symbolic.line()));
    }
    Ok(repo.git().args(["rev-parse", "--verify", "HEAD"]).run()?.line())
}

/// Also tells whether the snapshot of `known` still exists.
fn read_refs(repo: &Repository, config: &str, known: Option<&Known>) -> Result<(Refs, bool)> {
    if let Some(refs) = known.and_then(|known| known.same_refs(repo, config)) {
        return Ok((refs, true));
    }
    const FORMAT: &str = "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)";
    let mut text = repo
        .git()
        .args(["for-each-ref", FORMAT])
        .args(NAMESPACES)
        .args(known.map(|known| known.anchor().0))
        .run()?
        .text();
    if uses_reftable(repo) {
        let roots = repo
            .git()
            .args(["for-each-ref", "--include-root-refs", FORMAT])
            .run()?
            .text();
        for line in roots.lines() {
            if ROOT_REFS.iter().any(|name| line.split('\0').next() == Some(name)) {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    let mut refs = Refs::default();
    let mut pending: Vec<Oid> = vec![];
    let mut stashed = false;
    let mut alive = false;
    for line in text.lines() {
        let mut fields = line.split('\0');
        let (Some(name), Some(oid), Some(kind), Some(symbolic)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if let Some((_, commit)) = known.map(Known::anchor).filter(|anchor| anchor.0 == name) {
            alive = oid == commit;
            continue;
        }
        if name == "refs/stash" {
            stashed = true;
            continue;
        }
        match kind {
            "commit" => {
                refs.commits.insert(oid.to_owned());
            }
            "tag" => pending.push(oid.to_owned()),
            _ => {
                refs.others.insert(oid.to_owned(), kind.to_owned());
            }
        }
        let value = if symbolic.is_empty() {
            oid.to_owned()
        } else {
            format!("ref: {symbolic}")
        };
        refs.map.insert(name.to_owned(), value);
    }
    // Tags may point to other tags
    while !pending.is_empty() {
        let mut next = vec![];
        let (mut contents, mut missing) = (HashMap::new(), vec![]);
        for oid in pending {
            match known.and_then(|known| known.tag(&oid)) {
                Some(content) => {
                    contents.insert(oid, content.clone());
                }
                None => missing.push(oid),
            }
        }
        if !missing.is_empty() {
            contents.extend(read_objects(repo, &missing)?);
        }
        for (oid, content) in contents {
            let text = content.text();
            let field = |name: &str| {
                text.lines()
                    .find_map(|line| line.strip_prefix(name))
                    .map(str::to_owned)
            };
            if let (Some(target), Some(kind)) = (field("object "), field("type ")) {
                match kind.as_str() {
                    "commit" => {
                        refs.commits.insert(target);
                    }
                    "tag" if !refs.tags.contains_key(&target) => next.push(target),
                    "tag" => {}
                    _ => {
                        refs.others.insert(target, kind);
                    }
                }
            }
            refs.tags.insert(oid, content);
        }
        pending = next;
    }
    if stashed {
        refs.stashes = read_stashes(repo)?;
        refs.commits
            .extend(refs.stashes.iter().map(|stash| stash.id.clone()));
    }
    Ok((refs, alive))
}

fn read_stashes(repo: &Repository) -> Result<Vec<Stashed>> {
    let output = repo
        .git()
        .args(["log", "-g", "-z", "--no-show-signature", "--format=%H%x1f%gs"])
        .args(["refs/stash", "--"])
        .run()?
        .text();
    Ok(output
        .split('\0')
        .filter_map(|record| record.split_once('\x1f'))
        .map(|(id, message)| Stashed {
            id: id.to_owned(),
            message: message.to_owned(),
        })
        .collect())
}

/// Reads whole objects through one `cat-file --batch`; missing ones are skipped.
pub(crate) fn read_objects(repo: &Repository, ids: &[Oid]) -> Result<HashMap<Oid, Raw>> {
    let input: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let data = repo
        .git()
        .args(["cat-file", "--batch"])
        .stdin(input)
        .run()?
        .stdout;
    Ok(batch(&data)
        .flatten()
        .map(|(id, content)| (id, content.into()))
        .collect())
}

/// Splits the output of `cat-file --batch` into IDs and contents, with `None` for every object that is missing.
fn batch(data: &[u8]) -> impl Iterator<Item = Option<(Oid, &[u8])>> {
    let mut rest = data;
    std::iter::from_fn(move || {
        let end = rest.iter().position(|byte| *byte == b'\n')?;
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        // `id type size`, or the name and `missing`
        let mut fields = header.split(' ');
        let (Some(id), Some(_), Some(size)) = (fields.next(), fields.next(), fields.next()) else {
            return Some(None);
        };
        let size: usize = size.parse().ok()?;
        let content = rest.get(..size)?;
        rest = rest.get(size + 1..)?;
        Some(Some((id.to_owned(), content)))
    })
}

struct Files {
    index: IndexState,
    worktree: Oid,
    omitted: Omitted,
    keys: (Option<IndexKey>, Option<IndexKey>),
    overrides: Vec<String>,
}

fn read_files(repo: &Repository, known: Option<&Known>) -> Result<Files> {
    let shadow = Shadow::open(repo)?;
    // Work on a copy: it cannot change halfway and never competes for index.lock
    let copy = shadow.dir.join("user-index");
    let _ = fs::remove_file(&copy);
    let source = repo.git_dir().join("index");
    if source.is_file() {
        super::shadow::copy_index(&source, &copy)?;
    }
    let list = |args: &[&str]| {
        repo.git()
            .env("GIT_INDEX_FILE", &copy)
            .args(["ls-files", "-z"])
            .args(args)
            .run()
    };
    let data = match fs::read(&copy) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(error) => return Err(error.into()),
    };
    let key = index_key(&data, shadow.hash_len());
    let (entries, intents) = match files::parse_index(&data, shadow.hash_len()) {
        Some(Index { entries, intents }) => (entries, Some(intents)),
        None if data.is_empty() => (vec![], Some(vec![])),
        None => (parse_entries(&list(&["-s", "-v"])?.stdout), None),
    };
    drop(data);
    let ignored = || {
        list(&["-c", "-i", "--exclude-standard"]).map(|output| nul_split(&output.stdout).collect::<Vec<_>>())
    };
    let (index, worktree) = std::thread::scope(|scope| {
        let worktree = scope.spawn(|| shadow.sync(&ignored, &entries, &copy, known));
        let index = match known.and_then(|known| known.index(key.as_ref())) {
            Some(state) => Ok(state),
            None => read_index(repo, &copy, &entries, intents),
        };
        (index, joined(worktree))
    });
    let (worktree, omitted) = worktree?;
    Ok(Files {
        index: index?,
        worktree,
        omitted,
        keys: (key, shadow.index_key()),
        overrides: shadow.overrides,
    })
}

/// `intents` are the paths added with `git add -N`, unless only git can tell.
fn read_index(
    repo: &Repository,
    copy: &Path,
    entries: &[IndexEntry],
    intents: Option<Vec<Raw>>,
) -> Result<IndexState> {
    let mut state = IndexState::default();
    let mut empty = HashSet::new();
    for entry in entries {
        if entry.stage != 0 {
            let stages = state
                .special
                .entry(entry.path.clone())
                .or_insert_with(|| Special::Unmerged(vec![]));
            if let Special::Unmerged(stages) = stages {
                stages.push((entry.mode.clone(), entry.oid.clone(), entry.stage));
            }
            continue;
        }
        if entry.is_empty_blob() {
            empty.insert(&entry.path);
        }
        let mut flags = String::new();
        if entry.flag.is_ascii_lowercase() {
            flags.push('a');
        }
        if entry.flag.eq_ignore_ascii_case(&b'S') {
            flags.push('s');
        }
        if !flags.is_empty() {
            state.flags.insert(entry.path.clone(), flags);
        }
    }
    // The seeding thread may still be reading the first copy
    let scratch = copy.with_file_name("tree-index");
    let _ = fs::remove_file(&scratch);
    if copy.is_file() {
        fs::copy(copy, &scratch)?;
    }
    let git = || repo.git().writes().env("GIT_INDEX_FILE", &scratch);
    if !state.special.is_empty() {
        // Conflicted paths have no single version, so they are kept outside the tree
        git()
            .args(["update-index", "--force-remove", "-z", "--stdin"])
            .stdin(super::raw::nul_joined(state.special.keys()))
            .run()?;
    }
    state.tree = git().arg("write-tree").run()?.line();
    if let Some(intents) = intents {
        let intents = intents.into_iter().map(|path| (path, Special::IntentToAdd));
        state.special.extend(intents);
    } else if !empty.is_empty() {
        // Intent-to-add entries look like empty files but are missing from the tree
        let output = repo
            .git()
            .args(["ls-tree", "-r", "-z", "--name-only", &state.tree])
            .run()?;
        let present: HashSet<Raw> = nul_split(&output.stdout).collect();
        for path in empty {
            if !present.contains(path) {
                state.special.insert(path.clone(), Special::IntentToAdd);
            }
        }
    }
    Ok(state)
}

fn read_files_of(repo: &Repository, names: &[&str]) -> Result<BTreeMap<String, Raw>> {
    fn walk(path: &Path, name: &str, files: &mut BTreeMap<String, Raw>) -> Result<()> {
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return Ok(());
        };
        if metadata.is_dir() {
            for entry in fs::read_dir(path)? {
                let entry = entry?;
                let child = format!("{name}/{}", entry.file_name().to_string_lossy());
                walk(&entry.path(), &child, files)?;
            }
        } else {
            files.insert(name.to_owned(), Raw(fs::read(path)?));
        }
        Ok(())
    }
    let mut files = BTreeMap::new();
    for name in names {
        walk(&repo.git_dir().join(name), name, &mut files)?;
    }
    Ok(files)
}

/// Replaces the files describing an unfinished operation.
pub(super) fn write_ongoing(repo: &Repository, files: &BTreeMap<String, Raw>) -> Result<()> {
    replace_files(repo, &ONGOING, files)
}

/// Replaces the files describing which part of the repository is checked out.
pub(super) fn write_sparse(repo: &Repository, files: &BTreeMap<String, Raw>) -> Result<()> {
    replace_files(repo, &SPARSE, files)
}

fn replace_files(repo: &Repository, names: &[&str], files: &BTreeMap<String, Raw>) -> Result<()> {
    for name in names {
        let path = repo.git_dir().join(name);
        if path.is_dir() {
            fs::remove_dir_all(&path)?;
        } else if path.exists() {
            fs::remove_file(&path)?;
        }
    }
    for (name, content) in files {
        let path = repo.git_dir().join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, &content.0)?;
    }
    Ok(())
}

/// A paused rebase may be the only thing referring to its commits, so every object it names is kept.
fn collect_ongoing_objects(repo: &Repository, captured: &mut Captured) -> Result<()> {
    let state = &captured.state;
    if state.ongoing.is_empty() {
        return Ok(());
    }
    let mut ids = BTreeSet::new();
    for content in state.ongoing.values() {
        for token in content.0.split(|byte| !byte.is_ascii_hexdigit()) {
            if token.len() == 40 || token.len() == 64 {
                ids.insert(String::from_utf8_lossy(token).into_owned());
            }
        }
    }
    let input: String = ids.iter().map(|id| format!("{id}\n")).collect();
    let output = repo
        .git()
        .args(["cat-file", "--batch-check=%(objectname) %(objecttype)"])
        .stdin(input)
        .run()?
        .text();
    for line in output.lines() {
        match line.split_once(' ') {
            Some((id, "commit")) => {
                captured.commits.insert(id.to_owned());
            }
            Some((id, kind @ ("blob" | "tree"))) => {
                captured.others.insert(id.to_owned(), kind.to_owned());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Backs up the configuration outside the object store, because remote URLs may contain credentials.
fn save_config(repo: &Repository) -> Result<String> {
    let content = fs::read(repo.common_dir().join("config"))?;
    let dir = repo.common_dir().join("gitxium").join("config");
    fs::create_dir_all(&dir)?;
    let mut last = 0u64;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(number) = name.parse::<u64>() else {
            continue;
        };
        last = last.max(number);
        if entry.metadata()?.len() == content.len() as u64 && fs::read(entry.path())? == content {
            return Ok(name);
        }
    }
    let name = format!("{:08}", last + 1);
    let draft = dir.join("draft");
    fs::write(&draft, content)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&draft, fs::Permissions::from_mode(0o600))?;
    }
    fs::rename(draft, dir.join(&name))?;
    Ok(name)
}

pub(super) fn linked_worktrees(repo: &Repository) -> BTreeMap<String, String> {
    linked_worktrees_in(repo.common_dir())
}

pub(super) fn linked_worktrees_in(common_dir: &Path) -> BTreeMap<String, String> {
    let mut linked = BTreeMap::new();
    let Ok(entries) = fs::read_dir(common_dir.join("worktrees")) else {
        return linked;
    };
    for entry in entries.flatten() {
        if let Ok(gitdir) = fs::read_to_string(entry.path().join("gitdir")) {
            let path = gitdir
                .trim()
                .trim_end_matches(".git")
                .trim_end_matches(['/', '\\']);
            let path = if Path::new(path).is_relative() {
                let joined = entry.path().join(path);
                dunce::canonicalize(&joined)
                    .unwrap_or(joined)
                    .to_string_lossy()
                    .into_owned()
            } else {
                path.to_owned()
            };
            linked.insert(entry.file_name().to_string_lossy().into_owned(), path);
        }
    }
    linked
}

/// Writes the snapshot commit and its ref. The parents, theirs in the case of the shared tips, and the tree reference
/// every object, so one ref keeps all of them alive. `fast-import` does all of it at once, and refuses objects that do
/// not exist.
fn store(
    repo: &Repository,
    id: &str,
    previous: Option<&Oid>,
    captured: &Captured,
) -> Result<(Oid, Option<Tips>)> {
    let json =
        |value: serde_json::Result<Vec<u8>>| value.map_err(|error| GitError::invalid(error.to_string()));
    let (state, refs) = (&captured.state, &captured.refs);
    // A fixed identity: snapshots must work before the user has configured one
    let who = format!("GitXium <gitxium@localhost> {} +0000", super::now().as_secs());
    let commit = |mark: u8, message: String, parents: &[&Oid]| {
        let mut text = format!(
            "commit {REFS}/{id}\nmark :{mark}\nauthor {who}\ncommitter {who}\ndata {}\n{message}\n",
            message.len()
        );
        for parent in parents {
            text.push_str(&format!("merge {parent}\n"));
        }
        text
    };
    let fresh = match captured.tips {
        Some(_) => None,
        None => Some(refs.restless()).filter(|beside| refs.commits.len() - beside.len() >= MANY_TIPS),
    };
    let reused = captured.tips.as_ref();
    let beside = reused.map(|tips| &tips.beside).or(fresh.as_ref());
    let own: BTreeSet<&Oid> = beside
        .unwrap_or(&refs.commits)
        .iter()
        .chain(&captured.commits)
        .collect();
    let mut input = String::new();
    if let Some(beside) = &fresh {
        let shared: Vec<&Oid> = refs.commits.difference(beside).collect();
        input.push_str(&commit(2, "GitXium shared tips\n".into(), &shared));
        // On the same ref, so the snapshot that follows continues it and has it as a parent
        input.push('\n');
    }
    let shared = reused.map(|tips| &tips.commit);
    let parents: Vec<&Oid> = previous.into_iter().chain(shared).chain(own).collect();
    input.push_str(&commit(1, format!("GitXium snapshot {id}\n"), &parents));
    let mut input = input.into_bytes();
    let mut blob = |name: &str, data: Vec<u8>| {
        input.extend_from_slice(format!("M 100644 inline {name}\ndata {}\n", data.len()).as_bytes());
        input.extend_from_slice(&data);
        input.push(b'\n');
    };
    blob("state", json(serde_json::to_vec(state))?);
    if !refs.tags.is_empty() {
        blob("tags", json(serde_json::to_vec(&refs.tags))?);
    }
    let index = state.index.as_ref().map(|index| &index.tree);
    for (name, tree) in [("index", index), ("worktree", state.worktree.as_ref())] {
        // An empty one is left out, which is fine: git knows it without having it
        if let Some(tree) = tree {
            input.extend_from_slice(format!("M 040000 {tree} {name}\n").as_bytes());
        }
    }
    let others: BTreeMap<&Oid, &String> = refs.others.iter().chain(&captured.others).collect();
    for (oid, kind) in others {
        let mode = if kind == "tree" { "040000" } else { "100644" };
        input.extend_from_slice(format!("M {mode} {oid} objects/{oid}\n").as_bytes());
    }
    input.extend_from_slice(b"get-mark :1\n");
    if fresh.is_some() {
        input.extend_from_slice(b"get-mark :2\n");
    }
    input.extend_from_slice(b"done\n");
    let written = repo
        .git()
        .writes()
        // So few objects belong next to the others instead of in a pack of their own, whatever the user has set
        .args(["-c", "fastimport.unpackLimit=100"])
        // The ID is new, or is the operation whose first snapshot this one contains
        .args(["fast-import", "--quiet", "--force", "--done"])
        .stdin(input)
        .run()
        .inspect_err(|error| remove_report(repo, &error.message))?
        .text();
    let unnamed = || GitError::invalid("git did not name the snapshot it wrote");
    let mut names = written.lines().filter(|line| line.len() >= 40).map(str::to_owned);
    let commit = names.next().ok_or_else(unnamed)?;
    let tips = match fresh {
        Some(beside) => Some(Tips {
            commit: names.next().ok_or_else(unnamed)?,
            beside,
        }),
        None => captured.tips.clone(),
    };
    Ok((commit, tips))
}

pub(super) fn load(repo: &Repository, commit: &Oid) -> Result<Snapshot> {
    load_all(repo, [commit])?
        .pop()
        .ok_or_else(|| GitError::invalid("no snapshot was read"))
}

/// `fast-import` leaves a report in the git directory when it fails, and says where.
fn remove_report(repo: &Repository, message: &str) {
    let named = message
        .lines()
        .find_map(|line| line.strip_prefix("fast-import: dumping crash report to "));
    if let Some(path) = named.map(|path| repo.root().join(path)) {
        let ours = |name: &std::ffi::OsStr| name.to_string_lossy().starts_with("fast_import_crash_");
        if path.file_name().is_some_and(ours) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Loads several snapshots at once, in this order.
pub(super) fn load_all<'a>(
    repo: &Repository,
    commits: impl IntoIterator<Item = &'a Oid>,
) -> Result<Vec<Snapshot>> {
    let commits: Vec<&Oid> = commits.into_iter().collect();
    let input: String = commits.iter().map(|commit| format!("{commit}:state\n")).collect();
    let gone = || {
        GitError::new(ErrorCode::NotFound, "this snapshot no longer exists")
            .with_hint("Old snapshots are removed over time. Choose a newer one.")
    };
    let data = repo
        .git()
        .args(["cat-file", "--batch"])
        .stdin(input)
        .run()?
        .stdout;
    let mut found = batch(&data);
    commits
        .into_iter()
        .map(|commit| {
            let (_, content) = found.next().flatten().ok_or_else(gone)?;
            let state = serde_json::from_slice(content)
                .map_err(|error| GitError::invalid(format!("damaged snapshot {commit}: {error}")))?;
            Ok(Snapshot {
                commit: commit.clone(),
                state,
                tips: None,
            })
        })
        .collect()
}

pub(super) fn load_tags(repo: &Repository, commit: &Oid) -> Result<BTreeMap<Oid, Raw>> {
    let Ok(data) = read_part(repo, commit, "tags") else {
        return Ok(BTreeMap::new());
    };
    serde_json::from_slice(&data).map_err(|error| GitError::invalid(format!("damaged snapshot: {error}")))
}

fn read_part(repo: &Repository, commit: &str, name: &str) -> Result<Vec<u8>> {
    Ok(repo
        .git()
        .args(["cat-file", "blob", &format!("{commit}:{name}")])
        .run()?
        .stdout)
}
