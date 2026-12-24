//! Finding the commit that broke something, by testing versions halfway in between.
//!
//! The versions are checked out in a worktree of their own, so the user's files and branch stay as they are. Git keeps
//! the state of the search, and it is read from there every time: closing the app or using a terminal in between loses
//! nothing. Only people decide what is good or bad; hooks are switched off and `git bisect run` is never used, because
//! old versions of a repository could bring their own scripts.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    journal,
    model::Oid,
    repo::Repository,
    rescue::CommitSummary,
    runner::{Cancel, Git},
    worktree::canonical,
};

/// Commits listed when skipping makes a single answer impossible.
const LISTED: usize = 50;
/// Exit code of git when only skipped commits are left.
const ONLY_SKIPPED_LEFT: i32 = 2;

/// What a search would do, before anything is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BisectPlan {
    pub good: CommitSummary,
    pub bad: CommitSummary,
    /// Commits that may be the cause, including `bad` itself.
    pub commits: usize,
    /// Roughly how many versions have to be tested.
    pub steps: u32,
    /// The new folder the versions are checked out in.
    pub path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BisectVerdict {
    Good,
    Bad,
    /// This version cannot be tested.
    Skip,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum BisectOutcome {
    /// The first bad commit.
    Found { commit: CommitSummary },
    /// Only skipped versions are left, so it is one of these. The list may be cut; `count` is not.
    Undecided {
        commits: Vec<CommitSummary>,
        count: usize,
    },
}

/// A search in progress, as Git remembers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BisectSession {
    pub path: PathBuf,
    /// The folder was created for this search and goes away with it. Otherwise it was started elsewhere, such as in a
    /// terminal, and ending it returns that folder to where it was.
    pub own: bool,
    /// It runs in the worktree this repository was opened from.
    pub here: bool,
    /// The folder still exists. Without it, the search can only be ended.
    pub available: bool,
    /// What was decided so far, oldest first.
    pub marks: Vec<(BisectVerdict, CommitSummary)>,
    /// The version checked out for testing.
    pub current: Option<CommitSummary>,
    /// Versions left to test after the current one; `None` until both a good and a bad version are known.
    pub remaining: Option<usize>,
    /// Roughly how many steps are left.
    pub steps: u32,
    pub outcome: Option<BisectOutcome>,
    /// The latest mark can be taken back.
    pub can_undo: bool,
}

/// The worktree of a search and its git directory.
struct Place {
    path: PathBuf,
    git_dir: PathBuf,
}

impl Place {
    fn is_own(&self) -> bool {
        marker(&self.git_dir).is_file()
    }

    fn is_here(&self, repo: &Repository) -> bool {
        self.git_dir == repo.git_dir()
    }
}

/// The words used for good and bad, which `git bisect start --term-…` can change.
struct Terms {
    good: String,
    bad: String,
}

impl Terms {
    fn read(git_dir: &Path) -> Self {
        let text = fs::read_to_string(git_dir.join("BISECT_TERMS")).unwrap_or_default();
        let mut lines = text
            .lines()
            .filter(|line| !line.is_empty() && !line.starts_with('-'));
        Self {
            bad: lines.next().unwrap_or("bad").to_owned(),
            good: lines.next().unwrap_or("good").to_owned(),
        }
    }

    fn verdict(&self, word: &str) -> Option<BisectVerdict> {
        match word {
            "skip" => Some(BisectVerdict::Skip),
            word if word == self.good => Some(BisectVerdict::Good),
            word if word == self.bad => Some(BisectVerdict::Bad),
            _ => None,
        }
    }

    fn word(&self, verdict: BisectVerdict) -> &str {
        match verdict {
            BisectVerdict::Good => &self.good,
            BisectVerdict::Bad => &self.bad,
            BisectVerdict::Skip => "skip",
        }
    }
}

/// Removes the folder of a search that did not start. It did not exist before, so everything in it is ours.
fn remove_unfinished(git: &Git, path: &Path) {
    /// Git leaves checking out files to a second process, which outlives a cancelled first one for a moment and
    /// creates the folder again.
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
    let mut quiet = 0;
    for _ in 0..40 {
        if fs::symlink_metadata(path).is_err() {
            quiet += 1;
            if quiet == 3 {
                break;
            }
        } else {
            quiet = 0;
            // Twice, because a worktree that was interrupted while being created is locked
            let removed = git
                .clone()
                .args(["worktree", "remove", "--force", "--force", "--"])
                .arg(path)
                .run();
            if removed.is_err() {
                let _ = fs::remove_dir_all(path);
            }
        }
        std::thread::sleep(PAUSE);
    }
    // Once more for an entry without its folder. Pruning would also forget other worktrees that are only away
    let _ = git
        .clone()
        .args(["worktree", "remove", "--force", "--force", "--"])
        .arg(path)
        .run();
}

impl Repository {
    /// Works out a search between a good version and a later bad one. Reads only.
    pub fn inspect_bisect(&self, good: &str, bad: &str) -> Result<BisectPlan> {
        let (good, bad) = (self.resolve(good)?, self.resolve(bad)?);
        if good == bad {
            return Err(GitError::invalid(
                "the good and the bad version are the same commit",
            ));
        }
        let is_ancestor = |first: &str, second: &str| -> Result<bool> {
            let output = self
                .git()
                .args(["merge-base", "--is-ancestor", first, second])
                .output()?;
            Ok(output.code == 0)
        };
        if !is_ancestor(&good, &bad)? {
            let error = GitError::invalid("the bad version does not contain the good one");
            return Err(if is_ancestor(&bad, &good)? {
                error.with_hint("They are the wrong way round: the good version has to be the older one.")
            } else {
                error.with_hint("Choose a good version from the history of the bad one.")
            });
        }
        let vars = bisect_vars(self.git(), &bad, std::slice::from_ref(&good), false)?;
        let mut summaries = self.summaries(&[good.clone(), bad.clone()])?;
        Ok(BisectPlan {
            good: summaries.remove(&good).unwrap_or_default(),
            bad: summaries.remove(&bad).unwrap_or_default(),
            commits: vars.all,
            steps: vars.steps,
            path: self.free_bisect_path(),
        })
    }

    /// Next to the repository, because tools that search upwards would otherwise find the repository's own files.
    fn free_bisect_path(&self) -> PathBuf {
        let name = format!("{}-bisect", self.name());
        (1..)
            .map(|number| match number {
                1 => self.root().with_file_name(&name),
                _ => self.root().with_file_name(format!("{name}-{number}")),
            })
            .find(|path| fs::symlink_metadata(path).is_err())
            .unwrap_or_else(|| self.root().with_file_name(name))
    }

    /// Starts the search in a new worktree. This worktree, its branch and its files are not involved.
    pub fn start_bisect(&self, plan: &BisectPlan, cancel: &Cancel) -> Result<()> {
        let path = plan.path.as_path();
        let check = || {
            if fs::symlink_metadata(path).is_ok() {
                return Err(GitError::stale(path.display()));
            }
            Ok(())
        };
        check()?;
        let target = format!("{}..{}", short(&plan.good.id), short(&plan.bad.id));
        self.mutate("bisect.start", &target, |git| {
            // Another window may have used the path while this one waited; cleaning up below would remove its search
            check()?;
            let started = self
                .without_hooks(git.clone())
                .cancel(cancel)
                .args(["worktree", "add", "-q", "--detach", "--"])
                .arg(path)
                .arg(&plan.bad.id)
                .run()
                .and_then(|_| {
                    let marker = marker(Repository::open(path)?.git_dir());
                    if let Some(folder) = marker.parent() {
                        fs::create_dir_all(folder)?;
                    }
                    fs::write(marker, "")?;
                    self.without_hooks(Git::at(path).writes())
                        .cancel(cancel)
                        .args(["bisect", "start", &plan.bad.id, &plan.good.id, "--"])
                        .run()
                });
            if started.is_err() {
                remove_unfinished(&git, path);
            }
            started.map(drop)
        })
    }

    /// All searches in progress in this repository's worktrees, including those started in a terminal.
    pub fn bisects(&self) -> Result<Vec<BisectSession>> {
        self.bisect_places()?
            .into_iter()
            .map(|place| self.read_bisect(place))
            .collect()
    }

    /// Records the verdict on the checked out version and checks out the next one to test.
    /// `commit` is the version the user looked at; if another one is checked out by now, nothing happens.
    pub fn mark_bisect(&self, path: &Path, commit: &str, verdict: BisectVerdict) -> Result<()> {
        let (place, repo) = self.bisect_repo(path)?;
        let check = || {
            let is_current = place.git_dir.join("BISECT_LOG").is_file() && repo.resolve("HEAD")? == commit;
            if is_current {
                Ok(())
            } else {
                Err(GitError::stale("the version being tested"))
            }
        };
        check()?;
        // Git records the verdict before it notices that it cannot check out the next version
        let modified = repo
            .git()
            .args([
                "status",
                "--porcelain",
                "--untracked-files=no",
                "--ignore-submodules=all",
            ])
            .run()?;
        if !modified.stdout.is_empty() {
            return Err(GitError::new(
                ErrorCode::DirtyWorktree,
                format!("files were changed in {}", place.path.display()),
            )
            .with_hint("Discard the changes there, so that the next version can be checked out."));
        }
        let terms = Terms::read(&place.git_dir);
        let word = terms.word(verdict);
        repo.mutate("bisect.mark", &format!("{word} {}", short(commit)), |git| {
            check()?;
            let git = self.without_hooks(git).args(["bisect", word, commit]);
            let output = git.output()?;
            if matches!(output.code, 0 | ONLY_SKIPPED_LEFT) {
                return Ok(());
            }
            let text = format!("{}\n{}", String::from_utf8_lossy(&output.stderr), output.text());
            Err(GitError::from_output("git bisect", &text))
        })
    }

    /// Takes back the latest verdict.
    pub fn undo_bisect_mark(&self, path: &Path) -> Result<()> {
        let (_, repo) = self.bisect_repo(path)?;
        if journal::next_undo_action(&repo)?.as_deref() != Some("bisect.mark") {
            return Err(GitError::new(
                ErrorCode::NotFound,
                "there is no verdict to take back",
            ));
        }
        repo.undo().map(drop)
    }

    /// Files changed in the folder of a search, which ending it would take away.
    pub fn bisect_changes(&self, path: &Path) -> Result<usize> {
        let place = self.bisect_place(path)?;
        if place.is_own() && place.path.is_dir() {
            self.uncommitted_in(&place.path)
        } else {
            Ok(0)
        }
    }

    /// Ends a search. A folder created for it is moved away as a whole, so undo can bring the search back; any other
    /// folder returns to the branch or commit it was on before. Changed files are only taken away with `force`.
    pub fn end_bisect(&self, path: &Path, force: bool) -> Result<()> {
        let place = self.bisect_place(path)?;
        if !place.is_own() {
            let (_, repo) = self.bisect_repo(path)?;
            return repo.mutate("bisect.end", &place.path.to_string_lossy(), |git| {
                self.without_hooks(git).args(["bisect", "reset"]).run()?;
                Ok(())
            });
        }
        if place.is_here(self) {
            return Err(GitError::invalid("a worktree cannot remove itself")
                .with_hint("End the search from the main repository."));
        }
        if place.git_dir.join("locked").exists() {
            return Err(GitError::new(
                ErrorCode::Locked,
                format!("the worktree {} is locked", place.path.display()),
            )
            .with_hint("Unlock it first: git worktree unlock <path>"));
        }
        let check = || {
            if !force && place.path.is_dir() && self.uncommitted_in(&place.path)? > 0 {
                return Err(GitError::new(
                    ErrorCode::DirtyWorktree,
                    format!("files were changed in {}", place.path.display()),
                ));
            }
            Ok(())
        };
        check()?;
        let name = place
            .git_dir
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        self.mutate("bisect.end", &place.path.to_string_lossy(), |_| {
            check()?;
            // Unlike removing a worktree, this never falls back to deleting: the folder may hold changes
            journal::retire_worktree(self, &name, &place.path)
        })
    }

    fn bisect_places(&self) -> Result<Vec<Place>> {
        let running = |dir: &Path| dir.join("BISECT_LOG").is_file();
        let mut places = vec![];
        if running(self.common_dir())
            && let Some(main) = self.worktrees()?.into_iter().next()
        {
            places.push(Place {
                path: main.path,
                git_dir: self.common_dir().to_owned(),
            });
        }
        for (name, path) in journal::linked_worktrees(self) {
            let git_dir = self.common_dir().join("worktrees").join(name);
            if running(&git_dir) {
                places.push(Place { path, git_dir });
            }
        }
        Ok(places)
    }

    fn bisect_place(&self, path: &Path) -> Result<Place> {
        let real = canonical(path);
        self.bisect_places()?
            .into_iter()
            .find(|place| canonical(&place.path) == real)
            .ok_or_else(|| {
                GitError::new(
                    ErrorCode::NotFound,
                    format!("no search is running in {}", path.display()),
                )
                .with_hint("It may have been ended elsewhere. Refresh the list.")
            })
    }

    /// Opens the worktree of a search. Its operations are recorded there, not among those of this worktree.
    fn bisect_repo(&self, path: &Path) -> Result<(Place, Repository)> {
        let place = self.bisect_place(path)?;
        if place.is_here(self) {
            return Ok((place, self.clone()));
        }
        let repo = self.open_worktree(&place.path)?;
        Ok((place, repo))
    }

    fn read_bisect(&self, place: Place) -> Result<BisectSession> {
        let mut session = BisectSession {
            own: place.is_own(),
            here: place.is_here(self),
            available: false,
            marks: vec![],
            current: None,
            remaining: None,
            steps: 0,
            outcome: None,
            can_undo: false,
            path: place.path.clone(),
        };
        let Ok((_, repo)) = self.bisect_repo(&place.path) else {
            return Ok(session);
        };
        session.available = true;
        let terms = Terms::read(&place.git_dir);
        let log = fs::read_to_string(place.git_dir.join("BISECT_LOG")).unwrap_or_default();
        let marks = parse_log(&log, &terms);
        let head = repo.resolve("HEAD").ok();
        let refs = BisectRefs::read(&repo, &terms)?;
        let mut left = vec![];
        if let Some(bad) = refs.bad.as_ref().filter(|_| !refs.good.is_empty()) {
            let first_parent = place.git_dir.join("BISECT_FIRST_PARENT").exists();
            let mut untested = false;
            let mut count = 0;
            range(repo.git(), bad, &refs.good, first_parent).stream(b'\n', |line| {
                let id = String::from_utf8_lossy(line).into_owned();
                untested = id != *bad && !refs.skipped.contains(&id);
                count += 1;
                if left.len() < LISTED {
                    left.push(id);
                }
                // One version that can still be tested is enough to know that the search goes on
                !untested
            })?;
            if untested {
                let vars = bisect_vars(repo.git(), bad, &refs.good, first_parent)?;
                session.remaining = Some(vars.after);
                session.steps = vars.steps;
                left.clear();
            } else if count == 1 {
                session.outcome = Some(BisectOutcome::Found {
                    commit: CommitSummary::default(),
                });
            } else {
                session.outcome = Some(BisectOutcome::Undecided {
                    commits: vec![],
                    count,
                });
            }
        }
        let ids: HashSet<&Oid> = marks.iter().map(|(_, id)| id).chain(&head).chain(&left).collect();
        let summaries = repo.summaries(&ids.into_iter().cloned().collect::<Vec<_>>())?;
        let summary = |id: &Oid| {
            summaries.get(id).cloned().unwrap_or_else(|| CommitSummary {
                id: id.clone(),
                ..CommitSummary::default()
            })
        };
        session.marks = marks
            .iter()
            .map(|(verdict, id)| (*verdict, summary(id)))
            .collect();
        session.current = head.as_ref().map(summary);
        match &mut session.outcome {
            Some(BisectOutcome::Found { commit }) => {
                *commit = left.first().map(summary).unwrap_or_default();
            }
            Some(BisectOutcome::Undecided { commits, .. }) => *commits = left.iter().map(summary).collect(),
            None => {}
        }
        session.can_undo = journal::next_undo_action(&repo)?.as_deref() == Some("bisect.mark");
        Ok(session)
    }

    /// Checking out an old version must not run a hook that came with it, for example through `core.hooksPath`.
    fn without_hooks(&self, git: Git) -> Git {
        let nowhere = self.common_dir().join("gitxium").join("no-hooks");
        git.arg("-c").arg(format!("core.hooksPath={}", nowhere.display()))
    }
}

struct BisectRefs {
    bad: Option<Oid>,
    good: Vec<Oid>,
    skipped: HashSet<Oid>,
}

impl BisectRefs {
    fn read(repo: &Repository, terms: &Terms) -> Result<Self> {
        let output = repo
            .git()
            .args([
                "for-each-ref",
                "--format=%(refname)%00%(objectname)",
                "refs/bisect",
            ])
            .run()?
            .text();
        let mut refs = Self {
            bad: None,
            good: vec![],
            skipped: HashSet::new(),
        };
        for line in output.lines() {
            let Some((name, id)) = line.split_once('\0') else {
                continue;
            };
            let name = name.trim_start_matches("refs/bisect/");
            if name == terms.bad {
                refs.bad = Some(id.to_owned());
                continue;
            }
            match name.rsplit_once('-').and_then(|(word, _)| terms.verdict(word)) {
                Some(BisectVerdict::Good) => refs.good.push(id.to_owned()),
                Some(BisectVerdict::Skip) => {
                    refs.skipped.insert(id.to_owned());
                }
                _ => {}
            }
        }
        Ok(refs)
    }
}

fn marker(git_dir: &Path) -> PathBuf {
    git_dir.join("gitxium").join("bisect")
}

fn short(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// The commits that may have introduced the problem.
fn range(git: Git, bad: &str, good: &[Oid], first_parent: bool) -> Git {
    let mut input = format!("{bad}\n");
    for id in good {
        input.push_str(&format!("^{id}\n"));
    }
    let git = git.args(["rev-list", "--stdin"]).stdin(input);
    if first_parent {
        git.arg("--first-parent")
    } else {
        git
    }
}

struct Vars {
    /// Versions left after testing the next one.
    after: usize,
    all: usize,
    steps: u32,
}

/// The numbers Git itself prints while bisecting.
fn bisect_vars(git: Git, bad: &str, good: &[Oid], first_parent: bool) -> Result<Vars> {
    let output = range(git, bad, good, first_parent)
        .arg("--bisect-vars")
        .run()?
        .text();
    let value = |name: &str| -> usize {
        output
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('=')?.parse().ok())
            .unwrap_or(0)
    };
    Ok(Vars {
        after: value("bisect_nr"),
        all: value("bisect_all"),
        steps: u32::try_from(value("bisect_steps")).unwrap_or(u32::MAX),
    })
}

/// Git comments every verdict in the log as `# good: [<id>] <subject>`.
fn parse_log(log: &str, terms: &Terms) -> Vec<(BisectVerdict, Oid)> {
    log.lines()
        .filter_map(|line| {
            let (word, rest) = line.strip_prefix("# ")?.split_once(": [")?;
            let (id, _) = rest.split_once(']')?;
            Some((terms.verdict(word)?, id.to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests;
