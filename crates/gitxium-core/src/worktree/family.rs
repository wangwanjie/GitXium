//! Which repository a folder belongs to and which other worktrees that has, read from Git's own files. A page with a
//! hundred repositories asks this about each of them, so no process is started.

use std::{
    fs,
    path::{Path, PathBuf},
};

use super::canonical;
use crate::{journal::linked_worktrees_in, model::Oid};

/// A worktree that was added to a repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Linked {
    pub path: PathBuf,
    /// `None` when HEAD is detached, or when the refs are in a table that only Git can read.
    pub branch: Option<String>,
    /// The commit of a detached HEAD.
    pub detached: Option<Oid>,
    pub locked: bool,
    /// The folder is gone; only Git's record of it is left.
    pub missing: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Family {
    /// The folder that was asked about, with links resolved.
    pub own: PathBuf,
    /// The main worktree, or the repository itself if it is bare.
    pub main: PathBuf,
    /// All worktrees but the main one, sorted by path.
    pub linked: Vec<Linked>,
}

impl Family {
    /// Whether the folder is one of the added worktrees.
    pub fn is_linked(&self) -> bool {
        self.own != self.main
    }
}

/// The family of the worktree or bare repository at `root`; `None` where there is none.
pub fn family(root: &Path) -> Option<Family> {
    let own = canonical(root);
    let (common, main) = whereabouts(&own)?;
    let mut linked: Vec<Linked> = linked_worktrees_in(&common)
        .into_iter()
        .map(|(name, path)| {
            let admin = common.join("worktrees").join(name);
            let (branch, detached) = head_of(&admin);
            Linked {
                missing: fs::symlink_metadata(&path).is_err(),
                locked: admin.join("locked").exists(),
                path: canonical(&path),
                branch,
                detached,
            }
        })
        .collect();
    linked.sort_by(|one, other| one.path.cmp(&other.path));
    Some(Family { own, main, linked })
}

/// The Git directory all worktrees share, and the main one of them.
fn whereabouts(own: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot_git = own.join(".git");
    if dot_git.is_dir() {
        return Some((dot_git, own.to_owned()));
    }
    let Ok(text) = fs::read_to_string(&dot_git) else {
        let is_bare = own.join("HEAD").is_file() && own.join("objects").is_dir();
        return is_bare.then(|| (own.to_owned(), own.to_owned()));
    };
    let git_dir = own.join(text.trim().strip_prefix("gitdir:")?.trim());
    let Ok(common) = fs::read_to_string(git_dir.join("commondir")) else {
        // A submodule, or a repository whose Git directory is kept elsewhere
        return git_dir.is_dir().then(|| (canonical(&git_dir), own.to_owned()));
    };
    let common = canonical(&git_dir.join(common.trim()));
    let main = match common.parent() {
        Some(folder) if common.file_name().is_some_and(|name| name == ".git") => folder.to_owned(),
        _ => common.clone(),
    };
    Some((common, main))
}

/// The branch checked out there, or else the commit.
fn head_of(admin: &Path) -> (Option<String>, Option<Oid>) {
    let text = fs::read_to_string(admin.join("HEAD")).unwrap_or_default();
    let text = text.trim();
    match text.strip_prefix("ref:") {
        // What Git leaves there for older programs when the refs are in a table
        Some(name) if name.trim() == "refs/heads/.invalid" => (None, None),
        Some(name) => (name.trim().strip_prefix("refs/heads/").map(str::to_owned), None),
        None => (None, Some(text.to_owned()).filter(|id| !id.is_empty())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Repository, runner::trace, testing::TestRepo};

    fn real(path: &Path) -> PathBuf {
        dunce::canonicalize(path).unwrap()
    }

    #[test]
    fn finds_all_worktrees_from_any_of_them_without_a_process() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "a", "one");
        let paths = ["a wt", "b", "c", "d"].map(|name| repo.sibling(name));
        repo.repo.add_worktree(&paths[0], "功能/一", true).unwrap();
        repo.git(&["worktree", "add", "-q", "--detach", &paths[1].to_string_lossy()]);
        for path in &paths[2..] {
            let name = path.file_name().unwrap().to_string_lossy();
            repo.repo.add_worktree(path, &name, true).unwrap();
        }
        repo.git(&["worktree", "lock", &paths[2].to_string_lossy()]);
        fs::remove_dir_all(&paths[3]).unwrap();

        let (found, commands) = trace::during(repo.path(), || family(repo.path()).unwrap());
        assert!(commands.is_empty(), "{commands:?}");
        assert!(!found.is_linked());
        assert_eq!(found.main, real(repo.path()));
        let of = |ix: usize| {
            let name = paths[ix].file_name();
            let mut linked = found.linked.iter();
            linked.find(|linked| linked.path.file_name() == name).unwrap()
        };
        assert_eq!(found.linked.len(), 4);
        assert_eq!(of(0).path, real(&paths[0]));
        assert_eq!(of(0).branch.as_deref(), Some("功能/一"));
        assert_eq!((&of(1).branch, of(1).detached.as_ref()), (&None, Some(&first)));
        assert!(of(2).locked && !of(2).missing);
        assert!(of(3).missing && !of(3).locked);
        assert_eq!(of(3).branch.as_deref(), Some("d"));
        // Git says the same
        let listed = repo.repo.worktrees().unwrap();
        for linked in &found.linked {
            let known = listed.iter().find(|known| canonical(&known.path) == linked.path);
            let known = known.unwrap();
            assert_eq!((&known.branch, known.locked), (&linked.branch, linked.locked));
        }

        let other = family(&paths[0]).unwrap();
        assert!(other.is_linked());
        assert_eq!(
            (other.main, other.linked),
            (found.main.clone(), found.linked.clone())
        );
    }

    #[test]
    fn a_bare_repository_is_the_main_one_of_its_worktrees() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let bare = repo.sibling("copy.git");
        repo.git(&["clone", "-q", "--bare", ".", &bare.to_string_lossy()]);
        assert_eq!(family(&bare).unwrap().linked, []);
        let path = repo.sibling("from bare");
        let opened = Repository::open(&bare).unwrap();
        opened.add_worktree(&path, "side", true).unwrap();
        for folder in [&bare, &path] {
            let found = family(folder).unwrap();
            assert_eq!(found.main, real(&bare));
            assert_eq!(found.linked.len(), 1);
            assert_eq!(found.linked[0].path, real(&path));
        }
    }

    #[test]
    fn a_repository_kept_elsewhere_stands_for_itself() {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let (path, git_dir) = (repo.sibling("apart"), repo.sibling("apart-git"));
        let separate = format!("--separate-git-dir={}", git_dir.display());
        repo.git(&["clone", "-q", &separate, ".", &path.to_string_lossy()]);
        let found = family(&path).unwrap();
        assert!(!found.is_linked() && found.linked.is_empty());

        let plain = tempfile::tempdir().unwrap();
        assert_eq!(family(plain.path()), None);
        assert_eq!(family(&plain.path().join("gone")), None);
    }
}
