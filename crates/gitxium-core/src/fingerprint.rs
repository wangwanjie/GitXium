//! What a decision was based on, so that carrying it out can be refused once that has changed.
//!
//! A preview records the fingerprint of everything it looked at. A handle made with `Repository::with_execution`
//! compares it again after it holds the write lock and before the first change. Reading one changes nothing.

use std::{
    collections::BTreeMap,
    fs,
    io::Read as _,
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::{
    error::{GitError, Result},
    handover::plain,
    index::{clean_paths, covers},
    journal::{Raw, nul_split},
    repo::Repository,
    runner::Git,
};

/// Larger files are told apart by size and time; reading them on every check would take too long.
const HASH_LIMIT: u64 = 8 << 20;

/// Files that describe an unfinished merge, rebase, cherry-pick or revert and how far it got.
const ONGOING: [&str; 9] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "REBASE_HEAD",
    "rebase-merge/head-name",
    "rebase-merge/done",
    "rebase-apply/head-name",
    "rebase-apply/next",
    "sequencer/todo",
];

/// SHA-256 as hexadecimal digits.
pub fn digest(data: impl AsRef<[u8]>) -> String {
    hex(Sha256::digest(data))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
}

/// One thing an operation depends on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Watch {
    /// The checked out commit and branch.
    Head,
    /// Progress of an unfinished merge, rebase or similar.
    Ongoing,
    /// Index entries of these paths; an empty list means all of them.
    Index(Vec<String>),
    /// Content of changed and untracked files below these paths; an empty list means all of them.
    Files(Vec<String>),
    /// All local branches and what they track.
    Branches,
    /// The commit a name stands for.
    Revision(String),
    Stash(usize),
    /// The latest operation of this worktree.
    Journal,
    /// Addresses and settings of the remotes.
    Remotes,
    /// What the current branch tracks, as of the last fetch.
    Upstream,
    /// The three sides and the file of one conflict.
    Conflict(String),
    /// Everything in another worktree.
    Worktree(PathBuf),
}

/// Named parts, so that a mismatch can say what changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fingerprint(pub BTreeMap<String, String>);

impl Fingerprint {
    /// Names of the parts that differ.
    pub fn changed(&self, now: &Self) -> Vec<String> {
        self.0
            .keys()
            .chain(now.0.keys().filter(|name| !self.0.contains_key(*name)))
            .filter(|name| self.0.get(*name) != now.0.get(*name))
            .cloned()
            .collect()
    }
}

/// Accompanies one operation: what must still be true when it starts, and which journal entry it wrote.
#[derive(Debug, Default)]
pub struct Execution {
    expected: Option<(Vec<Watch>, Fingerprint)>,
    /// Checked once: afterwards the operation itself changes the state.
    checked: AtomicBool,
    request: Option<String>,
    pub(crate) plan_id: Option<String>,
    pub(crate) request_id: Option<String>,
    entry: OnceLock<String>,
}

impl Execution {
    /// `request` is stored in the journal, so an interrupted request can be found again.
    pub fn new(request: Option<String>) -> Self {
        Self {
            request,
            ..Self::default()
        }
    }

    /// The plan this carries out and the name the caller gave the request, for whoever reads the journal later.
    pub fn from_call(mut self, plan_id: Option<String>, request_id: Option<String>) -> Self {
        self.plan_id = plan_id;
        self.request_id = request_id.map(|id| plain(&id));
        self
    }

    pub fn expecting(mut self, watched: Vec<Watch>, state: Fingerprint) -> Self {
        self.expected = Some((watched, state));
        self
    }

    /// The journal entry, once the operation has started.
    pub fn entry(&self) -> Option<&str> {
        self.entry.get().map(String::as_str)
    }

    pub(crate) fn request(&self) -> Option<&str> {
        self.request.as_deref()
    }

    pub(crate) fn started(&self, entry: &str) {
        let _ = self.entry.set(entry.to_owned());
    }

    /// Called with the write lock held and before anything is recorded.
    pub(crate) fn check(&self, repo: &Repository) -> Result<()> {
        let Some((watched, expected)) = &self.expected else {
            return Ok(());
        };
        if self.checked.load(Ordering::Relaxed) {
            return Ok(());
        }
        let changed = expected.changed(&repo.fingerprint(watched)?);
        if !changed.is_empty() {
            return Err(GitError::stale(changed.join(", ")));
        }
        self.checked.store(true, Ordering::Relaxed);
        Ok(())
    }
}

impl Repository {
    /// The current state of everything in `watched`.
    pub fn fingerprint(&self, watched: &[Watch]) -> Result<Fingerprint> {
        let mut parts = BTreeMap::new();
        for watch in watched {
            match watch {
                Watch::Head => {
                    parts.insert("head".into(), self.commit_of("HEAD")?);
                    let branch = self.current_branch()?.unwrap_or_else(|| "(detached)".into());
                    parts.insert("branch".into(), branch);
                }
                Watch::Ongoing => {
                    parts.insert("ongoing".into(), self.ongoing_state()?);
                }
                Watch::Index(paths) => {
                    parts.insert("index".into(), self.index_state(paths)?);
                }
                Watch::Files(paths) => {
                    parts.insert("files".into(), self.files_state(paths)?);
                }
                Watch::Branches => {
                    let heads = self
                        .git()
                        .args(["for-each-ref", "--format=%(refname) %(objectname) %(upstream)"])
                        .arg("refs/heads")
                        .run()?;
                    parts.insert("branches".into(), digest(heads.stdout));
                }
                Watch::Revision(name) => {
                    parts.insert(format!("ref {name}"), self.commit_of(name)?);
                }
                Watch::Stash(index) => {
                    let stash = self.stashes()?.into_iter().find(|stash| stash.index == *index);
                    let id = stash.map_or_else(|| "none".to_owned(), |stash| stash.id);
                    parts.insert(format!("stash {index}"), id);
                }
                Watch::Journal => {
                    let latest = self.journal(1)?.pop();
                    let id = latest.map_or_else(|| "none".to_owned(), |entry| entry.id);
                    parts.insert("journal".into(), id);
                }
                Watch::Remotes => {
                    let settings = self
                        .git()
                        .args(["config", "-z", "--get-regexp", r"^(remote|url)\."])
                        .output()?;
                    parts.insert("remotes".into(), digest(settings.stdout));
                }
                Watch::Upstream => {
                    let tracked = match self.current_branch()? {
                        Some(branch) => self.upstream_of(&branch)?,
                        None => None,
                    };
                    let state = format!("{tracked:?} {}", self.commit_of("@{upstream}")?);
                    parts.insert("upstream".into(), digest(state));
                }
                Watch::Conflict(path) => {
                    parts.insert(format!("conflict {path}"), self.conflict_version(path)?);
                }
                Watch::Worktree(path) => {
                    let state = match Self::open(path) {
                        Ok(other) => {
                            let all = [
                                Watch::Head,
                                Watch::Ongoing,
                                Watch::Index(vec![]),
                                Watch::Files(vec![]),
                            ];
                            digest(format!("{:?} {:?}", other.root(), other.fingerprint(&all)?))
                        }
                        Err(_) => "none".into(),
                    };
                    parts.insert("worktree".into(), state);
                }
            }
        }
        Ok(Fingerprint(parts))
    }

    fn commit_of(&self, name: &str) -> Result<String> {
        crate::repo::check_revision(name)?;
        let spec = format!("{name}^{{commit}}");
        let output = self
            .git()
            .args(["rev-parse", "--verify", "-q", "--end-of-options", &spec])
            .output()?;
        Ok(if output.code == 0 {
            output.line()
        } else {
            "none".into()
        })
    }

    fn ongoing_state(&self) -> Result<String> {
        let mut data = vec![];
        for name in ONGOING {
            match fs::read(self.git_dir().join(name)) {
                Ok(content) => {
                    data.extend_from_slice(format!("{name} {}\n", digest(content)).as_bytes());
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(if data.is_empty() {
            "none".into()
        } else {
            digest(data)
        })
    }

    fn index_state(&self, paths: &[String]) -> Result<String> {
        if self.is_bare() {
            return Ok("none".into());
        }
        let paths = clean_paths(paths)?;
        let output = self.git().args(["ls-files", "-s", "-z"]).run()?;
        let mut hasher = Sha256::new();
        // `<mode> <object> <stage>\t<path>`; neither times nor other volatile details
        for record in output.stdout.split(|byte| *byte == 0) {
            let Some(tab) = record.iter().position(|byte| *byte == b'\t') else {
                continue;
            };
            if covers(&paths, &Raw::from(&record[tab + 1..])) {
                hasher.update(record);
                hasher.update([0]);
            }
        }
        Ok(hex(hasher.finalize()))
    }

    fn files_state(&self, paths: &[String]) -> Result<String> {
        if self.is_bare() {
            return Ok("none".into());
        }
        let paths = clean_paths(paths)?;
        let output = self
            .git()
            .args(["ls-files", "-z", "-m", "-o", "--exclude-standard"])
            .run()?;
        let mut changed: Vec<Raw> = nul_split(&output.stdout)
            .filter(|path| covers(&paths, path))
            .collect();
        // Conflicted files are listed once per side
        changed.sort();
        changed.dedup();
        let mut hasher = Sha256::new();
        for path in changed {
            hasher.update(path.0.len().to_le_bytes());
            hasher.update(&path.0);
            hasher.update(file_state(&path.under(self.root())));
        }
        Ok(hex(hasher.finalize()))
    }
}

/// Type, permissions and content of whatever is at this path.
fn file_state(path: &Path) -> String {
    let read = || -> std::io::Result<String> {
        let meta = path.symlink_metadata()?;
        #[cfg(unix)]
        let mode = std::os::unix::fs::PermissionsExt::mode(&meta.permissions());
        #[cfg(not(unix))]
        let mode = u32::from(meta.permissions().readonly());
        let content = if meta.is_symlink() {
            digest(fs::read_link(path)?.as_os_str().as_encoded_bytes())
        } else if meta.is_dir() {
            // A submodule or a repository inside this one
            let head = Git::at(path).args(["rev-parse", "HEAD"]).output();
            head.map_or_else(|_| "folder".into(), |output| output.line())
        } else if meta.len() > HASH_LIMIT {
            format!("{} {:?}", meta.len(), meta.modified()?)
        } else {
            let mut data = vec![];
            fs::File::open(path)?.read_to_end(&mut data)?;
            digest(data)
        };
        Ok(format!("{mode:o} {content};"))
    };
    // A file that is gone or closed off is a state too
    read().unwrap_or_else(|error| format!("{:?};", error.kind()))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{error::ErrorCode, testing::TestRepo};

    fn seeded() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("a.txt", "a\n", "first");
        repo.commit("b.txt", "b\n", "second");
        repo
    }

    fn expecting(repo: &TestRepo, watched: &[Watch]) -> (Repository, Arc<Execution>) {
        let state = repo.repo.fingerprint(watched).unwrap();
        let execution = Arc::new(Execution::new(Some("req".into())).expecting(watched.to_vec(), state));
        (repo.repo.clone().with_execution(execution.clone()), execution)
    }

    #[test]
    fn only_watched_paths_matter() {
        let repo = seeded();
        repo.write("b.txt", "b2\n");
        let watched = [
            Watch::Head,
            Watch::Index(vec!["b.txt".into()]),
            Watch::Files(vec!["b.txt".into()]),
        ];
        let before = repo.repo.fingerprint(&watched).unwrap();
        repo.write("a.txt", "a2\n");
        repo.git(&["add", "a.txt"]);
        assert_eq!(repo.repo.fingerprint(&watched).unwrap(), before);
        // The same length and possibly the same timestamp
        repo.write("b.txt", "b3\n");
        let now = repo.repo.fingerprint(&watched).unwrap();
        assert_eq!(before.changed(&now), ["files"]);
        repo.git(&["add", "b.txt"]);
        let now = repo.repo.fingerprint(&watched).unwrap();
        assert_eq!(before.changed(&now), ["files", "index"]);
        // The same commit on another branch is another target
        repo.git(&["switch", "-q", "-c", "topic"]);
        let now = repo.repo.fingerprint(&watched).unwrap();
        assert!(before.changed(&now).contains(&"branch".to_owned()));
    }

    #[test]
    fn a_stale_execution_changes_and_records_nothing() {
        let repo = seeded();
        repo.write("b.txt", "mine\n");
        let watched = [Watch::Head, Watch::Files(vec![])];
        let (handle, execution) = expecting(&repo, &watched);
        repo.write("b.txt", "more\n");
        let error = handle.discard(&[]).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        assert!(error.message.contains("files"), "{}", error.message);
        assert_eq!(repo.read("b.txt"), "more\n");
        assert!(repo.repo.journal(10).unwrap().is_empty());
        assert_eq!(execution.entry(), None);

        let (handle, execution) = expecting(&repo, &watched);
        handle.discard(&[]).unwrap();
        assert_eq!(repo.read("b.txt"), "b\n");
        let entry = execution.entry().unwrap();
        let outcome = repo.repo.operation(entry).unwrap();
        assert!(outcome.finished && outcome.entry.changed && outcome.entry.undoable);
        let found = repo.repo.operation_of_request("req").unwrap().unwrap();
        assert_eq!(found.entry.id, entry);
        assert!(repo.repo.operation_of_request("other").unwrap().is_none());
    }

    #[test]
    fn undo_is_checked_as_well() {
        let repo = seeded();
        repo.write("b.txt", "one\n");
        repo.repo.stage(&[]).unwrap();
        let (handle, _) = expecting(&repo, &[Watch::Journal]);
        repo.repo.unstage(&[]).unwrap();
        assert_eq!(handle.undo().unwrap_err().code, ErrorCode::StalePlan);
        let (handle, execution) = expecting(&repo, &[Watch::Journal]);
        let entry = handle.undo().unwrap();
        assert_eq!(execution.entry(), Some(entry.id.as_str()));
    }

    #[test]
    fn taking_a_fingerprint_writes_nothing() {
        let repo = seeded();
        repo.write("new.txt", "new\n");
        let index = fs::read(repo.path().join(".git/index")).unwrap();
        let objects = repo.git(&["count-objects", "-v"]);
        repo.repo
            .fingerprint(&[
                Watch::Head,
                Watch::Ongoing,
                Watch::Index(vec![]),
                Watch::Files(vec![]),
                Watch::Revision("HEAD~1".into()),
                Watch::Stash(0),
                Watch::Journal,
                Watch::Remotes,
                Watch::Upstream,
                Watch::Worktree(repo.sibling("nowhere")),
            ])
            .unwrap();
        assert_eq!(fs::read(repo.path().join(".git/index")).unwrap(), index);
        assert_eq!(repo.git(&["count-objects", "-v"]), objects);
        assert!(!repo.path().join(".git/gitxium").exists());
    }
}
