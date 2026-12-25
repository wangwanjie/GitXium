//! Creating worktrees with a choice of what to check out and what to take along, and keeping them in order.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::Serialize;

use super::canonical;
use crate::{
    error::{ErrorCode, GitError, Result},
    index::LITERAL,
    journal::{self, nul_split},
    model::Worktree,
    remote::Progress,
    repo::{Repository, check_revision},
    runner::Cancel,
};

/// What a new worktree checks out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeStart {
    Branch(String),
    NewBranch {
        name: String,
        /// Commit or branch to start from; HEAD when empty.
        start: Option<String>,
    },
    /// No branch, just this commit.
    Detached(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewWorktree {
    /// Relative paths start at the repository root.
    pub path: PathBuf,
    pub start: WorktreeStart,
    /// Ignored files and folders, such as `node_modules`, that are taken along without using space twice.
    pub carry: Vec<String>,
}

/// What became of the things to take along.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Carried {
    pub done: Vec<String>,
    /// What could not be taken along, with the reason. The worktree itself is fine.
    pub failed: Vec<(String, String)>,
}

/// Ignored things a new worktree could take along.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CarryChoice {
    /// Folders end with a slash.
    pub entries: Vec<String>,
    /// Why nothing can be taken along here, such as a file system that cannot share content between copies.
    pub unsupported: Option<String>,
}

impl Repository {
    /// Lists ignored files and folders at the top of this worktree, and finds out whether they can be shared with a
    /// worktree below `parent`. Only writes a small file there for the test, and removes it again.
    pub fn carry_choice(&self, parent: &Path) -> Result<CarryChoice> {
        if self.is_bare() {
            return Ok(CarryChoice::default());
        }
        let output = self
            .git()
            .args([
                "ls-files",
                "-z",
                "--others",
                "--ignored",
                "--exclude-standard",
                "--directory",
            ])
            .run()?;
        let entries = nul_split(&output.stdout)
            .map(|path| path.text())
            // Something deeper inside belongs to a folder that also has files of its own
            .filter(|path| !path.trim_end_matches('/').contains('/'))
            .collect();
        Ok(CarryChoice {
            entries,
            unsupported: cannot_share(self.root(), parent),
        })
    }

    /// Adds a worktree.
    pub fn add_worktree_with(
        &self,
        new: &NewWorktree,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Carried> {
        let full = self.root().join(&new.path);
        let mut arguments: Vec<String> = vec![];
        let checked_out = match &new.start {
            WorktreeStart::Branch(name) => {
                self.check_ref_name("refs/heads/", name)?;
                name.clone()
            }
            WorktreeStart::NewBranch { name, start } => {
                self.check_ref_name("refs/heads/", name)?;
                arguments.extend(["-b".into(), name.clone()]);
                let start = start
                    .clone()
                    .filter(|start| !start.is_empty())
                    .unwrap_or_else(|| "HEAD".into());
                check_revision(&start)?;
                start
            }
            WorktreeStart::Detached(revision) => {
                arguments.push("--detach".into());
                self.resolve(revision)?
            }
        };
        for entry in &new.carry {
            self.check_carried(entry)?;
        }
        self.mutate("worktree.add", &full.to_string_lossy(), |git| {
            git.args(["worktree", "add", "-q"])
                .args(&arguments)
                .arg("--")
                .arg(&full)
                .arg(&checked_out)
                .run()?;
            let mut carried = Carried::default();
            for (ix, entry) in new.carry.iter().enumerate() {
                on_progress(Progress {
                    stage: entry.clone(),
                    percent: u8::try_from(ix * 100 / new.carry.len()).ok(),
                });
                let name = entry.trim_end_matches('/');
                if full.join(name).symlink_metadata().is_ok() {
                    // The branch over there has files of its own in this place, which are not ours to touch
                    let reason = "it exists there already, as part of the version that was checked out";
                    carried.failed.push((entry.clone(), reason.into()));
                    continue;
                }
                match share(&self.root().join(name), &full.join(name), cancel) {
                    Ok(()) => carried.done.push(entry.clone()),
                    Err(error) => {
                        // Half of a dependency folder is worse than none
                        let _ = remove(&full.join(name));
                        carried.failed.push((entry.clone(), error.to_string()));
                    }
                }
            }
            Ok(carried)
        })
    }

    /// Only ignored things are taken along; anything else would show up as a change over there.
    fn check_carried(&self, entry: &str) -> Result<()> {
        crate::index::clean_paths(&[entry.to_owned()])?;
        let name = entry.trim_end_matches('/');
        // This command takes no patterns, and refuses to be told so
        let ignored = self
            .git()
            .args(["check-ignore", "-q", "-z", "--stdin"])
            .stdin(format!("{name}\0"))
            .output()?;
        let tracked = self.git().args([LITERAL, "ls-files", "-z", "--", name]).run()?;
        if name.is_empty() || ignored.code != 0 || !tracked.stdout.is_empty() {
            return Err(
                GitError::invalid(format!("{entry} is not an ignored file or folder"))
                    .with_hint("Files that belong to the repository are checked out anyway."),
            );
        }
        Ok(())
    }

    fn known_worktree(&self, path: &Path) -> Result<Worktree> {
        let full = self.root().join(path);
        let real = canonical(&full);
        self.worktrees()?
            .into_iter()
            .find(|worktree| canonical(&worktree.path) == real)
            .ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("no worktree at {}", full.display()))
                    .with_hint("Refresh the list; it may have been removed already.")
            })
    }

    fn linked_worktree(&self, path: &Path) -> Result<Worktree> {
        let worktree = self.known_worktree(path)?;
        if worktree.is_main {
            return Err(GitError::invalid("this is the main worktree")
                .with_hint("Only additional worktrees can be moved or locked."));
        }
        Ok(worktree)
    }

    /// Moves a worktree to another folder, which must not exist yet.
    pub fn move_worktree(&self, path: &Path, to: &Path) -> Result<()> {
        let worktree = self.linked_worktree(path)?;
        if canonical(&worktree.path) == canonical(self.root()) {
            return Err(GitError::invalid("a worktree cannot move itself")
                .with_hint("Open the main repository and move it from there."));
        }
        if worktree.locked {
            return Err(GitError::new(
                ErrorCode::Locked,
                format!("the worktree {} is locked", worktree.path.display()),
            )
            .with_hint("Unlock it first."));
        }
        let to = self.root().join(to);
        // Git would put the worktree inside an existing folder, which is not what was asked for
        if to.symlink_metadata().is_ok() {
            return Err(GitError::new(
                ErrorCode::AlreadyExists,
                format!("{} already exists", to.display()),
            )
            .with_hint("Choose a folder that does not exist yet."));
        }
        let target = format!("{} → {}", worktree.path.display(), to.display());
        self.mutate("worktree.move", &target, |git| {
            if let Some(parent) = to.parent() {
                fs::create_dir_all(parent)?;
            }
            git.args(["worktree", "move", "--"])
                .args([&worktree.path, &to])
                .run()?;
            Ok(())
        })
    }

    /// Protects a worktree from being removed, moved or tidied away, for example while its disk is not connected.
    pub fn lock_worktree(&self, path: &Path, reason: Option<&str>) -> Result<()> {
        let worktree = self.linked_worktree(path)?;
        self.mutate("worktree.lock", &worktree.path.to_string_lossy(), |git| {
            let mut git = git.args(["worktree", "lock"]);
            if let Some(reason) = reason.map(str::trim).filter(|reason| !reason.is_empty()) {
                git = git.arg(format!("--reason={reason}"));
            }
            git.arg("--").arg(&worktree.path).run()?;
            Ok(())
        })
    }

    pub fn unlock_worktree(&self, path: &Path) -> Result<()> {
        let worktree = self.linked_worktree(path)?;
        self.mutate("worktree.unlock", &worktree.path.to_string_lossy(), |git| {
            git.args(["worktree", "unlock", "--"]).arg(&worktree.path).run()?;
            Ok(())
        })
    }

    /// Reconnects worktrees after folders were moved by hand. `moved` names the new places of additional worktrees;
    /// when the main one was moved, none are needed.
    pub fn repair_worktrees(&self, moved: &[PathBuf]) -> Result<()> {
        let names: Vec<_> = moved.iter().map(|path| path.to_string_lossy()).collect();
        self.mutate("worktree.repair", &names.join(", "), |git| {
            git.args(["worktree", "repair", "--"]).args(moved).run()?;
            Ok(())
        })
    }

    /// Records of worktrees whose folder is gone. Locked ones are left out.
    pub fn stale_worktrees(&self) -> Result<Vec<PathBuf>> {
        Ok(self
            .worktrees()?
            .into_iter()
            .filter(|worktree| !worktree.is_main && !worktree.locked && !worktree.path.exists())
            .map(|worktree| worktree.path)
            .collect())
    }

    /// Forgets these worktrees, provided their folders are still gone. Undo brings the records back.
    pub fn prune_worktrees(&self, paths: &[PathBuf]) -> Result<()> {
        if paths.is_empty() {
            return Err(GitError::new(ErrorCode::NotFound, "there is nothing to tidy up"));
        }
        self.mutate("worktree.prune", &paths.len().to_string(), |_| {
            let stale = self.stale_worktrees()?;
            if let Some(path) = paths.iter().find(|path| !stale.contains(path)) {
                return Err(GitError::stale(path.display()));
            }
            for (name, path) in journal::linked_worktrees(self) {
                if paths.iter().any(|gone| canonical(gone) == canonical(&path)) {
                    journal::retire_worktree(self, &name, &path)?;
                }
            }
            Ok(())
        })
    }

    /// Leaves the branch a worktree has checked out, so that it can be used elsewhere. Its files stay as they are.
    pub fn detach_worktree(&self, path: &Path) -> Result<()> {
        let worktree = self.known_worktree(path)?;
        let there = self.open_worktree(&worktree.path)?;
        if there.current_branch()?.is_none() {
            return Err(GitError::invalid("no branch is checked out there"));
        }
        if there.ongoing_blocks() {
            return Err(
                GitError::new(ErrorCode::Conflict, "an operation is still in progress there")
                    .with_hint("Continue or abort it first."),
            );
        }
        there.checkout_detached("HEAD")
    }
}

/// Tries with a small file whether two folders can share content.
fn cannot_share(from: &Path, parent: &Path) -> Option<String> {
    // The folder may not exist yet; its nearest existing parent is on the same disk
    let Some(parent) = parent.ancestors().find(|parent| parent.is_dir()) else {
        return Some("the folder does not exist".into());
    };
    let test = || -> std::io::Result<()> {
        // A tracked place would show up as a change for a moment, so the git directory is not asked either
        let source = tempfile::Builder::new().prefix(".gitxium-").tempfile_in(from)?;
        fs::write(source.path(), [0; 4096])?;
        let target = tempfile::Builder::new().prefix(".gitxium-").tempdir_in(parent)?;
        reflink_copy::reflink(source.path(), target.path().join("copy"))
    };
    test().err().map(|error| error.to_string())
}

/// Copies a file or folder so that both share their content on disk until one of them is changed.
fn share(from: &Path, to: &Path, cancel: &Cancel) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(GitError::new(ErrorCode::Cancelled, "operation cancelled"));
    }
    let metadata = fs::symlink_metadata(from)?;
    if metadata.is_symlink() {
        return link(&fs::read_link(from)?, to, from);
    }
    if metadata.is_file() {
        reflink_copy::reflink(from, to)?;
        fs::set_permissions(to, metadata.permissions())?;
        return Ok(());
    }
    if !metadata.is_dir() {
        // Sockets and pipes belong to a running program
        return Ok(());
    }
    if from.join(".git").exists() {
        return Err(GitError::invalid("it is a repository of its own"));
    }
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        share(&entry.path(), &to.join(entry.file_name()), cancel)?;
    }
    // Last, because a folder may not allow new files
    fs::set_permissions(to, metadata.permissions())?;
    Ok(())
}

#[cfg(unix)]
fn link(target: &Path, to: &Path, _: &Path) -> Result<()> {
    std::os::unix::fs::symlink(target, to)?;
    Ok(())
}

#[cfg(windows)]
fn link(target: &Path, to: &Path, from: &Path) -> Result<()> {
    if fs::metadata(from).is_ok_and(|metadata| metadata.is_dir()) {
        std::os::windows::fs::symlink_dir(target, to)?;
    } else {
        std::os::windows::fs::symlink_file(target, to)?;
    }
    Ok(())
}

fn remove(path: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn quiet(_: Progress) {}

    fn add(repo: &TestRepo, name: &str, start: WorktreeStart, carry: &[&str]) -> Result<Carried> {
        let new = NewWorktree {
            path: repo.sibling(name),
            start,
            carry: carry.iter().map(|entry| (*entry).to_owned()).collect(),
        };
        repo.repo.add_worktree_with(&new, &Cancel::new(), &mut quiet)
    }

    fn new_branch(name: &str) -> WorktreeStart {
        WorktreeStart::NewBranch {
            name: name.into(),
            start: None,
        }
    }

    #[test]
    fn what_the_branch_has_of_its_own_is_never_replaced() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.git(&["switch", "-qc", "tracks"]);
        repo.commit("cache/x", "theirs", "tracked there");
        repo.git(&["switch", "-q", "main"]);
        repo.commit(".gitignore", "cache/\n", "ignored here");
        repo.write("cache/x", "ours");
        let carried = add(&repo, "wt", WorktreeStart::Branch("tracks".into()), &["cache/"]).unwrap();
        assert_eq!(carried.done, Vec::<String>::new());
        assert_eq!(carried.failed[0].0, "cache/");
        let there = repo.sibling("wt");
        assert_eq!(fs::read_to_string(there.join("cache/x")).unwrap(), "theirs");
        assert_eq!(
            repo.git(&["-C", &there.to_string_lossy(), "status", "--porcelain"]),
            ""
        );
    }

    #[test]
    fn tidying_records_keeps_removed_files_and_can_be_undone() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let real = repo.sibling("real");
        repo.repo.add_worktree(&real, "real", true).unwrap();
        fs::write(real.join("draft"), "draft").unwrap();
        repo.repo.remove_worktree(&real, true).unwrap();
        let paths: Vec<PathBuf> = (0..5).map(|ix| repo.sibling(&format!("gone{ix}"))).collect();
        for (ix, path) in paths.iter().enumerate() {
            repo.repo.add_worktree(path, &format!("b{ix}"), true).unwrap();
            fs::remove_dir_all(path).unwrap();
        }
        let stale = repo.repo.stale_worktrees().unwrap();
        assert_eq!(stale.len(), 5);
        repo.repo.prune_worktrees(&stale).unwrap();
        assert!(repo.repo.journal(1).unwrap()[0].undoable);
        assert_eq!(
            repo.repo
                .snapshot_storage(&Cancel::new())
                .unwrap()
                .removed_worktrees,
            1
        );
        repo.repo.undo().unwrap();
        assert_eq!(repo.repo.stale_worktrees().unwrap().len(), 5);
        // Everything back to before the removal; adding the five is undone on the way
        for _ in 0..6 {
            repo.repo.undo().unwrap();
        }
        assert_eq!(fs::read_to_string(real.join("draft")).unwrap(), "draft");
    }

    #[test]
    fn starts_from_a_commit_or_without_a_branch() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "a", "one");
        repo.commit("a", "b", "two");
        add(&repo, "old", WorktreeStart::Detached("HEAD~1".into()), &[]).unwrap();
        let start = WorktreeStart::NewBranch {
            name: "from/first".into(),
            start: Some(first.clone()),
        };
        add(&repo, "branch", start, &[]).unwrap();
        let list = repo.repo.worktrees().unwrap();
        assert_eq!(
            (list[1].branch.as_deref(), list[1].head.as_ref()),
            (Some("from/first"), Some(&first))
        );
        assert_eq!(
            (list[2].branch.as_deref(), list[2].head.as_ref()),
            (None, Some(&first))
        );
        assert!(add(&repo, "x", WorktreeStart::Detached("--force".into()), &[]).is_err());
        assert!(add(&repo, "x", new_branch("-b"), &[]).is_err());

        let path = repo.sibling("branch");
        repo.repo.detach_worktree(&path).unwrap();
        repo.repo.switch("from/first").unwrap();
        assert!(repo.repo.detach_worktree(&path).is_err());
    }

    #[test]
    fn takes_ignored_folders_along() {
        let repo = TestRepo::new();
        repo.commit(".gitignore", "node_modules/\n.env\nsrc/out\n", "ignore");
        repo.commit("src/a", "a", "one");
        repo.write("node_modules/依赖/index.js", "code");
        repo.write("node_modules/run.sh", "#!/bin/sh\n");
        repo.write("src/out", "deeper");
        repo.write(".env", "SECRET=1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = repo.path().join("node_modules/run.sh");
            fs::set_permissions(script, fs::Permissions::from_mode(0o755)).unwrap();
            std::os::unix::fs::symlink("run.sh", repo.path().join("node_modules/link")).unwrap();
        }
        let choice = repo.repo.carry_choice(&repo.sibling("not/there")).unwrap();
        assert_eq!(choice.entries, [".env", "node_modules/"]);
        assert_eq!(
            repo.git(&["status", "--porcelain"]),
            "",
            "the test leaves nothing behind"
        );

        let carried = add(&repo, "wt", new_branch("x"), &["node_modules/", ".env"]).unwrap();
        let there = repo.sibling("wt");
        if choice.unsupported.is_some() {
            // Said for each of them, and nothing half done is left
            assert_eq!(carried.failed.len(), 2);
            assert!(!there.join("node_modules").exists());
            return;
        }
        assert_eq!(carried.done, ["node_modules/", ".env"]);
        assert_eq!(
            fs::read_to_string(there.join("node_modules/依赖/index.js")).unwrap(),
            "code"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(there.join("node_modules/run.sh"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
            assert_eq!(
                fs::read_link(there.join("node_modules/link")).unwrap(),
                Path::new("run.sh")
            );
        }
        fs::write(there.join(".env"), "changed").unwrap();
        assert_eq!(repo.read(".env"), "SECRET=1");
    }

    #[test]
    fn takes_nothing_along_that_belongs_to_the_repository() {
        let repo = TestRepo::new();
        repo.commit("src/a", "a", "one");
        for entry in ["src", "../x", "", "missing"] {
            assert!(add(&repo, "wt", new_branch("x"), &[entry]).is_err(), "{entry:?}");
        }
        assert!(!repo.sibling("wt").exists());
    }

    #[test]
    fn moves_there_and_back() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let (old, new) = (repo.sibling("old"), repo.sibling("深/new"));
        add(&repo, "old", new_branch("x"), &[]).unwrap();
        fs::write(old.join("notes"), "untracked").unwrap();
        repo.repo.lock_worktree(&old, Some("外接硬盘")).unwrap();
        let overview = repo.repo.worktree_overview().unwrap();
        assert_eq!(overview.worktrees[1].lock_reason.as_deref(), Some("外接硬盘"));
        assert_eq!(
            repo.repo.move_worktree(&old, &new).unwrap_err().code,
            ErrorCode::Locked
        );
        repo.repo.unlock_worktree(&old).unwrap();
        assert_eq!(
            repo.repo.move_worktree(&old, repo.path()).unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        repo.repo.move_worktree(&old, &new).unwrap();
        assert!(!old.exists() && new.join("notes").exists());
        repo.repo.undo().unwrap();
        assert!(old.join("notes").exists() && !new.exists());
        repo.repo.redo().unwrap();
        assert!(new.join("notes").exists());
        assert!(
            repo.repo.move_worktree(repo.path(), &old).is_err(),
            "the main one stays"
        );
        assert!(repo.repo.lock_worktree(repo.path(), None).is_err());
    }

    #[test]
    fn repairs_and_forgets() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let (old, new) = (repo.sibling("old"), repo.sibling("new"));
        add(&repo, "old", new_branch("x"), &[]).unwrap();
        fs::rename(&old, &new).unwrap();
        let stale = repo.repo.stale_worktrees().unwrap();
        assert_eq!(stale.len(), 1);
        repo.repo.repair_worktrees(std::slice::from_ref(&new)).unwrap();
        assert!(repo.repo.stale_worktrees().unwrap().is_empty());
        assert_eq!(
            repo.repo.prune_worktrees(&stale).unwrap_err().code,
            ErrorCode::StalePlan
        );
        assert!(
            !repo
                .repo
                .journal(5)
                .unwrap()
                .iter()
                .any(|entry| entry.action == "worktree.repair" && entry.undoable)
        );

        fs::remove_dir_all(&new).unwrap();
        let stale = repo.repo.stale_worktrees().unwrap();
        repo.repo.prune_worktrees(&stale).unwrap();
        assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
        repo.repo.undo().unwrap();
        assert_eq!(repo.repo.worktrees().unwrap().len(), 2);
        assert!(repo.repo.prune_worktrees(&[]).is_err());
    }
}
