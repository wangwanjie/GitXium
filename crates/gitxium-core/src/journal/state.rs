//! Captures and loads the complete repository state.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
};

use serde::{Deserialize, Serialize};

use super::{
    joined,
    raw::{Raw, nul_split, pairs},
    shadow::Shadow,
};
use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    repo::Repository,
};

/// Ref namespaces that belong to the user. Internal snapshot refs are left out on purpose.
const NAMESPACES: [&str; 9] = [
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
}

/// One line of `git ls-files -s -v`.
#[derive(Debug, Clone)]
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

fn parse_entries(data: &[u8]) -> Vec<IndexEntry> {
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
#[derive(Default)]
struct Refs {
    map: BTreeMap<String, String>,
    stashes: Vec<Stashed>,
    /// Annotated tags are saved as text, since a commit cannot reference them.
    tags: BTreeMap<Oid, Raw>,
    commits: BTreeSet<Oid>,
    /// Blobs and trees some ref points to.
    others: BTreeMap<Oid, String>,
}

/// Captures the current state into a commit that references every object involved. The journal lock must be held.
pub(super) fn capture(repo: &Repository, id: &str, previous: Option<&Oid>) -> Result<Snapshot> {
    let head = read_head(repo)?;
    let (refs, config, files) = std::thread::scope(|scope| {
        let refs = scope.spawn(|| read_refs(repo));
        let config = scope.spawn(|| save_config(repo));
        let files = if repo.is_bare() {
            Ok(None)
        } else {
            read_files(repo).map(Some)
        };
        (joined(refs), joined(config), files)
    });
    let (mut refs, config, files) = (refs?, config?, files?);
    let mut state = State {
        head,
        config,
        ongoing: read_files_of(repo, &ONGOING)?,
        sparse: Some(read_files_of(repo, &SPARSE)?),
        linked: linked_worktrees(repo),
        ..State::default()
    };
    if let Some(files) = files {
        for special in files.index.special.values() {
            if let Special::Unmerged(stages) = special {
                for (mode, oid, _) in stages {
                    if mode != "160000" {
                        refs.others.insert(oid.clone(), "blob".into());
                    }
                }
            }
        }
        state.index = Some(files.index);
        state.worktree = Some(files.worktree);
        state.omitted = files.omitted;
    }
    collect_ongoing_objects(repo, &state, &mut refs)?;
    if !state.head.starts_with("ref: ") {
        refs.commits.insert(state.head.clone());
    }
    state.refs = std::mem::take(&mut refs.map);
    state.stashes = std::mem::take(&mut refs.stashes);
    let commit = store(repo, id, previous, &state, &refs)?;
    Ok(Snapshot { commit, state })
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

fn uses_reftable(repo: &Repository) -> bool {
    repo.common_dir().join("reftable").is_dir()
}

fn read_refs(repo: &Repository) -> Result<Refs> {
    const FORMAT: &str = "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)";
    let mut text = repo
        .git()
        .args(["for-each-ref", FORMAT])
        .args(NAMESPACES)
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
    for line in text.lines() {
        let mut fields = line.split('\0');
        let (Some(name), Some(oid), Some(kind), Some(symbolic)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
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
        for (oid, content) in read_objects(repo, &pending)? {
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
    Ok(refs)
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
    let mut objects = HashMap::new();
    let mut rest = data.as_slice();
    while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        let mut fields = header.split(' ');
        let (Some(id), Some(_), Some(size)) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        let size: usize = size.parse().unwrap_or(0);
        if rest.len() <= size {
            break;
        }
        objects.insert(id.to_owned(), Raw::from(&rest[..size]));
        rest = &rest[size + 1..];
    }
    Ok(objects)
}

struct Files {
    index: IndexState,
    worktree: Oid,
    omitted: Omitted,
}

fn read_files(repo: &Repository) -> Result<Files> {
    let shadow = Shadow::open(repo)?;
    // Work on a copy: it cannot change halfway and never competes for index.lock
    let copy = shadow.dir.join("user-index");
    let _ = fs::remove_file(&copy);
    let source = repo.git_dir().join("index");
    if source.is_file() {
        fs::copy(&source, &copy)?;
        if let Ok(modified) = fs::metadata(&source).and_then(|meta| meta.modified()) {
            fs::File::options()
                .write(true)
                .open(&copy)?
                .set_modified(modified)?;
        }
    }
    let list = |args: &[&str]| {
        repo.git()
            .env("GIT_INDEX_FILE", &copy)
            .args(["ls-files", "-z"])
            .args(args)
            .run()
    };
    let entries = || list(&["-s", "-v"]).map(|output| parse_entries(&output.stdout));
    let ignored = || {
        list(&["-c", "-i", "--exclude-standard"]).map(|output| nul_split(&output.stdout).collect::<Vec<_>>())
    };
    let (index, worktree) = std::thread::scope(|scope| {
        let worktree = scope.spawn(|| shadow.sync(&ignored, &entries, &copy));
        (
            entries().and_then(|list| read_index(repo, &copy, &list)),
            joined(worktree),
        )
    });
    let (worktree, omitted) = worktree?;
    Ok(Files {
        index: index?,
        worktree,
        omitted,
    })
}

fn read_index(repo: &Repository, copy: &Path, entries: &[IndexEntry]) -> Result<IndexState> {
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
    if !empty.is_empty() {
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
fn collect_ongoing_objects(repo: &Repository, state: &State, refs: &mut Refs) -> Result<()> {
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
                refs.commits.insert(id.to_owned());
            }
            Some((id, kind @ ("blob" | "tree"))) => {
                refs.others.insert(id.to_owned(), kind.to_owned());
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
    let mut linked = BTreeMap::new();
    let Ok(entries) = fs::read_dir(repo.common_dir().join("worktrees")) else {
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

/// Writes the snapshot commit. Its parents and tree reference every object, so one ref keeps all of them alive.
fn store(repo: &Repository, id: &str, previous: Option<&Oid>, state: &State, refs: &Refs) -> Result<Oid> {
    let git = || repo.git().writes();
    let json =
        |value: serde_json::Result<Vec<u8>>| value.map_err(|error| GitError::invalid(error.to_string()));
    let blob = |data: Vec<u8>| -> Result<Oid> {
        Ok(git()
            .args(["hash-object", "-w", "--stdin"])
            .stdin(data)
            .run()?
            .line())
    };
    let mktree =
        |entries: Vec<u8>| -> Result<Oid> { Ok(git().args(["mktree", "-z"]).stdin(entries).run()?.line()) };
    let mut tree = vec![];
    let mut push = |mode: &str, kind: &str, oid: &str, name: &str| {
        tree.extend_from_slice(format!("{mode} {kind} {oid}\t{name}\0").as_bytes());
    };
    push(
        "100644",
        "blob",
        &blob(json(serde_json::to_vec(state))?)?,
        "state",
    );
    if !refs.tags.is_empty() {
        push(
            "100644",
            "blob",
            &blob(json(serde_json::to_vec(&refs.tags))?)?,
            "tags",
        );
    }
    if let Some(index) = &state.index {
        push("040000", "tree", &index.tree, "index");
    }
    if let Some(worktree) = &state.worktree {
        push("040000", "tree", worktree, "worktree");
    }
    if !refs.others.is_empty() {
        let mut entries = vec![];
        for (oid, kind) in &refs.others {
            let mode = if kind == "tree" { "040000" } else { "100644" };
            entries.extend_from_slice(format!("{mode} {kind} {oid}\t{oid}\0").as_bytes());
        }
        push("040000", "tree", &mktree(entries)?, "objects");
    }
    let mut commit = format!("tree {}\n", mktree(tree)?);
    for parent in previous.into_iter().chain(&refs.commits) {
        commit.push_str(&format!("parent {parent}\n"));
    }
    // A fixed identity: snapshots must work before the user has configured one
    let stamp = super::now().as_secs();
    commit.push_str(&format!(
        "author GitXium <gitxium@localhost> {stamp} +0000\ncommitter GitXium <gitxium@localhost> {stamp} +0000\n\nGitXium snapshot {id}\n"
    ));
    Ok(git()
        .args(["hash-object", "-t", "commit", "-w", "--stdin"])
        .stdin(commit)
        .run()?
        .line())
}

pub(super) fn load(repo: &Repository, commit: &Oid) -> Result<Snapshot> {
    let data = read_part(repo, commit, "state").map_err(|_| {
        GitError::new(ErrorCode::NotFound, "this snapshot no longer exists")
            .with_hint("Old snapshots are removed over time. Choose a newer one.")
    })?;
    let state = serde_json::from_slice(&data)
        .map_err(|error| GitError::invalid(format!("damaged snapshot {commit}: {error}")))?;
    Ok(Snapshot {
        commit: commit.clone(),
        state,
    })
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
