//! Submodules: other repositories pinned to a commit. Undo does not reach into them, so whatever could leave work
//! behind there is refused up front.

mod manage;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde::Serialize;

pub use manage::{
    NewSubmodule, SubmoduleAddition, SubmoduleEdit, SubmoduleProblem, SubmoduleRemoval, folder_from_address,
};
pub(crate) use manage::{follow_return, original_action};

use crate::{
    content::ContentSource,
    error::{ErrorCode, GitError, Result, redact},
    index::{LITERAL, clean_paths, covers, summary},
    journal::Raw,
    model::{DiffSource, Oid},
    publish::PushCommit,
    remote::{Progress, run_network},
    repo::Repository,
    runner::{Cancel, Git},
};

/// Commits listed between two versions; the count is always complete.
const MAX_COMMITS: usize = 50;
/// Submodules that are looked at together. Each takes a few short Git processes.
const AT_ONCE: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubmoduleState {
    /// Nothing has been downloaded yet.
    NotInitialized,
    UpToDate,
    /// Another commit is checked out than the one recorded.
    Moved,
    /// Two sides of a merge want different commits.
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Submodule {
    /// The name in `.gitmodules`; it stays when the folder is moved.
    pub name: String,
    pub path: String,
    /// Credentials are redacted.
    pub url: String,
    /// The branch to follow, if one is configured.
    pub branch: Option<String>,
    /// The commit the index pins it to.
    pub recorded: Option<Oid>,
    pub checked_out: Option<Oid>,
    pub state: SubmoduleState,
    /// There are uncommitted changes inside.
    pub dirty: bool,
    /// The branch checked out inside. Without one it is at a commit of its own, as after every update.
    pub on_branch: Option<String>,
    /// The remote branch it follows, as in `origin/main`, by what was fetched last.
    pub tracked: Option<String>,
    /// Commits that branch does not have, and the other way round.
    pub ahead: usize,
    pub behind: usize,
}

impl Submodule {
    fn named(name: &str) -> Self {
        Self {
            name: name.to_owned(),
            path: String::new(),
            url: String::new(),
            branch: None,
            recorded: None,
            checked_out: None,
            state: SubmoduleState::NotInitialized,
            dirty: false,
            on_branch: None,
            tracked: None,
            ahead: 0,
            behind: 0,
        }
    }

    pub fn is_downloaded(&self) -> bool {
        self.checked_out.is_some()
    }
}

/// What lies between two commits of a submodule.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PointerChange {
    /// Newest first.
    pub added: Vec<PushCommit>,
    pub added_count: usize,
    /// Commits that are left out, because the pointer went back or to another branch.
    pub removed: Vec<PushCommit>,
    pub removed_count: usize,
    /// One of the two commits has not been downloaded.
    pub missing: bool,
}

/// Git refuses local paths as submodules since they once allowed an attack; the tests have nothing else.
fn transport(git: Git) -> Git {
    if cfg!(any(test, feature = "testing")) {
        git.args(["-c", "protocol.file.allow=always"])
    } else {
        git
    }
}

impl Repository {
    /// Lists the submodules of the current index.
    pub fn submodules(&self) -> Result<Vec<Submodule>> {
        let mut modules = self.listed_submodules()?;
        if modules.is_empty() {
            return Ok(modules);
        }
        let current = self.current_branch()?;
        let share = modules.len().div_ceil(AT_ONCE);
        std::thread::scope(|scope| {
            let parts: Vec<_> = modules
                .chunks_mut(share)
                .map(|part| {
                    let current = current.as_deref();
                    scope.spawn(move || {
                        part.iter_mut()
                            .try_for_each(|module| self.examine_submodule(module, current))
                    })
                })
                .collect();
            parts.into_iter().try_for_each(|part| {
                part.join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
        })?;
        Ok(modules)
    }

    /// What `.gitmodules` and the index say, without a look into the folders.
    fn listed_submodules(&self) -> Result<Vec<Submodule>> {
        if self.is_bare() || !self.root().join(".gitmodules").is_file() {
            return Ok(vec![]);
        }
        let output = self
            .git()
            .args(["config", "--file", ".gitmodules", "-z", "--get-regexp"])
            .arg(r"^submodule\..*\.(path|url|branch)$")
            .output()?;
        let mut modules: Vec<Submodule> = vec![];
        for record in output.text().split('\0') {
            let Some((key, value)) = record.split_once('\n') else {
                continue;
            };
            let Some((name, field)) = key
                .strip_prefix("submodule.")
                .and_then(|rest| rest.rsplit_once('.'))
            else {
                continue;
            };
            let ix = match modules.iter().position(|module| module.name == name) {
                Some(ix) => ix,
                None => {
                    modules.push(Submodule::named(name));
                    modules.len() - 1
                }
            };
            match field {
                "path" => modules[ix].path = value.to_owned(),
                "url" => modules[ix].url = redact(value),
                _ => modules[ix].branch = Some(value.to_owned()),
            }
        }
        // The file is part of the repository, so its paths may be anything
        modules.retain(|module| {
            clean_paths(std::slice::from_ref(&module.path)).is_ok() && !module.path.is_empty()
        });
        if modules.is_empty() {
            return Ok(modules);
        }
        let pins = self.pins(modules.iter().map(|module| module.path.as_str()))?;
        modules.retain_mut(|module| {
            let Some(pin) = pins.get(&module.path) else {
                return false;
            };
            match pin {
                Some(commit) => module.recorded = Some(commit.clone()),
                None => module.state = SubmoduleState::Conflict,
            }
            true
        });
        modules.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(modules)
    }

    /// The commits the index pins these paths to; `None` for those with several in a conflict. Paths that are no
    /// submodules are left out.
    fn pins<'a>(&self, paths: impl Iterator<Item = &'a str>) -> Result<HashMap<String, Option<Oid>>> {
        let output = self
            .git()
            .args([LITERAL, "ls-files", "-s", "-z", "--"])
            .args(paths)
            .run()?
            .text();
        let mut pins = HashMap::new();
        for entry in output.split('\0') {
            // `mode commit stage<TAB>path`
            let Some((fields, path)) = entry.split_once('\t') else {
                continue;
            };
            let mut fields = fields.split(' ');
            if let (Some("160000"), Some(commit), Some(stage)) = (fields.next(), fields.next(), fields.next())
            {
                pins.insert(path.to_owned(), (stage == "0").then(|| commit.to_owned()));
            }
        }
        Ok(pins)
    }

    /// Looks into the folder. `current` is the branch checked out here, which `.gitmodules` can refer to.
    fn examine_submodule(&self, module: &mut Submodule, current: Option<&str>) -> Result<()> {
        if let Some(inner) = self.submodule_at(&module.path) {
            let status = inner
                .git()
                .args(["status", "--porcelain=v2", "--branch", "--untracked-files=normal"])
                .run()?
                .text();
            for line in status.lines() {
                if let Some(commit) = line.strip_prefix("# branch.oid ") {
                    module.checked_out = Some(commit.to_owned()).filter(|commit| !commit.starts_with('('));
                } else if let Some(branch) = line.strip_prefix("# branch.head ") {
                    module.on_branch = Some(branch.to_owned()).filter(|branch| !branch.starts_with('('));
                } else if !line.starts_with('#') {
                    module.dirty = true;
                }
            }
            if module.checked_out.is_some() {
                inner.measure_gap(module, current)?;
            }
        }
        if module.state != SubmoduleState::Conflict {
            module.state = if module.checked_out.is_none() {
                SubmoduleState::NotInitialized
            } else if module.checked_out == module.recorded {
                SubmoduleState::UpToDate
            } else {
                SubmoduleState::Moved
            };
        }
        Ok(())
    }

    /// Compares this submodule with the remote branch that `update --remote` would take, without asking the remote.
    fn measure_gap(&self, module: &mut Submodule, current: Option<&str>) -> Result<()> {
        let followed = match module.branch.as_deref() {
            Some(".") => current,
            branch => branch,
        };
        let tracked = format!("origin/{}", followed.unwrap_or("HEAD"));
        let counts = self
            .git()
            .args(["rev-list", "--left-right", "--count", "--end-of-options"])
            .arg(format!("HEAD...refs/remotes/{tracked}"))
            .arg("--")
            .output()?;
        let line = counts.line();
        // Unknown when the remote has another name or no such branch
        if let Some((ahead, behind)) = line.split_once('\t').filter(|_| counts.code == 0) {
            module.ahead = ahead.parse().unwrap_or(0);
            module.behind = behind.parse().unwrap_or(0);
            module.tracked = Some(tracked);
        }
        Ok(())
    }

    /// The folder of a submodule that has been downloaded, for opening it like any other repository.
    pub fn submodule_folder(&self, path: &str) -> Option<PathBuf> {
        self.submodule_at(path).map(|inner| inner.root().to_owned())
    }

    fn submodule_at(&self, path: &str) -> Option<Repository> {
        let full = self.root().join(path);
        // Without its own `.git`, Git would answer for the repository around it
        if !full.join(".git").exists() {
            return None;
        }
        Repository::open(&full)
            .ok()
            .filter(|inner| !is_same(inner.root(), self.root()))
            .map(|inner| inner.with_actor(self.actor()))
    }

    /// Opens a submodule by its path. The error says what is missing.
    fn downloaded_submodule(&self, path: &str) -> Result<Repository> {
        self.submodule_at(path).ok_or_else(|| {
            GitError::new(
                ErrorCode::NotFound,
                format!("the submodule {path} is not downloaded"),
            )
            .with_hint("Update it first.")
        })
    }

    fn known_submodule(&self, path: &str) -> Result<Submodule> {
        clean_paths(&[path.to_owned()])?;
        let path = path.trim_end_matches('/');
        let mut modules = self.listed_submodules()?.into_iter();
        let mut module = modules.find(|module| module.path == path).ok_or_else(|| {
            GitError::new(ErrorCode::NotFound, format!("no submodule at {path}"))
                .with_hint("List the submodules to see their paths.")
        })?;
        self.examine_submodule(&mut module, self.current_branch()?.as_deref())?;
        Ok(module)
    }

    /// Takes over the addresses from `.gitmodules`, so that `update` downloads them. No paths means all of them.
    pub fn init_submodules(&self, paths: &[String]) -> Result<()> {
        let chosen = clean_paths(paths)?;
        self.mutate("submodule.init", &summary(&chosen), |git| {
            git.args(["submodule", "--quiet", "init", "--"])
                .args(paths)
                .run()?;
            Ok(())
        })
    }

    /// Checks out the recorded commit in each submodule, downloading what is missing. No paths means all of them.
    ///
    /// Work inside a submodule is out of reach for undo. Uncommitted changes and commits that no branch has
    /// therefore stop this before anything happens.
    pub fn update_submodules(
        &self,
        paths: &[String],
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let chosen = clean_paths(paths)?;
        self.mutate("submodule.update", &summary(&chosen), |_| {
            self.refuse_leaving(&chosen, "", false)?;
            self.check_out_submodules(paths, None, cancel, on_progress)
        })
    }

    /// Looks at everything the update may check out anew, at any depth. `within` is the path of this repository in the
    /// outermost one. Once a submodule moves, those inside it may have to as well: which commits they are pinned to
    /// then may not even be downloaded yet.
    fn refuse_leaving(&self, chosen: &[Raw], within: &str, moves: bool) -> Result<()> {
        for module in self.submodules()? {
            // Git skips those in conflict
            let absent = matches!(
                module.state,
                SubmoduleState::NotInitialized | SubmoduleState::Conflict
            );
            if absent || !covers(chosen, &Raw::from(module.path.as_str())) {
                continue;
            }
            let moves = moves || module.state == SubmoduleState::Moved;
            let has_more = self.root().join(&module.path).join(".gitmodules").is_file();
            if !moves && !has_more {
                continue;
            }
            let Some(inner) = self.submodule_at(&module.path) else {
                continue;
            };
            let path = format!("{within}{}", module.path);
            // Work further inside makes this one look changed too, and is better reported where it is
            if has_more {
                inner.refuse_leaving(&[], &format!("{path}/"), moves)?;
            }
            if moves {
                inner.refuse_leaving_head(&path, module.dirty)?;
            }
        }
        Ok(())
    }

    /// The same for this submodule alone, which the outermost repository has at `path`.
    fn refuse_leaving_head(&self, path: &str, dirty: bool) -> Result<()> {
        if dirty {
            return Err(GitError::new(
                ErrorCode::DirtyWorktree,
                format!("the submodule {path} has uncommitted changes"),
            )
            .with_hint("Open the submodule and commit or stash them there first."));
        }
        let lonely = self
            .git()
            .args([
                "rev-list",
                "--count",
                "HEAD",
                "--not",
                "--branches",
                "--tags",
                "--remotes",
            ])
            .run()?
            .line();
        if lonely != "0" {
            return Err(GitError::new(
                ErrorCode::ConfirmationRequired,
                format!("the submodule {path} has {lonely} commits without a branch"),
            )
            .with_hint("Open the submodule and create a branch there first, so that they are not lost."));
        }
        Ok(())
    }

    pub(crate) fn check_out_submodules(
        &self,
        paths: &[String],
        depth: Option<u32>,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<()> {
        let mut git = transport(self.git().writes()).args([
            "submodule",
            "update",
            "--init",
            "--recursive",
            "--checkout",
            "--progress",
        ]);
        if let Some(depth) = depth {
            git = git.args(["--depth", &depth.to_string()]);
        }
        run_network(git.arg("--").args(paths), cancel, on_progress)
    }

    /// Takes over changed addresses from `.gitmodules`, here and in the submodules. No paths means all of them.
    pub fn sync_submodules(&self, paths: &[String]) -> Result<()> {
        let chosen = clean_paths(paths)?;
        self.mutate("submodule.sync", &summary(&chosen), |git| {
            git.args(["submodule", "--quiet", "sync", "--recursive", "--"])
                .args(paths)
                .run()?;
            Ok(())
        })
    }

    /// The commits a submodule is pinned to on both sides of a diff; `None` where it does not exist.
    pub fn submodule_pointers(&self, source: &DiffSource, path: &str) -> Result<[Option<Oid>; 2]> {
        clean_paths(&[path.to_owned()])?;
        let path = path.trim_end_matches('/');
        let at = |place: ContentSource| -> Result<Option<Oid>> {
            let pinned =
                || -> Result<Option<Option<Oid>>> { Ok(self.pins([path].into_iter())?.remove(path)) };
            match place {
                ContentSource::Commit { id } => {
                    let entry = self.entry_in(&id, path)?;
                    Ok(entry
                        .filter(|entry| entry.mode == "160000")
                        .map(|entry| entry.oid))
                }
                ContentSource::Index => Ok(pinned()?.flatten()),
                // A folder that is not downloaded counts as unchanged, as it does for Git
                ContentSource::Worktree => match (pinned()?, self.submodule_at(path)) {
                    (Some(recorded), None) => Ok(recorded),
                    (Some(_), Some(inner)) => inner.head_commit(),
                    // Not added yet
                    (None, Some(inner)) => inner.head_commit(),
                    (None, None) => Ok(None),
                },
            }
        };
        let (old, new) = self.content_sides(source)?;
        Ok([old.map(&at).transpose()?.flatten(), at(new)?])
    }

    /// Commits between two versions of a submodule, such as both sides of a diff.
    pub fn submodule_commits(
        &self,
        path: &str,
        from: Option<&str>,
        to: Option<&str>,
    ) -> Result<PointerChange> {
        clean_paths(&[path.to_owned()])?;
        let Some(inner) = self.submodule_at(path) else {
            return Ok(PointerChange {
                missing: true,
                ..PointerChange::default()
            });
        };
        let ends = [from, to].map(|end| end.map(|id| inner.resolve(id)).transpose());
        let [Ok(from), Ok(to)] = ends else {
            return Ok(PointerChange {
                missing: true,
                ..PointerChange::default()
            });
        };
        let list = |wanted: &Option<Oid>, without: &Option<Oid>| match wanted {
            None => Ok((vec![], 0)),
            Some(wanted) => {
                let without = without.as_ref().map(|id| format!("^{id}"));
                let range: Vec<&str> = [wanted.as_str()].into_iter().chain(without.as_deref()).collect();
                inner.log_range(&range, MAX_COMMITS)
            }
        };
        let (added, added_count) = list(&to, &from)?;
        let (removed, removed_count) = list(&from, &to)?;
        Ok(PointerChange {
            added,
            added_count,
            removed,
            removed_count,
            missing: false,
        })
    }
}

fn is_same(one: &Path, other: &Path) -> bool {
    crate::worktree::canonical(one) == crate::worktree::canonical(other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cloning::CloneOptions, remote::clone_with, testing::TestRepo};

    fn quiet(_: Progress) {}

    /// A project with the submodule `库/lib`, pinned to the first of two commits.
    fn project() -> (TestRepo, TestRepo, [String; 2]) {
        let library = TestRepo::new();
        let first = library.commit("lib.txt", "1", "第一版");
        let second = library.commit("lib.txt", "2", "second");
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        let url = library.path().to_string_lossy().into_owned();
        repo.git(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            &url,
            "库/lib",
        ]);
        repo.git(&["-C", "库/lib", "checkout", "-q", &first]);
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "add library"]);
        (repo, library, [first, second])
    }

    #[test]
    fn follows_the_recorded_commit() {
        let (repo, _library, [first, second]) = project();
        let only = || repo.repo.submodules().unwrap().remove(0);
        let module = only();
        assert_eq!(
            (module.path.as_str(), module.state),
            ("库/lib", SubmoduleState::UpToDate)
        );
        assert_eq!(module.recorded.as_ref(), Some(&first));

        repo.git(&["-C", "库/lib", "checkout", "-q", &second]);
        assert_eq!(only().state, SubmoduleState::Moved);
        let change = repo
            .repo
            .submodule_commits("库/lib", Some(&first), Some(&second))
            .unwrap();
        assert_eq!((change.added_count, change.removed_count), (1, 0));
        assert_eq!(change.added[0].subject, "second");
        let back = repo
            .repo
            .submodule_commits("库/lib", Some(&second), Some(&first))
            .unwrap();
        assert_eq!((back.added_count, back.removed_count), (0, 1));
        let unknown = "1".repeat(40);
        assert!(
            repo.repo
                .submodule_commits("库/lib", Some(&unknown), Some(&first))
                .unwrap()
                .missing
        );

        let pointers = |source| repo.repo.submodule_pointers(&source, "库/lib").unwrap();
        let (one, two) = (Some(first.clone()), Some(second.clone()));
        assert_eq!(pointers(DiffSource::Unstaged), [one.clone(), two]);
        assert_eq!(pointers(DiffSource::Staged), [one.clone(), one.clone()]);
        assert_eq!(pointers(DiffSource::Commit { id: "HEAD".into() }), [None, one]);
        assert_eq!(
            repo.repo.submodule_pointers(&DiffSource::Staged, "a").unwrap(),
            [None, None]
        );

        repo.repo
            .update_submodules(&[], &Cancel::new(), &mut quiet)
            .unwrap();
        assert_eq!(only().state, SubmoduleState::UpToDate);
        let entry = repo.repo.journal(1).unwrap().remove(0);
        assert!(
            entry.action == "submodule.update" && !entry.undoable,
            "undo does not reach there"
        );
        assert!(repo.repo.submodule_folder("库/lib").is_some());
    }

    #[test]
    fn never_leaves_work_behind_in_a_submodule() {
        let (repo, _library, [_, second]) = project();
        let update = || {
            repo.repo
                .update_submodules(&["库/lib".into()], &Cancel::new(), &mut quiet)
                .unwrap_err()
                .code
        };
        repo.git(&["-C", "库/lib", "checkout", "-q", &second]);
        repo.write("库/lib/lib.txt", "edited");
        assert!(repo.repo.submodules().unwrap()[0].dirty);
        assert_eq!(update(), ErrorCode::DirtyWorktree);
        repo.git(&[
            "-C",
            "库/lib",
            "-c",
            "user.name=x",
            "-c",
            "user.email=x@x",
            "commit",
            "-q",
            "-am",
            "mine",
        ]);
        assert_eq!(update(), ErrorCode::ConfirmationRequired);
        assert_eq!(repo.read("库/lib/lib.txt"), "edited");
    }

    /// Adds a submodule `sub` to a library and to the project that has it, and returns the innermost folder.
    fn nested(repo: &TestRepo, library: &TestRepo) -> String {
        let deepest = TestRepo::new();
        deepest.commit("deep.txt", "1", "one");
        deepest.commit("deep.txt", "2", "two");
        let allow = ["-c", "protocol.file.allow=always"];
        let url = deepest.path().to_string_lossy().into_owned();
        library.git(&[&allow[..], &["submodule", "add", "-q", &url, "sub"]].concat());
        library.git(&["commit", "-q", "-m", "nested"]);
        repo.git(&["-C", "库/lib", "pull", "-q", "origin", "HEAD"]);
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "newer library"]);
        repo.repo
            .update_submodules(&[], &Cancel::new(), &mut quiet)
            .unwrap();
        "库/lib/sub".into()
    }

    #[test]
    fn never_leaves_work_behind_further_inside() {
        let (repo, library, _) = project();
        let deep = nested(&repo, &library);
        assert_eq!(repo.read("库/lib/sub/deep.txt"), "2");
        let update = |path: &str| {
            repo.repo
                .update_submodules(&[path.into()], &Cancel::new(), &mut quiet)
        };
        let commit = [
            "-C",
            &deep,
            "-c",
            "user.name=x",
            "-c",
            "user.email=x@x",
            "commit",
            "-qam",
            "mine",
        ];
        // Changes at the recorded commit stay where they are, so they are not in the way
        repo.write("库/lib/sub/deep.txt", "edited");
        update("库/lib").unwrap();
        assert_eq!(repo.read("库/lib/sub/deep.txt"), "edited");

        repo.git(&["-C", &deep, "checkout", "-q", "--detach"]);
        repo.git(&commit);
        let mine = repo.git(&["-C", &deep, "rev-parse", "HEAD"]);
        assert_eq!(repo.repo.submodules().unwrap()[0].state, SubmoduleState::UpToDate);
        // Git takes the name of a folder above as well
        for path in ["库/lib", "库/lib/", "库"] {
            let error = update(path).unwrap_err();
            assert_eq!(error.code, ErrorCode::ConfirmationRequired);
            assert!(error.message.contains("库/lib/sub"), "{error}");
        }
        assert_eq!(repo.git(&["-C", &deep, "rev-parse", "HEAD"]), mine);

        // Uncommitted changes on top of a commit that has a branch
        repo.git(&["-C", &deep, "branch", "mine"]);
        repo.write("库/lib/sub/deep.txt", "again");
        assert_eq!(update("库/lib").unwrap_err().code, ErrorCode::DirtyWorktree);
        repo.git(&["-C", &deep, "checkout", "-q", "."]);
        update("库/lib").unwrap();
        assert_eq!(repo.read("库/lib/sub/deep.txt"), "2");
    }

    #[test]
    fn a_fresh_clone_gets_them_on_request() {
        let (repo, library, _) = project();
        let url = repo.path().to_string_lossy().into_owned();
        let clone = |name: &str, submodules: bool| {
            let options = CloneOptions {
                submodules,
                ..CloneOptions::default()
            };
            clone_with(&url, &repo.sibling(name), &options, &Cancel::new(), &mut quiet).unwrap()
        };
        let full = clone("full", true);
        assert_eq!(full.submodules().unwrap()[0].state, SubmoduleState::UpToDate);

        let bare = clone("without", false);
        assert_eq!(
            bare.submodules().unwrap()[0].state,
            SubmoduleState::NotInitialized
        );
        assert!(bare.submodule_folder("库/lib").is_none());
        assert!(
            bare.submodule_commits("库/lib", None, Some("HEAD"))
                .unwrap()
                .missing
        );
        let url = || {
            bare.git()
                .args(["config", "--get", "submodule.库/lib.url"])
                .output()
                .unwrap()
                .line()
        };
        bare.init_submodules(&[]).unwrap();
        assert_eq!(url(), library.path().to_string_lossy());
        bare.undo().unwrap();
        assert_eq!(url(), "");
        bare.update_submodules(&["库/lib".into()], &Cancel::new(), &mut quiet)
            .unwrap();
        assert_eq!(bare.submodules().unwrap()[0].state, SubmoduleState::UpToDate);

        let moved = "https://example.com/moved.git";
        bare.git()
            .writes()
            .args(["config", "--file", ".gitmodules", "submodule.库/lib.url", moved])
            .run()
            .unwrap();
        bare.sync_submodules(&[]).unwrap();
        assert_eq!(url(), moved);
        assert!(bare.init_submodules(&["../x".into()]).is_err());
    }
}
