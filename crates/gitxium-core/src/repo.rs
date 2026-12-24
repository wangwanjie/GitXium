//! Repository handle and the entry point for mutations.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use crate::{
    candidate::Overlay,
    error::{GitError, Result},
    fingerprint::Execution,
    model::{Actor, Oid},
    runner::Git,
};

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

/// Cheap to clone and safe to share across threads.
#[derive(Debug, Clone)]
pub struct Repository {
    inner: Arc<Inner>,
    actor: Actor,
    /// Set for the view of a commit that has not been made; such a view is read-only.
    overlay: Option<Arc<Overlay>>,
    execution: Option<Arc<Execution>>,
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
        let output = Git::at(dir)
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--is-bare-repository",
                "--git-dir",
                "--git-common-dir",
            ])
            .run()?
            .text();
        let mut lines = output.lines();
        let bare = lines.next() == Some("true");
        let (Some(git_dir), Some(common_dir)) = (lines.next(), lines.next()) else {
            return Err(GitError::invalid("unexpected rev-parse output"));
        };
        let git_dir = PathBuf::from(git_dir);
        let root = if bare {
            git_dir.clone()
        } else {
            PathBuf::from(
                Git::at(dir)
                    .args(["rev-parse", "--path-format=absolute", "--show-toplevel"])
                    .run()?
                    .line(),
            )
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
            overlay: None,
            execution: None,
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

    /// A handle for one operation that is checked against its preview and reports its journal entry.
    pub fn with_execution(mut self, execution: Arc<Execution>) -> Self {
        self.execution = Some(execution);
        self
    }

    pub(crate) fn execution(&self) -> Option<&Execution> {
        self.execution.as_deref()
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

    pub fn name(&self) -> String {
        self.root()
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
    }

    /// A read-only command.
    pub fn git(&self) -> Git {
        let git = Git::at(self.root());
        match &self.overlay {
            Some(overlay) => overlay.apply(git),
            None => git,
        }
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
        let entry = crate::journal::begin(self, action, target)?;
        let result = run(self.git().writes());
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

/// Validates a revision expression supplied by the user.
pub fn check_revision(revision: &str) -> Result<()> {
    if revision.is_empty() || revision.starts_with('-') || revision.contains(['\0', '\n']) {
        return Err(GitError::invalid(format!("invalid revision: {revision:?}")));
    }
    Ok(())
}
