//! Many repositories at once: finding them in a folder, telling at a glance how each stands, and moving them forward
//! without ever needing a decision.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    model::Ongoing,
    remote::{Progress, PullMode},
    repo::Repository,
    runner::Cancel,
};

/// Repositories are rarely nested deeper below a folder of projects.
pub const SCAN_DEPTH: usize = 6;
/// Whoever picks a whole disk by mistake gets an end.
const MAX_FOUND: usize = 2000;
const MAX_FOLDERS: usize = 200_000;
/// Large folders of downloaded code. Repositories in there are not the user's projects.
const SKIPPED: [&str; 7] = [
    "node_modules",
    "target",
    "vendor",
    "Pods",
    "bower_components",
    "__pycache__",
    "Library",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Found {
    /// Sorted by path.
    pub repositories: Vec<PathBuf>,
    /// The search ended early, so there may be more.
    pub incomplete: bool,
}

/// Finds repositories below a folder. What is inside a repository belongs to it, and links are not followed.
pub fn scan(folder: &Path, depth: usize, cancel: &Cancel) -> Result<Found> {
    if !folder.is_dir() {
        return Err(GitError::new(
            ErrorCode::NotFound,
            format!("folder not found: {}", folder.display()),
        ));
    }
    let mut found = Found::default();
    let mut seen = 0usize;
    let mut open = vec![(folder.to_owned(), 0usize)];
    while let Some((folder, level)) = open.pop() {
        if cancel.is_cancelled() {
            return Err(GitError::new(ErrorCode::Cancelled, "operation cancelled"));
        }
        seen += 1;
        if seen > MAX_FOLDERS || found.repositories.len() >= MAX_FOUND {
            found.incomplete = true;
            break;
        }
        if is_repository(&folder) {
            found.repositories.push(folder);
            continue;
        }
        if level >= depth {
            continue;
        }
        // A folder that may not be read is none of the user's projects
        let entries = std::fs::read_dir(&folder).into_iter().flatten().flatten();
        for entry in entries {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let is_folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
            if is_folder && !name.starts_with('.') && !SKIPPED.contains(&name.as_ref()) {
                open.push((entry.path(), level + 1));
            }
        }
    }
    found.repositories.sort();
    Ok(found)
}

/// Judged by the files alone: asking git about thousands of folders would take minutes.
pub(crate) fn is_repository(folder: &Path) -> bool {
    let git = folder.join(".git");
    // Worktrees and submodules have a file there
    if git.join("HEAD").is_file() || git.is_file() {
        return true;
    }
    folder.join("HEAD").is_file() && folder.join("objects").is_dir() && folder.join("refs").is_dir()
}

/// How a repository stands, as far as is known without contacting its remote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Glance {
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// Changed files; a new folder counts once.
    pub changes: usize,
    pub conflicts: usize,
    pub ongoing: Option<Ongoing>,
}

/// What became of a repository that was to be moved forward.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "result")]
pub enum Advance {
    UpToDate,
    Updated {
        branch: String,
        commits: u32,
    },
    /// Nothing was changed, because it would take a decision.
    Skipped {
        reason: Skip,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Skip {
    /// Bare repositories have no files to update.
    Bare,
    Detached,
    NoUpstream,
    /// A merge, rebase or the like is not finished.
    Ongoing,
    /// Both sides have commits of their own.
    Diverged,
    /// Uncommitted changes are in the way of the new version.
    ChangesInTheWay,
    /// The branch it tracks was deleted on the remote.
    UpstreamGone,
    /// An unfinished rebase or bisect will come back to the branch.
    InUse,
    /// Another worktree has it checked out and is not clean.
    WorktreeChanged,
    /// Another worktree has it checked out, which this run leaves alone.
    OtherWorktree,
    /// The folder of the worktree that has it checked out cannot be read.
    WorktreeMissing,
}

impl Skip {
    /// The reason a refused fast-forward stands for; `None` for real failures.
    pub(crate) fn of(error: &GitError) -> Option<Self> {
        match error.code {
            ErrorCode::NoUpstream => Some(Self::NoUpstream),
            ErrorCode::NonFastForward => Some(Self::Diverged),
            ErrorCode::DirtyWorktree | ErrorCode::LocalFilesInTheWay => Some(Self::ChangesInTheWay),
            _ => None,
        }
    }
}

impl Repository {
    pub fn glance(&self) -> Result<Glance> {
        let mut glance = Glance::default();
        if self.is_bare() {
            let branch = self
                .git()
                .args(["symbolic-ref", "--short", "-q", "HEAD"])
                .output()?;
            glance.branch = (branch.code == 0).then(|| branch.line());
            return Ok(glance);
        }
        self.git()
            .args([
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--untracked-files=normal",
            ])
            // The names of renamed files follow in a record of their own, which would look like anything
            .arg("--no-renames")
            .stream(0, |record| {
                glance.read(record);
                true
            })?;
        glance.ongoing = self.ongoing()?;
        Ok(glance)
    }

    /// Fetches and moves the current branch forward if nothing speaks against it. Never merges or rebases.
    pub fn advance(
        &self,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Advance> {
        let skipped = |reason| Ok(Advance::Skipped { reason });
        if self.is_bare() {
            return skipped(Skip::Bare);
        }
        let glance = self.glance()?;
        if glance.ongoing.is_some() || glance.conflicts > 0 {
            return skipped(Skip::Ongoing);
        }
        let Some(branch) = glance.branch else {
            return skipped(Skip::Detached);
        };
        let before = self.head_commit()?;
        if let Err(error) = self.pull(PullMode::FastForward, cancel, on_progress) {
            return Skip::of(&error).map_or(Err(error), skipped);
        }
        let after = self.head_commit()?;
        if before == after {
            return Ok(Advance::UpToDate);
        }
        let range = match (&before, &after) {
            (Some(before), Some(after)) => format!("{before}..{after}"),
            _ => "HEAD".to_owned(),
        };
        let count = self
            .git()
            .args(["rev-list", "--count", &range, "--"])
            .run()?
            .line();
        Ok(Advance::Updated {
            branch,
            commits: count.parse().unwrap_or(0),
        })
    }
}

impl Glance {
    fn read(&mut self, record: &[u8]) {
        let text = String::from_utf8_lossy(record);
        if let Some(header) = text.strip_prefix("# branch.") {
            match header.split_once(' ') {
                Some(("head", name)) if name != "(detached)" => self.branch = Some(name.to_owned()),
                Some(("upstream", name)) => self.upstream = Some(name.to_owned()),
                Some(("ab", counts)) => {
                    let mut counts = counts.split(' ').map(|count| count[1..].parse().unwrap_or(0));
                    self.ahead = counts.next().unwrap_or(0);
                    self.behind = counts.next().unwrap_or(0);
                }
                _ => {}
            }
        } else if matches!(record.first(), Some(b'1' | b'2' | b'?')) {
            self.changes += 1;
        } else if record.first() == Some(&b'u') {
            self.conflicts += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::TestRepo;

    fn advance(repo: &Repository) -> Result<Advance> {
        repo.advance(&Cancel::new(), &mut |_| {})
    }

    /// A clone that is behind `origin` by one commit.
    fn behind() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("a.txt", "1\n", "First");
        repo.add_origin();
        repo.commit("a.txt", "2\n", "Second");
        repo.git(&["push", "-q"]);
        repo.git(&["reset", "-q", "--hard", "HEAD~"]);
        repo
    }

    #[test]
    fn scanning_finds_repositories_but_nothing_inside_them() {
        let root = tempfile::tempdir().unwrap();
        let make = |path: &str| Repository::init(root.path().join(path)).unwrap();
        make("one");
        make("one/nested");
        make("group/中文 two");
        make("node_modules/package");
        make(".hidden");
        make("a/b/c/deep");
        crate::runner::Git::bare()
            .writes()
            .args(["init", "-q", "--bare"])
            .arg(root.path().join("bare.git"))
            .run()
            .unwrap();
        std::fs::create_dir_all(root.path().join("plain/HEAD")).unwrap();
        let names = |depth| {
            let found = scan(root.path(), depth, &Cancel::new()).unwrap();
            assert!(!found.incomplete);
            let relative = |path: &PathBuf| path.strip_prefix(root.path()).unwrap().to_owned();
            found.repositories.iter().map(relative).collect::<Vec<_>>()
        };
        let all = ["a/b/c/deep", "bare.git", "group/中文 two", "one"].map(PathBuf::from);
        assert_eq!(names(SCAN_DEPTH), all);
        assert_eq!(names(1), ["bare.git", "one"].map(PathBuf::from));

        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(
            scan(root.path(), 3, &cancel).unwrap_err().code,
            ErrorCode::Cancelled
        );
        let missing = scan(&root.path().join("gone"), 3, &Cancel::new());
        assert_eq!(missing.unwrap_err().code, ErrorCode::NotFound);
    }

    #[test]
    fn a_folder_that_is_a_repository_is_found_itself() {
        let repo = TestRepo::new();
        let found = scan(repo.path(), 0, &Cancel::new()).unwrap();
        assert_eq!(found.repositories, [repo.path().to_owned()]);
    }

    #[test]
    fn a_glance_counts_files_and_commits() {
        let repo = behind();
        repo.commit("b.txt", "b\n", "Mine");
        repo.git(&["mv", "b.txt", "c.txt"]);
        repo.write("new/one.txt", "1");
        repo.write("new/two.txt", "2");
        let glance = repo.repo.glance().unwrap();
        assert_eq!(glance.branch.as_deref(), Some("main"));
        assert_eq!(glance.upstream.as_deref(), Some("origin/main"));
        assert_eq!((glance.ahead, glance.behind), (1, 1));
        // Both names of the rename and the new folder
        assert_eq!((glance.changes, glance.conflicts), (3, 0));
        repo.git(&["checkout", "-q", "--detach"]);
        assert_eq!(repo.repo.glance().unwrap().branch, None);
    }

    #[test]
    fn a_branch_moves_forward_and_can_be_moved_back() {
        let repo = behind();
        repo.write("untracked.txt", "stays");
        let before = repo.git(&["rev-parse", "HEAD"]);
        let updated = Advance::Updated {
            branch: "main".into(),
            commits: 1,
        };
        assert_eq!(advance(&repo.repo).unwrap(), updated);
        assert_eq!(repo.read("a.txt"), "2\n");
        assert_eq!(repo.read("untracked.txt"), "stays");
        assert_eq!(advance(&repo.repo).unwrap(), Advance::UpToDate);
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), before);
    }

    #[test]
    fn whatever_takes_a_decision_is_skipped_unchanged() {
        let skipped = |repo: &TestRepo, reason: Skip| {
            let state = || {
                (
                    repo.git(&["rev-parse", "HEAD"]),
                    repo.git(&["status", "--porcelain"]),
                )
            };
            let before = state();
            assert_eq!(advance(&repo.repo).unwrap(), Advance::Skipped { reason });
            assert_eq!(state(), before, "{reason:?}");
        };
        let repo = behind();
        repo.write("a.txt", "mine\n");
        skipped(&repo, Skip::ChangesInTheWay);
        repo.git(&["commit", "-qam", "Mine"]);
        skipped(&repo, Skip::Diverged);
        assert!(repo.repo.merge("origin/main", Default::default()).is_err());
        skipped(&repo, Skip::Ongoing);
        repo.git(&["merge", "--abort"]);
        repo.git(&["checkout", "-q", "-b", "local"]);
        skipped(&repo, Skip::NoUpstream);
        repo.git(&["checkout", "-q", "--detach"]);
        skipped(&repo, Skip::Detached);
        let bare = Repository::open(repo.sibling("origin.git")).unwrap();
        assert_eq!(advance(&bare).unwrap(), Advance::Skipped { reason: Skip::Bare });
    }

    #[test]
    fn an_unreachable_remote_is_an_error_and_not_a_reason_to_skip() {
        let repo = behind();
        let gone = repo.sibling("gone.git");
        repo.git(&["remote", "set-url", "origin", &gone.to_string_lossy()]);
        assert!(advance(&repo.repo).is_err());
    }
}
