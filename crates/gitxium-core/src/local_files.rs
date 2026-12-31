//! Changes to tracked files that stay on this computer, such as the address of a test database in a shared
//! configuration file.
//!
//! Git's `skip-worktree` flag does the hiding. It has a known trap: when a new version of such a file arrives, Git
//! refuses with "your local changes would be overwritten" although no change is to be seen anywhere. That refusal is
//! recognized here (`ErrorCode::LocalFilesInTheWay`), and `Repository::setting_local_files_aside` leads through it: the
//! local content is copied into the git directory, the operation runs on the unchanged file, and the content comes back
//! together with what is new in the file. Where both changed the same lines, the local content wins on disk and the file
//! is reported.
//!
//! What undo covers: snapshots hold the flag and the content of these files, because they record the bytes on disk and
//! not what Git considers changed. Not covered is content that waits in the git directory (`LocalState::Waiting…`) at
//! the moment of a snapshot. It is in the snapshot taken before the operation that put it there, and stays in the git
//! directory until it is back on disk.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    candidate::Overlay,
    disk,
    error::{ErrorCode, GitError, Result},
    fingerprint::digest,
    index::{FROM_STDIN, LITERAL, clean_paths, summary},
    journal::{IndexEntry, Raw, blocker, index_entries, nul_joined, nul_split},
    model::{DiffOptions, DiffSource, FileDiff, Oid},
    repo::{Repository, wait_for_index},
};

/// How a file that is kept on this computer only stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalState {
    /// Its changes are on disk and nobody else sees them.
    Kept,
    /// It was deleted here, and only here.
    Deleted,
    /// A newer version changed the same lines. The local content is on disk; what is new has to be taken over by hand.
    Overlaps,
    /// Its content waits until the conflict in this file is resolved.
    WaitingForConflict,
    /// Its content waits, because the version checked out has no such file.
    WaitingForFile,
    /// Its content waits, because the file has other changes now.
    WaitingForChanges,
}

impl LocalState {
    /// The content is not on disk but kept in the git directory.
    pub fn is_waiting(self) -> bool {
        matches!(
            self,
            Self::WaitingForConflict | Self::WaitingForFile | Self::WaitingForChanges
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LocalFile {
    pub path: String,
    pub state: LocalState,
}

/// Content that was put aside for an operation and is not back yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Saved {
    path: Raw,
    /// The version in the index that the content is based on.
    base: Oid,
    /// Name of the copy in the folder. The version it is based on lies next to it.
    copy: String,
}

impl Saved {
    fn content(&self, repo: &Repository) -> PathBuf {
        folder(repo).join(&self.copy)
    }

    fn base(&self, repo: &Repository) -> PathBuf {
        folder(repo).join(format!("{}.base", self.copy))
    }
}

/// A new version that could not be combined with the local content.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Overlap {
    path: Raw,
    /// Both tell whether anybody has dealt with it since.
    theirs: Oid,
    content: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    saved: Vec<Saved>,
    #[serde(default)]
    overlaps: Vec<Overlap>,
}

fn folder(repo: &Repository) -> PathBuf {
    repo.git_dir().join("gitxium").join("local")
}

impl Store {
    fn load(repo: &Repository) -> Result<Self> {
        match fs::read(folder(repo).join("files.json")) {
            Ok(data) => serde_json::from_slice(&data)
                .map_err(|error| GitError::invalid(format!("damaged list of local files: {error}"))),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn write(&self, repo: &Repository) -> Result<()> {
        let data = serde_json::to_vec(self).map_err(|error| GitError::invalid(error.to_string()))?;
        fs::create_dir_all(folder(repo))?;
        disk::replace(&folder(repo).join("files.json"), &data)?;
        Ok(())
    }
}

/// The entries of the index by path; conflicted files have several.
type Entries = BTreeMap<Raw, Vec<IndexEntry>>;

fn entries_by_path(repo: &Repository) -> Result<Entries> {
    let mut entries = Entries::new();
    for entry in index_entries(repo)? {
        entries.entry(entry.path.clone()).or_default().push(entry);
    }
    Ok(entries)
}

fn is_flagged(entry: &IndexEntry) -> bool {
    entry.flag.eq_ignore_ascii_case(&b'S')
}

/// Where a file stands after it was put aside.
enum Place<'a> {
    Conflicted,
    Missing,
    /// Git leaves the file alone already.
    Flagged,
    Present(&'a IndexEntry),
}

fn place<'a>(entries: &'a Entries, path: &Raw) -> Place<'a> {
    match entries.get(path).map(Vec::as_slice) {
        None | Some([]) => Place::Missing,
        Some([only]) if is_flagged(only) => Place::Flagged,
        Some([only]) if only.stage == 0 => Place::Present(only),
        Some(_) => Place::Conflicted,
    }
}

fn same_content(a: &Path, b: &Path) -> bool {
    matches!((fs::read(a), fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

/// Operations that go to their target in one step, so that Git names every file in the way at once. All others may meet
/// further ones along the way.
const ONE_STEP: [&str; 6] = [
    "switch",
    "checkout.detached",
    "merge",
    "reset",
    "restore_version",
    "stash.branch",
];

/// Runs an operation. Used by `Repository::mutate`, so it is inside the snapshots.
pub(crate) fn around<T>(
    repo: &Repository,
    action: &str,
    aside: Option<&[String]>,
    run: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if repo.is_bare() {
        return run();
    }
    if let Some(names) = aside {
        // Files that are not concerned stay untouched where possible, since a running program may be watching them
        let named = Some(names).filter(|names| !names.is_empty() && ONE_STEP.contains(&action));
        set_aside(repo, named).inspect_err(|_| settle_quietly(repo))?;
    }
    let result = run().map_err(|error| explain(repo, error));
    settle_quietly(repo);
    result
}

/// The operation is done by then; content that could not go back stays listed as waiting, and the next one tries again.
fn settle_quietly(repo: &Repository) {
    let _ = settle(repo);
}

/// Names of the files Git refused to overwrite.
fn refused_files(message: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut listing = false;
    for line in message.lines() {
        if let Some(name) = line
            .trim_start_matches("error: ")
            .strip_prefix("Entry '")
            .and_then(|rest| rest.split_once("' not uptodate"))
        {
            names.insert(name.0.to_owned());
        } else if line.contains("Your local changes to the following files would be overwritten") {
            listing = true;
        } else if let Some(name) = line.strip_prefix('\t').filter(|_| listing) {
            names.insert(name.to_owned());
        } else {
            listing = false;
        }
    }
    names
}

/// Git's own words send people looking for changes that no list shows, so they are replaced when that is the reason.
fn explain(repo: &Repository, error: GitError) -> GitError {
    let names = refused_files(&error.message);
    if names.is_empty() {
        return error;
    }
    let Ok(files) = repo.kept_paths() else {
        return error;
    };
    let kept: HashSet<String> = files.iter().map(Raw::text).collect();
    // With an ordinary change among them, that one has to be dealt with first
    if !names.iter().all(|name| kept.contains(name)) {
        return error;
    }
    let listed = names.iter().map(String::as_str).collect::<Vec<_>>().join(", ");
    GitError {
        code: ErrorCode::LocalFilesInTheWay,
        message: format!(
            "changes kept on this computer only are in the way of a new version: {listed}\n\n{}",
            error.message
        ),
        hint: Some(
            "Nothing is lost. Repeat it with set_local_aside (--set-local-aside on the command line): their content goes back afterwards, together with what is new."
                .into(),
        ),
        command: error.command,
    }
}

/// Copies the content of the named files, or of all, into the git directory and gives Git back the version it knows.
fn set_aside(repo: &Repository, named: Option<&[String]>) -> Result<()> {
    let entries = entries_by_path(repo)?;
    let mut store = Store::load(repo)?;
    let mut paths: Vec<Raw> = vec![];
    for path in repo.kept_paths()? {
        let full = path.under(repo.root());
        let is_file = fs::symlink_metadata(&full).is_ok_and(|entry| entry.is_file());
        let wanted = named.is_none_or(|named| named.contains(&path.text()));
        // Git does not mind a missing one, and links are not followed
        if !is_file || !wanted || blocker(repo.root(), &path).is_some() {
            continue;
        }
        if store.saved.iter().any(|saved| saved.path == path) {
            continue;
        }
        let Some([entry]) = entries.get(&path).map(Vec::as_slice) else {
            continue;
        };
        fs::create_dir_all(folder(repo))?;
        let copy = format!("{}-{}", crate::journal::now().as_micros(), paths.len());
        let saved = Saved {
            path: path.clone(),
            base: entry.oid.clone(),
            copy,
        };
        fs::copy(&full, saved.content(repo))?;
        store.saved.push(saved);
        paths.push(path);
    }
    if paths.is_empty() {
        return Ok(());
    }
    // Written before anything changes: after a crash the list still leads to the content
    store.write(repo)?;
    let git = || repo.git().writes();
    git()
        .args(["update-index", "--no-skip-worktree", "-z", "--stdin"])
        .stdin(nul_joined(&paths))
        .run()?;
    git()
        .args(["checkout-index", "--force", "--index", "--quiet", "-z", "--stdin"])
        .stdin(nul_joined(&paths))
        .run()?;
    for saved in store.saved.iter().filter(|saved| paths.contains(&saved.path)) {
        fs::copy(saved.path.under(repo.root()), saved.base(repo))?;
    }
    Ok(())
}

/// Brings back what waits, wherever that is possible by now.
fn settle(repo: &Repository) -> Result<()> {
    let mut store = Store::load(repo)?;
    if store.saved.is_empty() {
        return Ok(());
    }
    let entries = entries_by_path(repo)?;
    let states = states_of(repo, &store.saved, &entries)?;
    let mut done = vec![];
    let mut left = vec![];
    let mut returning = vec![];
    for (saved, state) in store.saved.drain(..).zip(states) {
        match state {
            Waiting::Settled => done.push(saved),
            Waiting::Returns => match plan_return(repo, &saved, &entries) {
                Ok(way) => returning.push((saved, way)),
                Err(_) => left.push(saved),
            },
            Waiting::Waits(_) => left.push(saved),
        }
    }
    let hidden: Vec<Raw> = returning
        .iter()
        .filter(|(_, way)| way.stays_apart())
        .map(|(saved, _)| saved.path.clone())
        .collect();
    let flag = |option: &str, paths: &[Raw]| {
        if paths.is_empty() {
            return Ok(());
        }
        // An editor that saw the operation change files may be looking at the index right now
        wait_for_index(&repo.git_dir().join("index.lock"));
        repo.git()
            .writes()
            .args(["update-index", option, "-z", "--stdin"])
            .stdin(nul_joined(paths))
            .run()
            .map(drop)
    };
    // Before the content is back. Without the flag it would be an ordinary change that the next commit takes along, so
    // it rather goes on waiting.
    flag("--skip-worktree", &hidden)?;
    let mut failed = vec![];
    for (saved, way) in returning {
        let stays_apart = way.stays_apart();
        if put_back(repo, &saved, way, &mut store.overlaps).is_ok() {
            done.push(saved);
        } else {
            if stays_apart {
                failed.push(saved.path.clone());
            }
            left.push(saved);
        }
    }
    store.saved = left;
    let unflagged = flag("--no-skip-worktree", &failed);
    store.write(repo)?;
    unflagged?;
    // Only once nothing refers to them any more
    for saved in done {
        let _ = fs::remove_file(saved.content(repo));
        let _ = fs::remove_file(saved.base(repo));
    }
    Ok(())
}

/// What can become of content that was put aside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    /// It is where it belongs, for example after an undo.
    Settled,
    Returns,
    Waits(LocalState),
}

fn states_of(repo: &Repository, saved: &[Saved], entries: &Entries) -> Result<Vec<Waiting>> {
    if saved.is_empty() {
        return Ok(vec![]);
    }
    let present: Vec<&Raw> = saved
        .iter()
        .map(|saved| &saved.path)
        .filter(|path| matches!(place(entries, path), Place::Present(_)))
        .collect();
    let changed: HashSet<Raw> = if present.is_empty() {
        HashSet::new()
    } else {
        let paths = present.iter().map(|path| path.text());
        let output = repo
            .git()
            .args([
                LITERAL,
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                "--no-ext-diff",
            ])
            .arg("--")
            .args(paths)
            .run()?;
        nul_split(&output.stdout).collect()
    };
    let missing: Vec<&Raw> = saved
        .iter()
        .map(|saved| &saved.path)
        .filter(|path| matches!(place(entries, path), Place::Missing))
        .collect();
    let ignored: HashSet<Raw> = if missing.is_empty() {
        HashSet::new()
    } else {
        let output = repo
            .git()
            .args(["check-ignore", "-z", "--stdin"])
            .stdin(nul_joined(missing))
            .output()?;
        nul_split(&output.stdout).collect()
    };
    Ok(saved
        .iter()
        .map(|saved| {
            let full = saved.path.under(repo.root());
            match place(entries, &saved.path) {
                Place::Conflicted => Waiting::Waits(LocalState::WaitingForConflict),
                Place::Flagged if same_content(&full, &saved.content(repo)) => Waiting::Settled,
                Place::Flagged => Waiting::Waits(LocalState::WaitingForChanges),
                Place::Present(_) if changed.contains(&saved.path) => {
                    Waiting::Waits(LocalState::WaitingForChanges)
                }
                Place::Present(_) => Waiting::Returns,
                // As an ordinary new file it would end up in the next commit, unless a rule keeps it out
                Place::Missing if ignored.contains(&saved.path) && fs::symlink_metadata(&full).is_err() => {
                    Waiting::Returns
                }
                Place::Missing => Waiting::Waits(LocalState::WaitingForFile),
            }
        })
        .collect())
}

/// How content that was put aside gets back to its file.
enum Way {
    /// The new version contains the local change, so nothing is left to be kept.
    Arrived,
    /// Git does not know the file any more, so there is nothing to hide from it.
    Unknown,
    Unchanged,
    /// Together with what is new in the file.
    Merged(Vec<u8>),
    Overlaps(Overlap),
}

impl Way {
    /// Whether Git has to be told to leave the file alone.
    fn stays_apart(&self) -> bool {
        !matches!(self, Self::Arrived | Self::Unknown)
    }
}

/// Changes nothing.
fn plan_return(repo: &Repository, saved: &Saved, entries: &Entries) -> Result<Way> {
    let full = saved.path.under(repo.root());
    if blocker(repo.root(), &saved.path).is_some() {
        return Err(GitError::invalid("the folder of the file is a link"));
    }
    let content = saved.content(repo);
    let Place::Present(entry) = place(entries, &saved.path) else {
        return Ok(Way::Unknown);
    };
    if entry.oid == saved.base {
        return Ok(Way::Unchanged);
    }
    let merged = repo
        .git()
        .args(["merge-file", "-p", "-q"])
        .args([&content, &saved.base(repo), &full])
        .output()?;
    // The number of conflicts, or 255 for files that are not text
    if merged.code != 0 {
        return Ok(Way::Overlaps(Overlap {
            path: saved.path.clone(),
            theirs: entry.oid.clone(),
            content: digest(fs::read(&content)?),
        }));
    }
    if fs::read(&full)? == merged.stdout {
        return Ok(Way::Arrived);
    }
    Ok(Way::Merged(merged.stdout))
}

fn put_back(repo: &Repository, saved: &Saved, way: Way, overlaps: &mut Vec<Overlap>) -> Result<()> {
    if way.stays_apart() || matches!(way, Way::Arrived) {
        overlaps.retain(|overlap| overlap.path != saved.path);
    }
    if matches!(way, Way::Arrived) {
        return Ok(());
    }
    let full = saved.path.under(repo.root());
    disk::copy(&saved.content(repo), &full)?;
    match way {
        Way::Merged(text) => disk::replace(&full, &text)?,
        Way::Overlaps(overlap) => overlaps.push(overlap),
        Way::Arrived | Way::Unknown | Way::Unchanged => {}
    }
    Ok(())
}

impl Repository {
    /// Whether `skip-worktree` means that only a part of the files is checked out. Git then manages the flag itself and
    /// takes it from every file that exists.
    fn flag_is_taken(&self) -> Result<bool> {
        if !self.git_dir().join("info").join("sparse-checkout").exists() {
            return Ok(false);
        }
        Ok(self.sparse_checkout()?.enabled)
    }

    /// Files Git was told to leave alone.
    fn kept_paths(&self) -> Result<Vec<Raw>> {
        if self.is_bare() || self.flag_is_taken()? {
            return Ok(vec![]);
        }
        Ok(index_entries(self)?
            .into_iter()
            .filter(|entry| is_flagged(entry) && entry.stage == 0)
            .map(|entry| entry.path)
            .collect())
    }

    /// Files whose changes are kept on this computer only, sorted by path. Also lists those hidden with
    /// `git update-index --skip-worktree` elsewhere. Starts no process while there are none.
    pub fn local_files(&self) -> Result<Vec<LocalFile>> {
        if self.is_bare() {
            return Ok(vec![]);
        }
        let store = Store::load(self)?;
        let kept = self.kept_paths()?;
        if kept.is_empty() && store.saved.is_empty() {
            return Ok(vec![]);
        }
        let entries = entries_by_path(self)?;
        let mut files = BTreeMap::new();
        for path in kept {
            let full = path.under(self.root());
            let overlaps = || {
                let known = store.overlaps.iter().find(|overlap| overlap.path == path);
                known.is_some_and(|overlap| {
                    matches!(place(&entries, &path), Place::Flagged)
                        && entries[&path][0].oid == overlap.theirs
                        && fs::read(&full).is_ok_and(|data| digest(data) == overlap.content)
                })
            };
            let state = if fs::symlink_metadata(&full).is_err() {
                LocalState::Deleted
            } else if overlaps() {
                LocalState::Overlaps
            } else {
                LocalState::Kept
            };
            files.insert(path, state);
        }
        for (saved, state) in store.saved.iter().zip(states_of(self, &store.saved, &entries)?) {
            match state {
                Waiting::Waits(state) => {
                    files.insert(saved.path.clone(), state);
                }
                // The conflict was resolved elsewhere, and the next operation brings it back
                Waiting::Returns => {
                    files.insert(saved.path.clone(), LocalState::WaitingForChanges);
                }
                Waiting::Settled => {}
            }
        }
        Ok(files
            .into_iter()
            .map(|(path, state)| LocalFile {
                path: path.text(),
                state,
            })
            .collect())
    }

    /// The files an error of the kind `LocalFilesInTheWay` is about.
    pub fn local_files_in_the_way(error: &GitError) -> Vec<String> {
        if error.code != ErrorCode::LocalFilesInTheWay {
            return vec![];
        }
        refused_files(&error.message).into_iter().collect()
    }

    /// Keeps the changes of tracked files on this computer: they leave the list of changes and no commit takes them
    /// along. What was staged for them is unstaged. For a file that already is kept, this notes that a new version which
    /// touched the same lines has been dealt with.
    pub fn keep_local(&self, paths: &[String]) -> Result<()> {
        self.require_worktree()?;
        if paths.is_empty() {
            return Err(GitError::invalid("name at least one file"));
        }
        let paths = clean_paths(paths)?;
        if self.flag_is_taken()? {
            return Err(GitError::invalid(
                "only a part of the files is checked out here, and Git uses the same mark for that",
            )
            .with_hint("Bring back all files first, then keep the changes on this computer."));
        }
        self.mutate("local.keep", &summary(&paths), |git| {
            let staged = self.check_keepable(&paths)?;
            if !staged.is_empty() {
                git.clone()
                    .args([LITERAL, "reset", "-q"])
                    .args(FROM_STDIN)
                    .stdin(nul_joined(&staged))
                    .run()?;
            }
            git.args(["update-index", "--skip-worktree", "-z", "--stdin"])
                .stdin(nul_joined(&paths))
                .run()?;
            let mut store = Store::load(self)?;
            let before = store.overlaps.len();
            store.overlaps.retain(|overlap| !paths.contains(&overlap.path));
            if store.overlaps.len() != before {
                store.write(self)?;
            }
            Ok(())
        })
    }

    /// Refuses what cannot be kept, before anything changes. Returns the files that have something staged.
    fn check_keepable(&self, paths: &[Raw]) -> Result<Vec<Raw>> {
        let entries = entries_by_path(self)?;
        let output = self
            .git()
            .args(["diff", "--cached", "--name-status", "-z", "--no-renames"])
            .run()?;
        let mut staged = BTreeMap::new();
        let mut fields = nul_split(&output.stdout);
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            staged.insert(path, status.0 == b"A");
        }
        let saved = Store::load(self)?.saved;
        for path in paths {
            let name = path.text();
            if saved.iter().any(|saved| saved.path == *path) {
                return Err(GitError::new(
                    ErrorCode::Conflict,
                    format!("earlier content of {name} is still waiting to come back"),
                )
                .with_hint("Bring it back first."));
            }
            let new = staged.get(path) == Some(&true);
            match entries.get(path).map(Vec::as_slice) {
                _ if new => {
                    return Err(not_recorded(&name));
                }
                None if staged.contains_key(path) => {}
                None | Some([]) => return Err(not_recorded(&name)),
                Some([only]) if only.stage == 0 => {
                    if !matches!(only.mode.as_str(), "100644" | "100755") {
                        return Err(GitError::invalid(format!("{name} is a link or a submodule")));
                    }
                }
                Some(_) => {
                    return Err(
                        GitError::new(ErrorCode::Conflict, format!("{name} has conflicts"))
                            .with_hint("Resolve the conflicts first."),
                    );
                }
            }
        }
        let staged: Vec<Raw> = paths
            .iter()
            .filter(|path| staged.contains_key(*path))
            .cloned()
            .collect();
        // What a merge brought in is staged as well, and unstaging it would take it out of the merge
        if !staged.is_empty() && self.ongoing()?.is_some() {
            return Err(GitError::new(
                ErrorCode::Conflict,
                "another operation is still in progress and has staged this file",
            )
            .with_hint("Continue or abort it first."));
        }
        Ok(staged)
    }

    /// Lets files take part again: their changes are back in the list. The content on disk stays as it is.
    pub fn track_again(&self, paths: &[String]) -> Result<()> {
        self.require_worktree()?;
        if paths.is_empty() {
            return Err(GitError::invalid("name at least one file"));
        }
        let paths = clean_paths(paths)?;
        self.mutate("local.track", &summary(&paths), |git| {
            let kept: HashSet<Raw> = self.kept_paths()?.into_iter().collect();
            if let Some(other) = paths.iter().find(|path| !kept.contains(path)) {
                return Err(GitError::new(
                    ErrorCode::NotFound,
                    format!("{} is not kept on this computer only", other.text()),
                )
                .with_hint("List the local files to see which are."));
            }
            git.args(["update-index", "--no-skip-worktree", "-z", "--stdin"])
                .stdin(nul_joined(&paths))
                .run()?;
            let mut store = Store::load(self)?;
            let before = store.overlaps.len();
            store.overlaps.retain(|overlap| !paths.contains(&overlap.path));
            if store.overlaps.len() != before {
                store.write(self)?;
            }
            Ok(())
        })
    }

    /// Writes content that waits to disk now, over whatever is there. A file this version does not have becomes an
    /// ordinary new file.
    pub fn put_back_local(&self, paths: &[String]) -> Result<()> {
        self.require_worktree()?;
        let paths = clean_paths(paths)?;
        self.mutate("local.put_back", &summary(&paths), |git| {
            let known = Store::load(self)?.saved;
            // Whatever can go back in the ordinary way takes over what is new in the file as well
            settle(self)?;
            let mut store = Store::load(self)?;
            let entries = entries_by_path(self)?;
            let mut chosen = vec![];
            for path in &paths {
                let Some(saved) = store.saved.iter().find(|saved| saved.path == *path) else {
                    if known.iter().any(|saved| saved.path == *path) {
                        continue;
                    }
                    return Err(GitError::new(
                        ErrorCode::NotFound,
                        format!("no content of {} is waiting", path.text()),
                    ));
                };
                if matches!(place(&entries, path), Place::Conflicted) {
                    return Err(
                        GitError::new(ErrorCode::Conflict, format!("{} has conflicts", path.text()))
                            .with_hint("Resolve the conflicts first; the content then comes back by itself."),
                    );
                }
                let full = path.under(self.root());
                // No snapshot has it if a rule ignores it
                if matches!(place(&entries, path), Place::Missing) && fs::symlink_metadata(&full).is_ok() {
                    return Err(GitError::new(
                        ErrorCode::AlreadyExists,
                        format!("{} already exists", path.text()),
                    )
                    .with_hint("Move this file away, then retry."));
                }
                if blocker(self.root(), path).is_some() {
                    return Err(GitError::invalid(format!(
                        "the folder of {} is a link",
                        path.text()
                    )));
                }
                chosen.push(saved.clone());
            }
            self.refuse_unsaveable(&paths)?;
            let mut kept = vec![];
            for saved in &chosen {
                disk::copy(&saved.content(self), &saved.path.under(self.root()))?;
                if !matches!(place(&entries, &saved.path), Place::Missing) {
                    kept.push(saved.path.clone());
                }
            }
            if !kept.is_empty() {
                git.args(["update-index", "--skip-worktree", "-z", "--stdin"])
                    .stdin(nul_joined(&kept))
                    .run()?;
            }
            store.saved.retain(|saved| !paths.contains(&saved.path));
            store.write(self)?;
            for saved in chosen {
                let _ = fs::remove_file(saved.content(self));
                let _ = fs::remove_file(saved.base(self));
            }
            Ok(())
        })
    }

    /// What is different here from the version everybody has.
    pub fn local_diff(&self, path: &str, options: DiffOptions) -> Result<FileDiff> {
        let raw = clean_paths(&[path.to_owned()])?.remove(0);
        if let Some(saved) = Store::load(self)?
            .saved
            .into_iter()
            .find(|saved| saved.path == raw)
        {
            return self.saved_diff(path, &saved, options);
        }
        let view = self.unhidden_view(&raw)?;
        view.file_diff(&DiffSource::Unstaged, path, options)
    }

    /// The same for content that waits: against the version it is based on.
    fn saved_diff(&self, path: &str, saved: &Saved, options: DiffOptions) -> Result<FileDiff> {
        let place = tempfile::Builder::new().prefix("gitxium-").tempdir()?;
        let sides = ["a", "b"].map(|side| place.path().join(side));
        for (source, side) in [saved.base(self), saved.content(self)].iter().zip(&sides) {
            fs::copy(source, side)?;
        }
        let output = crate::diff::diff_base(self.git())
            .args(["diff", "--no-index"])
            .arg("--")
            .args(&sides)
            .output()?;
        let change = crate::model::FileChange {
            path: path.to_owned(),
            old_path: None,
            kind: crate::model::ChangeKind::Modified,
            additions: None,
            deletions: None,
            is_submodule: false,
        };
        Ok(crate::diff::parse_file_patch(
            change,
            &output.text(),
            options.max_lines,
        ))
    }

    /// Looks at the repository as if a file was not hidden.
    fn unhidden_view(&self, path: &Raw) -> Result<Self> {
        let overlay: Overlay = self.scratch_index(false)?;
        let view = self.with_overlay(overlay);
        view.git()
            .writes()
            .args(["update-index", "--no-skip-worktree", "-z", "--stdin"])
            .stdin(nul_joined([path]))
            .run()?;
        Ok(view)
    }
}

fn not_recorded(name: &str) -> GitError {
    GitError::new(
        ErrorCode::NotFound,
        format!("{name} is not part of any version yet"),
    )
    .with_hint("Only changes to files that others have can be kept apart. Ignore a new file instead.")
}

#[cfg(test)]
mod tests;
