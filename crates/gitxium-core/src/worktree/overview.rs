//! What every worktree contains and what removing one would mean. Reads only, apart from `remove_worktree_planned`.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use serde::Serialize;

use super::canonical;
use crate::{
    error::{ErrorCode, GitError, Result},
    journal,
    model::{Ongoing, Worktree},
    repo::Repository,
};

/// Worktrees examined at the same time.
const PARALLEL: usize = 6;
/// Entries looked at per folder when searching for leftovers; a crowded folder must not stall the overview.
const SCANNED: usize = 5000;

/// Whether a folder holds work that is not committed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum WorktreeFiles {
    Clean,
    Changed {
        count: usize,
    },
    /// The folder is gone; only Git's record of it is left.
    Missing,
    /// Nobody can tell, so it counts as if there were changes.
    Unknown {
        reason: String,
    },
}

/// Why a worktree should be left alone right now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum WorktreeUse {
    /// The one this repository was opened from.
    Current,
    /// A merge, rebase or similar is unfinished there.
    Ongoing { operation: Ongoing },
    /// Another Git process is writing there, or crashed while doing so.
    GitRunning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreeInfo {
    #[serde(flatten)]
    pub worktree: Worktree,
    /// Empty when it was locked without giving a reason.
    pub lock_reason: Option<String>,
    pub files: WorktreeFiles,
    pub in_use: Option<WorktreeUse>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WorktreeOverview {
    /// The main worktree comes first.
    pub worktrees: Vec<WorktreeInfo>,
    /// Folders next to the worktrees that used to belong to this repository, but that Git no longer knows.
    pub leftovers: Vec<PathBuf>,
}

/// Why a worktree is not removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum RemovalBlocker {
    Main,
    Current,
    Locked,
    Ongoing,
    GitRunning,
    Changed {
        count: usize,
    },
    /// It could not be established that there are no changes.
    Unknown,
}

/// What removing a worktree would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorktreeRemoval {
    pub path: PathBuf,
    pub branch: Option<String>,
    /// Without a folder, only Git's record of the worktree is removed.
    pub folder: bool,
    /// Ignored files and folders that go away too, such as build output or `.env`.
    pub ignored: Vec<String>,
    /// Commits that no branch or tag leads to.
    pub lonely_commits: usize,
    /// The folder can be moved aside instead of being deleted, so undo can bring back everything in it.
    pub recoverable: bool,
    pub blocker: Option<RemovalBlocker>,
}

impl Repository {
    /// Examines all worktrees and looks for leftover folders.
    pub fn worktree_overview(&self) -> Result<WorktreeOverview> {
        let list = self.worktrees()?;
        let admins = journal::linked_worktrees(self);
        let mut worktrees = vec![];
        for chunk in list.chunks(PARALLEL) {
            let infos = std::thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|worktree| scope.spawn(|| self.examine_worktree(worktree, &admins)))
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                    })
                    .collect::<Vec<_>>()
            });
            worktrees.extend(infos);
        }
        Ok(WorktreeOverview {
            leftovers: self.leftovers(&list),
            worktrees,
        })
    }

    fn examine_worktree(&self, worktree: &Worktree, admins: &[(String, PathBuf)]) -> WorktreeInfo {
        let real = canonical(&worktree.path);
        let git_dir = if worktree.is_main {
            Some(self.common_dir().to_owned())
        } else {
            admins
                .iter()
                .find(|(_, path)| canonical(path) == real)
                .map(|(name, _)| self.common_dir().join("worktrees").join(name))
        };
        let lock_reason = git_dir
            .as_ref()
            .filter(|_| worktree.locked)
            .and_then(|dir| fs::read_to_string(dir.join("locked")).ok())
            .map(|reason| reason.trim().to_owned());
        let exists = fs::symlink_metadata(&worktree.path).is_ok();
        let mut in_use = None;
        let files = if exists {
            let state = self.open_worktree(&worktree.path).and_then(|repo| {
                in_use = use_of(self, &repo)?;
                if repo.is_bare() {
                    return Ok(0);
                }
                self.uncommitted_in(&worktree.path)
            });
            match state {
                Ok(0) => WorktreeFiles::Clean,
                Ok(count) => WorktreeFiles::Changed { count },
                Err(error) => WorktreeFiles::Unknown {
                    reason: error.message,
                },
            }
        } else {
            WorktreeFiles::Missing
        };
        WorktreeInfo {
            worktree: worktree.clone(),
            lock_reason,
            files,
            in_use,
        }
    }

    /// Folders whose `.git` file points to a record that no longer exists here.
    fn leftovers(&self, worktrees: &[Worktree]) -> Vec<PathBuf> {
        let admin = canonical(&self.common_dir().join("worktrees"));
        let parents: BTreeSet<PathBuf> = worktrees
            .iter()
            .filter_map(|worktree| worktree.path.parent())
            .map(Path::to_owned)
            .collect();
        let mut found = vec![];
        for parent in parents {
            for entry in fs::read_dir(&parent)
                .into_iter()
                .flatten()
                .flatten()
                .take(SCANNED)
            {
                let path = entry.path();
                let Ok(text) = fs::read_to_string(path.join(".git")) else {
                    continue;
                };
                let Some(target) = text.trim().strip_prefix("gitdir: ") else {
                    continue;
                };
                let target = path.join(target);
                if !target.exists() && target.parent().is_some_and(|parent| canonical(parent) == admin) {
                    found.push(path);
                }
            }
        }
        found
    }

    /// Works out what removing a worktree would do, and whether anything speaks against it. Reads only.
    pub fn inspect_worktree_removal(&self, path: &Path) -> Result<WorktreeRemoval> {
        let real = canonical(&self.root().join(path));
        let worktree = self
            .worktrees()?
            .into_iter()
            .find(|worktree| canonical(&worktree.path) == real)
            .ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("no worktree at {}", path.display()))
                    .with_hint("Refresh the list; it may have been removed already.")
            })?;
        let info = self.examine_worktree(&worktree, &journal::linked_worktrees(self));
        let blocker = match (&info.in_use, &info.files) {
            _ if worktree.is_main => Some(RemovalBlocker::Main),
            _ if real == canonical(self.root()) => Some(RemovalBlocker::Current),
            _ if worktree.locked => Some(RemovalBlocker::Locked),
            (Some(WorktreeUse::Current), _) => Some(RemovalBlocker::Current),
            (Some(WorktreeUse::Ongoing { .. }), _) => Some(RemovalBlocker::Ongoing),
            (Some(WorktreeUse::GitRunning), _) => Some(RemovalBlocker::GitRunning),
            (None, WorktreeFiles::Changed { count }) => Some(RemovalBlocker::Changed { count: *count }),
            (None, WorktreeFiles::Unknown { .. }) => Some(RemovalBlocker::Unknown),
            (None, WorktreeFiles::Clean | WorktreeFiles::Missing) => None,
        };
        let folder = info.files != WorktreeFiles::Missing;
        let ignored = if folder && blocker.is_none() {
            self.ignored_in(&worktree.path)?
        } else {
            vec![]
        };
        let lonely_commits = match (&worktree.branch, &worktree.head) {
            (None, Some(head)) => self.lonely_commits(head)?,
            _ => 0,
        };
        Ok(WorktreeRemoval {
            recoverable: !folder || same_disk(&worktree.path, self.common_dir()),
            path: worktree.path,
            branch: worktree.branch,
            folder,
            ignored,
            lonely_commits,
            blocker,
        })
    }

    /// Removes a worktree exactly as previewed.
    pub fn remove_worktree_planned(&self, plan: &WorktreeRemoval) -> Result<()> {
        let now = self.inspect_worktree_removal(&plan.path)?;
        if now != *plan {
            return Err(GitError::stale(plan.path.display()));
        }
        match &now.blocker {
            // Undo was promised, so a folder that cannot be moved after all stays where it is
            None => self.take_away_worktree(&plan.path, false, !plan.recoverable),
            Some(blocker) => Err(refusal(blocker, &plan.path)),
        }
    }

    fn ignored_in(&self, path: &Path) -> Result<Vec<String>> {
        let output = self
            .open_worktree(path)?
            .git()
            .args([
                "status",
                "--porcelain",
                "-z",
                "--ignored",
                "--untracked-files=normal",
            ])
            .run()?
            .text();
        Ok(output
            .split('\0')
            .filter_map(|record| record.strip_prefix("!! "))
            .map(str::to_owned)
            .collect())
    }

    fn lonely_commits(&self, head: &str) -> Result<usize> {
        let count = self
            .git()
            .args(["rev-list", "--count", head])
            .args(["--not", "--branches", "--tags", "--remotes"])
            .run()?
            .line();
        count
            .parse()
            .map_err(|_| GitError::invalid(format!("unexpected count: {count}")))
    }
}

fn use_of(current: &Repository, repo: &Repository) -> Result<Option<WorktreeUse>> {
    if repo.git_dir().join("index.lock").exists() {
        return Ok(Some(WorktreeUse::GitRunning));
    }
    if let Some(operation) = repo.ongoing()? {
        return Ok(Some(WorktreeUse::Ongoing { operation }));
    }
    let same = canonical(repo.git_dir()) == canonical(current.git_dir());
    Ok(same.then_some(WorktreeUse::Current))
}

fn refusal(blocker: &RemovalBlocker, path: &Path) -> GitError {
    let path = path.display();
    match blocker {
        RemovalBlocker::Main => GitError::invalid("the main worktree cannot be removed"),
        RemovalBlocker::Current => GitError::invalid("a worktree cannot remove itself")
            .with_hint("Open the main repository and remove it from there."),
        RemovalBlocker::Locked => GitError::new(ErrorCode::Locked, format!("the worktree {path} is locked"))
            .with_hint("Unlock it first: git worktree unlock <path>"),
        RemovalBlocker::GitRunning => {
            GitError::new(ErrorCode::Locked, format!("Git is still working in {path}"))
                .with_hint("Wait for it to finish and retry.")
        }
        RemovalBlocker::Ongoing => GitError::new(
            ErrorCode::Conflict,
            format!("an operation is unfinished in {path}"),
        )
        .with_hint("Finish or abort it there first."),
        RemovalBlocker::Changed { .. } => GitError::new(
            ErrorCode::DirtyWorktree,
            "the worktree contains uncommitted changes",
        )
        .with_hint("Commit them there first."),
        RemovalBlocker::Unknown => GitError::new(
            ErrorCode::DirtyWorktree,
            format!("cannot tell whether {path} contains uncommitted changes"),
        )
        .with_hint("Look at the folder yourself before removing anything."),
    }
}

/// Folders can only be moved, rather than copied and deleted, within one disk.
fn same_disk(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        matches!((fs::metadata(a), fs::metadata(b)), (Ok(a), Ok(b)) if a.dev() == b.dev())
    }
    #[cfg(not(unix))]
    {
        let (a, b) = (canonical(a), canonical(b));
        a.components().next() == b.components().next()
    }
}

#[cfg(test)]
mod tests;
