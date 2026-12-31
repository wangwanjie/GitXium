//! Repository handle and the entry point for mutations.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    candidate::Overlay,
    error::{GitError, Result},
    fingerprint::Execution,
    model::{Actor, Oid},
    runner::Git,
};

/// How long a change waits for another program that holds the index.
const INDEX_PATIENCE: Duration = Duration::from_secs(5);
/// Nobody holds the index for this long; whoever took the lock has crashed.
const ABANDONED_AFTER: Duration = Duration::from_secs(60);

#[derive(Debug)]
struct Inner {
    /// Worktree root, or the git directory for bare repositories.
    root: PathBuf,
    git_dir: PathBuf,
    common_dir: PathBuf,
    bare: bool,
    /// Serializes writes within this process, avoiding lock contention and interleaved snapshots.
    write_lock: Mutex<()>,
}

type Check = dyn Fn(&Repository) -> Result<()> + Send + Sync;

/// Something that must still be true when a mutation starts.
#[derive(Clone)]
struct Precondition {
    /// Names the object in the journal, where the operation itself would only record an ID.
    target: Option<String>,
    check: Arc<Check>,
}

impl std::fmt::Debug for Precondition {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Precondition")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

/// Cheap to clone and safe to share across threads.
#[derive(Debug, Clone)]
pub struct Repository {
    inner: Arc<Inner>,
    actor: Actor,
    /// Commands must not contact a remote, not even to complete a partial clone.
    offline: bool,
    /// Set for the view of a commit that has not been made; such a view is read-only.
    overlay: Option<Arc<Overlay>>,
    precondition: Option<Precondition>,
    execution: Option<Arc<Execution>>,
    /// Changes kept on this computer only make way for an operation and come back after it. These files where that is
    /// enough, all when empty.
    local_files_aside: Option<Arc<[String]>>,
}

impl Repository {
    /// Finds and opens the repository containing the given path.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let dir = if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let git = Git::at(dir).args([
            "rev-parse",
            "--path-format=absolute",
            "--is-bare-repository",
            "--git-dir",
            "--git-common-dir",
            // Fails without a worktree, after the answers above
            "--show-toplevel",
        ]);
        let output = git.clone().output()?;
        let text = output.text();
        let mut lines = text.lines();
        let bare = lines.next() == Some("true");
        let (Some(git_dir), Some(common_dir)) = (lines.next(), lines.next()) else {
            git.run()?;
            return Err(GitError::invalid("unexpected rev-parse output"));
        };
        let git_dir = PathBuf::from(git_dir);
        let root = match lines.next() {
            _ if bare => git_dir.clone(),
            Some(root) if output.code == 0 => PathBuf::from(root),
            _ => {
                // Inside the git directory, for example; this names the reason
                git.run()?;
                return Err(GitError::invalid("unexpected rev-parse output"));
            }
        };
        Ok(Self {
            inner: Arc::new(Inner {
                root,
                git_dir,
                common_dir: PathBuf::from(common_dir),
                bare,
                write_lock: Mutex::new(()),
            }),
            actor: Actor::User,
            offline: false,
            overlay: None,
            precondition: None,
            execution: None,
            local_files_aside: None,
        })
    }

    pub fn init(path: impl AsRef<Path>) -> Result<Self> {
        std::fs::create_dir_all(path.as_ref())?;
        Git::at(path.as_ref())
            .writes()
            .args(["init", "-b", "main"])
            .run()?;
        Self::open(path)
    }

    /// Sets who performs operations; recorded in the journal.
    pub fn with_actor(mut self, actor: Actor) -> Self {
        self.actor = actor;
        self
    }

    /// A handle for looking only: objects a partial clone left out are reported as missing instead of being downloaded.
    pub fn offline(&self) -> Self {
        Self {
            offline: true,
            ..self.clone()
        }
    }

    /// A handle for one operation that is checked against its preview and reports its journal entry.
    pub fn with_execution(mut self, execution: Arc<Execution>) -> Self {
        self.execution = Some(execution);
        self
    }

    /// A handle whose operations put changes kept on this computer only aside first, and back afterwards. `names` are the
    /// files known to be in the way; empty for all.
    pub fn setting_local_files_aside(&self, names: &[String]) -> Self {
        Self {
            local_files_aside: Some(names.into()),
            ..self.clone()
        }
    }

    pub fn sets_local_files_aside(&self) -> bool {
        self.local_files_aside.is_some()
    }

    pub fn execution(&self) -> Option<&Execution> {
        self.execution.as_deref()
    }

    /// A handle whose mutations run `check` first, when no other writer can interfere any more, and change nothing
    /// when it fails. This is how an operation is tied to the preview the user agreed to.
    pub(crate) fn only_if(
        &self,
        target: Option<String>,
        check: impl Fn(&Repository) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self {
            precondition: Some(Precondition {
                target,
                check: Arc::new(check),
            }),
            ..self.clone()
        }
    }

    pub(crate) fn is_offline(&self) -> bool {
        self.offline
    }

    /// Runs with the write lock held and before anything is recorded, so a stale preview leaves no trace.
    pub(crate) fn check_basis(&self) -> Result<()> {
        if let Some(execution) = &self.execution {
            execution.check(self)?;
        }
        let Some(precondition) = &self.precondition else {
            return Ok(());
        };
        let plain = Self {
            precondition: None,
            execution: None,
            ..self.clone()
        };
        (precondition.check)(&plain)
    }

    pub fn actor(&self) -> Actor {
        self.actor
    }

    pub fn root(&self) -> &Path {
        &self.inner.root
    }

    pub fn git_dir(&self) -> &Path {
        &self.inner.git_dir
    }

    /// Git directory shared by all worktrees.
    pub fn common_dir(&self) -> &Path {
        &self.inner.common_dir
    }

    pub fn is_bare(&self) -> bool {
        self.inner.bare
    }

    /// For operations that check files out. Asked before anything is recorded, so a refusal leaves no journal entry.
    pub(crate) fn require_worktree(&self) -> Result<()> {
        if self.is_bare() {
            return Err(GitError::no_worktree());
        }
        Ok(())
    }

    pub fn name(&self) -> String {
        self.root()
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    }

    /// A read-only command.
    pub fn git(&self) -> Git {
        let git = Git::at(self.root());
        let git = match &self.overlay {
            Some(overlay) => overlay.apply(git),
            None => git,
        };
        if !self.offline {
            return git;
        }
        // Git before 2.44 does not know the first one, so it is also denied every transport
        git.env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "none")
    }

    pub(crate) fn with_overlay(&self, overlay: Overlay) -> Self {
        Self {
            overlay: Some(Arc::new(overlay)),
            ..self.clone()
        }
    }

    /// Resolves to a commit ID. Rejects input starting with `-` so it cannot be taken as an option.
    pub fn resolve(&self, revision: &str) -> Result<Oid> {
        check_revision(revision)?;
        let spec = format!("{revision}^{{commit}}");
        Ok(self
            .git()
            .args(["rev-parse", "--verify", "--end-of-options", &spec])
            .run()?
            .line())
    }

    /// Every repository mutation goes through here: serialized, snapshotted and journaled.
    /// `action` is a stable identifier; `target` is the object acted on.
    pub fn mutate<T>(&self, action: &str, target: &str, run: impl FnOnce(Git) -> Result<T>) -> Result<T> {
        if self.overlay.is_some() {
            return Err(GitError::invalid("a preview cannot be changed"));
        }
        let _guard = self.exclusive();
        // Longest here, where nobody else is kept waiting; `begin` looks again
        wait_for_index(&self.git_dir().join("index.lock"));
        let named = self
            .precondition
            .as_ref()
            .and_then(|known| known.target.as_deref());
        let entry = crate::journal::begin(self, action, named.unwrap_or(target))?;
        let result = crate::local_files::around(self, action, self.local_files_aside.as_deref(), || {
            run(self.git().writes())
        });
        let recorded = crate::journal::finish(self, entry, result.is_ok());
        // The error of the operation itself matters more than a journal failure
        let value = result?;
        recorded?;
        Ok(value)
    }

    /// Blocks other writers in this process. Not reentrant.
    pub(crate) fn exclusive(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Lets another program finish with the index first, such as an IDE that looks at the status after a build. Git does
/// not wait by itself, it fails at once. A lock that stays, or that a crash left behind, is for Git to report.
pub(crate) fn wait_for_index(lock: &Path) {
    let start = Instant::now();
    while start.elapsed() < INDEX_PATIENCE {
        let age = std::fs::metadata(lock).and_then(|lock| lock.modified());
        let Ok(age) = age.map(|time| time.elapsed().unwrap_or_default()) else {
            return;
        };
        if age > ABANDONED_AFTER {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Validates a revision expression supplied by the user.
pub fn check_revision(revision: &str) -> Result<()> {
    if revision.is_empty() || revision.starts_with('-') || revision.contains(['\0', '\n']) {
        return Err(GitError::invalid(format!("invalid revision: {revision:?}")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::{error::ErrorCode, testing::TestRepo};

    #[test]
    fn a_change_waits_for_another_program_that_holds_the_index() {
        let test = TestRepo::new();
        test.commit("a", "one\n", "one");
        test.git(&["branch", "side"]);
        let lock = test.repo.git_dir().join("index.lock");
        fs::write(&lock, "").unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(400));
                fs::remove_file(&lock).unwrap();
            });
            test.repo.switch("side").unwrap();
        });
        assert_eq!(test.git(&["branch", "--show-current"]), "side");
    }

    #[test]
    fn undo_keeps_what_the_other_program_did_while_it_held_the_index() {
        let test = TestRepo::new();
        test.commit("a", "one\n", "one");
        test.write("b", "mine\n");
        let lock = test.repo.git_dir().join("index.lock");
        fs::write(&lock, "").unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(300));
                // Moves the branch without the index, as a commit does right before it lets go of the lock
                let tree = test.git(&["rev-parse", "HEAD^{tree}"]);
                let commit = test.git(&["commit-tree", "-p", "HEAD", "-m", "terminal", &tree]);
                test.git(&["update-ref", "HEAD", &commit]);
                fs::remove_file(&lock).unwrap();
            });
            test.repo.stage(&["b".into()]).unwrap();
        });
        test.repo.undo().unwrap();
        assert_eq!(test.git(&["log", "-1", "--format=%s"]), "terminal");
        assert_eq!(test.git(&["status", "--porcelain"]), "?? b");
    }

    #[test]
    fn an_abandoned_lock_is_reported_without_waiting() {
        let test = TestRepo::new();
        test.commit("a", "one\n", "one");
        test.git(&["branch", "side"]);
        let lock = fs::File::create(test.repo.git_dir().join("index.lock")).unwrap();
        lock.set_modified(std::time::SystemTime::now() - ABANDONED_AFTER * 2)
            .unwrap();
        let start = Instant::now();
        let error = test.repo.switch("side").unwrap_err();
        assert_eq!(error.code, ErrorCode::Locked);
        assert!(start.elapsed() < INDEX_PATIENCE);
        assert_eq!(test.git(&["branch", "--show-current"]), "main");
    }
}
