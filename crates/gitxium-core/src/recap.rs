//! What somebody did in a period, across many repositories: their own commits by repository and day, and what is still
//! unfinished there. Only reads, and never contacts a remote.

pub mod period;
pub mod release;
#[cfg(test)]
mod tests;
pub mod text;

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

use serde::{Deserialize, Serialize};

pub use period::{Period, Span};

use crate::{
    convention,
    error::{ErrorCode, GitError, Result},
    library::shelf,
    model::{Oid, Ongoing},
    repo::Repository,
    runner::{Cancel, Git},
};

/// Repositories read at a time. Each of them starts a few git processes that look at the whole worktree.
const AT_ONCE: usize = 4;
/// Git only knows the time of the commit, which is that of the author or later unless a clock was wrong.
const CLOCK_SLACK: i64 = 86_400;

/// What the user chose for reports. Kept as `recap` in the settings of the application.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    /// More addresses of the user than those configured in the repositories.
    pub emails: Vec<String>,
    pub arrange: text::Arrange,
    pub merges: bool,
    pub without_unfinished: bool,
    /// Repositories the page does not look at.
    pub left_out: Vec<PathBuf>,
}

impl Preferences {
    /// Reads them for another program than the application. The defaults when there are none.
    pub fn read(config: &Path) -> Self {
        let settings = shelf::read_settings(config).unwrap_or_default();
        serde_json::from_value(settings["recap"].clone()).unwrap_or_default()
    }
}

/// A repository to look at, with the name the user knows it by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub path: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub places: Vec<Place>,
    pub period: Period,
    /// Addresses of the user besides those configured in each repository.
    pub emails: Vec<String>,
    /// Merge commits count as well.
    pub merges: bool,
}

/// What kind of change a commit is, after the conventions for subject lines. In the order of a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    /// Something that worked before works differently now.
    Breaking,
    Features,
    Fixes,
    Performance,
    Refactoring,
    Documentation,
    Other,
}

impl Section {
    pub const ALL: [Self; 7] = [
        Self::Breaking,
        Self::Features,
        Self::Fixes,
        Self::Performance,
        Self::Refactoring,
        Self::Documentation,
        Self::Other,
    ];

    fn of(subject: &str) -> Self {
        let prefix = convention::prefix(subject);
        if prefix.as_ref().is_some_and(|prefix| prefix.breaking) {
            return Self::Breaking;
        }
        let emoji = convention::emoji(subject);
        let kind = match (&prefix, emoji) {
            (Some(prefix), _) => prefix.kind.as_str(),
            (None, Some(emoji)) => emoji.name,
            (None, None) => "",
        };
        match kind {
            "boom" => Self::Breaking,
            "feat" | "sparkles" => Self::Features,
            "fix" | "bug" | "ambulance" => Self::Fixes,
            "perf" | "zap" => Self::Performance,
            "refactor" | "recycle" => Self::Refactoring,
            "docs" | "memo" => Self::Documentation,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub id: Oid,
    pub author: String,
    pub email: String,
    /// When it was written, in Unix seconds.
    pub time: i64,
    pub subject: String,
    pub section: Section,
    /// The part of the project the subject names, as in `fix(parser): …`.
    pub scope: Option<String>,
    /// The subject without its prefix and symbol.
    pub text: String,
    /// All commits that this one stands for, itself included.
    #[serde(skip)]
    pub copies: Vec<Oid>,
}

impl Entry {
    fn new(id: Oid, author: String, email: String, time: i64, subject: String) -> Self {
        let plain = convention::with_prefix(&convention::with_emoji(&subject, None), None);
        let plain = plain.trim();
        Self {
            copies: vec![id.clone()],
            section: Section::of(&subject),
            scope: convention::prefix(&subject).and_then(|prefix| prefix.scope),
            text: if plain.is_empty() { &subject } else { plain }.to_owned(),
            id,
            author,
            email,
            time,
            subject,
        }
    }

    /// What stays the same when a commit is cherry-picked, rebased or amended.
    fn key(&self) -> Key {
        (self.email.to_lowercase(), self.time, self.subject.clone())
    }
}

type Key = (String, i64, String);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Day {
    /// `2026-12-24`, in local time.
    pub date: String,
    /// Latest first.
    pub commits: Vec<Entry>,
}

/// What still has to be done with the work in a repository, as of now.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Unfinished {
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Changed files; a new folder counts once.
    pub uncommitted: usize,
    pub conflicts: usize,
    pub ongoing: Option<Ongoing>,
    /// Commits on local branches that no remote is known to have. `None` without a remote to push to.
    pub unpushed: Option<usize>,
}

impl Unfinished {
    pub fn is_empty(&self) -> bool {
        self.uncommitted == 0
            && self.conflicts == 0
            && self.ongoing.is_none()
            && self.unpushed.unwrap_or_default() == 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoRecap {
    pub path: PathBuf,
    pub name: String,
    /// The addresses taken for the user's own, in lower case. Without any, nobody's commits are listed.
    pub emails: Vec<String>,
    /// Latest first; only days with commits.
    pub days: Vec<Day>,
    pub unfinished: Unfinished,
    /// Shared by all worktrees of a repository.
    #[serde(skip)]
    common_dir: PathBuf,
}

impl RepoRecap {
    pub fn commits(&self) -> impl DoubleEndedIterator<Item = &Entry> {
        self.days.iter().flat_map(|day| &day.commits)
    }

    fn retain(&mut self, mut wanted: impl FnMut(&Entry) -> bool) {
        for day in &mut self.days {
            day.commits.retain(&mut wanted);
        }
        self.days.retain(|day| !day.commits.is_empty());
    }
}

/// A repository that could not be read, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: PathBuf,
    pub name: String,
    pub code: ErrorCode,
    pub message: String,
}

/// What became of one place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Read(RepoRecap),
    Skipped(Skipped),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recap {
    pub period: Period,
    /// All that could be read, even without commits, in the order they were asked for.
    pub repositories: Vec<RepoRecap>,
    pub skipped: Vec<Skipped>,
}

impl Recap {
    /// Puts together what was read, in this order. A commit that several clones or worktrees have counts for the first.
    pub fn assemble<'a>(period: Period, outcomes: impl IntoIterator<Item = &'a Outcome>) -> Self {
        let mut recap = Self {
            period,
            repositories: vec![],
            skipped: vec![],
        };
        let mut seen: HashSet<Oid> = HashSet::new();
        let mut known: HashSet<PathBuf> = HashSet::new();
        for outcome in outcomes {
            let mut repo = match outcome {
                Outcome::Read(repo) => repo.clone(),
                Outcome::Skipped(skipped) => {
                    recap.skipped.push(skipped.clone());
                    continue;
                }
            };
            // By ID and not by author, time and subject: scripts commit the same text to many repositories at once
            repo.retain(|commit| !commit.copies.iter().any(|id| seen.contains(id)));
            seen.extend(repo.commits().flat_map(|commit| commit.copies.iter().cloned()));
            if !known.insert(repo.common_dir.clone()) {
                // The branches are the same as in the worktree listed before
                repo.unfinished.unpushed = None;
            }
            recap.repositories.push(repo);
        }
        recap
    }

    pub fn commits(&self) -> impl Iterator<Item = &Entry> {
        self.repositories.iter().flat_map(RepoRecap::commits)
    }

    /// The same without some commits.
    #[must_use]
    pub fn without(mut self, left_out: &HashSet<Oid>) -> Self {
        for repo in &mut self.repositories {
            repo.retain(|commit| !left_out.contains(&commit.id));
        }
        self
    }

    /// Something was read, but nowhere is it known whose commits to look for.
    pub fn lacks_identity(&self) -> bool {
        !self.repositories.is_empty() && self.repositories.iter().all(|repo| repo.emails.is_empty())
    }
}

/// Reads all places, a few at a time. `on_outcome` hears about each one as soon as it is known, in any order, with its
/// index. A place that cannot be read is skipped; the only error is that the work was cancelled.
pub fn gather(
    request: &Request,
    cancel: &Cancel,
    on_outcome: &mut dyn FnMut(usize, &Outcome),
) -> Result<Recap> {
    let next = AtomicUsize::new(0);
    let mut outcomes: Vec<Option<Outcome>> = vec![None; request.places.len()];
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel();
        for _ in 0..AT_ONCE.min(request.places.len()) {
            let (sender, next) = (sender.clone(), &next);
            scope.spawn(move || {
                while let Some((ix, place)) = {
                    let ix = next.fetch_add(1, Ordering::Relaxed);
                    request.places.get(ix).map(|place| (ix, place))
                } {
                    if cancel.is_cancelled() || sender.send((ix, look(place, request, cancel))).is_err() {
                        return;
                    }
                }
            });
        }
        drop(sender);
        for (ix, outcome) in receiver {
            if !cancel.is_cancelled() {
                on_outcome(ix, &outcome);
            }
            outcomes[ix] = Some(outcome);
        }
    });
    if cancel.is_cancelled() {
        return Err(GitError::new(ErrorCode::Cancelled, "operation cancelled"));
    }
    Ok(Recap::assemble(request.period.clone(), outcomes.iter().flatten()))
}

fn look(place: &Place, request: &Request, cancel: &Cancel) -> Outcome {
    let read = || -> Result<RepoRecap> {
        // A report must not download what a partial clone left out
        let repo = Repository::open(&place.path)?.offline();
        let config = Config::read(&repo, &request.emails)?;
        let commits = repo.own_commits(request, &config.emails, cancel)?;
        let glance = repo.glance()?;
        let unpushed = if config.has_remote {
            Some(repo.count_unpushed(cancel)?)
        } else {
            None
        };
        Ok(RepoRecap {
            path: place.path.clone(),
            name: place.name.clone(),
            days: by_day(commits, &request.period),
            emails: config.emails,
            unfinished: Unfinished {
                branch: glance.branch,
                uncommitted: glance.changes,
                conflicts: glance.conflicts,
                ongoing: glance.ongoing,
                unpushed,
            },
            common_dir: repo.common_dir().to_owned(),
        })
    };
    match read() {
        Ok(repo) => Outcome::Read(repo),
        Err(error) => Outcome::Skipped(Skipped {
            path: place.path.clone(),
            name: place.name.clone(),
            code: error.code,
            message: error.message,
        }),
    }
}

fn by_day(mut commits: Vec<Entry>, period: &Period) -> Vec<Day> {
    // Git sorts by the time of the commit
    commits.sort_by_key(|commit| std::cmp::Reverse(commit.time));
    let mut days: Vec<Day> = vec![];
    for commit in commits {
        let date = period.day_of(commit.time);
        match days.last_mut() {
            Some(day) if day.date == date => day.commits.push(commit),
            _ => days.push(Day {
                date,
                commits: vec![commit],
            }),
        }
    }
    days
}

/// Keeps the first of all commits that are copies of each other.
fn unite(commits: impl IntoIterator<Item = Entry>) -> Vec<Entry> {
    let mut places: HashMap<Key, usize> = HashMap::new();
    let mut kept: Vec<Entry> = vec![];
    for commit in commits {
        match places.get(&commit.key()) {
            Some(ix) => kept[*ix].copies.push(commit.id),
            None => {
                places.insert(commit.key(), kept.len());
                kept.push(commit);
            }
        }
    }
    kept
}

/// What the settings of a repository say, asked in one go.
struct Config {
    /// In lower case, each once.
    emails: Vec<String>,
    has_remote: bool,
}

impl Config {
    /// Takes the addresses of all levels, not only the one that wins: whoever has another one for work is the same person.
    fn read(repo: &Repository, more: &[String]) -> Result<Self> {
        let output = repo
            .git()
            .args(["config", "--null", "--get-regexp"])
            .arg(r"^((user|author)\.email|remote\..*\.url)$")
            .output()?;
        // 1 means that nothing matched
        if !matches!(output.code, 0 | 1) {
            return Err(GitError::from_output(
                "git config --get-regexp",
                &String::from_utf8_lossy(&output.stderr),
            ));
        }
        let mut config = Self {
            emails: vec![],
            has_remote: false,
        };
        let text = output.text();
        let mut found: Vec<&str> = vec![];
        for entry in text.split('\0') {
            let (key, value) = entry.split_once('\n').unwrap_or((entry, ""));
            if key.starts_with("remote.") {
                config.has_remote = true;
            } else {
                found.push(value);
            }
        }
        let variable = std::env::var("GIT_AUTHOR_EMAIL").unwrap_or_default();
        let all = found.into_iter().chain([variable.as_str()]);
        for email in all.chain(more.iter().map(String::as_str)) {
            let email = email.trim().to_lowercase();
            if !email.is_empty() && !config.emails.contains(&email) {
                config.emails.push(email);
            }
        }
        Ok(config)
    }
}

/// `git log` in the form `read_log` takes. Revisions follow.
fn log(repo: &Repository, merges: bool, cancel: &Cancel) -> Git {
    let git = repo
        .git()
        .args([
            "-c",
            "log.showSignature=false",
            "log",
            "-z",
            "--no-show-signature",
        ])
        .args([
            "--encoding=UTF-8",
            "--format=%H%x00%at%x00%an%x00%ae%x00%aE%x00%s",
        ])
        // Git otherwise flushes after every commit when writing to a pipe
        .env("GIT_FLUSH", "0")
        .cancel(cancel);
    if merges { git } else { git.arg("--no-merges") }
}

/// Reads commits with the address `.mailmap` gives them next to the one they have.
fn read_log(git: Git, mut wanted: impl FnMut(&Entry, &str) -> bool) -> Result<Vec<Entry>> {
    let mut commits = vec![];
    let mut fields: Vec<String> = Vec::with_capacity(6);
    git.stream(0, |field| {
        fields.push(String::from_utf8_lossy(field).into_owned());
        if let Ok([id, time, author, email, mapped, subject]) =
            <[String; 6]>::try_from(std::mem::take(&mut fields)).map_err(|rest| fields = rest)
        {
            let commit = Entry::new(id, author, email, time.parse().unwrap_or_default(), subject);
            if wanted(&commit, &mapped) {
                commits.push(commit);
            }
        }
        true
    })?;
    Ok(commits)
}

impl Repository {
    fn own_commits(&self, request: &Request, emails: &[String], cancel: &Cancel) -> Result<Vec<Entry>> {
        if emails.is_empty() {
            return Ok(vec![]);
        }
        let period = &request.period;
        let mut git = log(self, request.merges, cancel);
        let since = period.since() - CLOCK_SLACK;
        if since > 0 {
            // Lets Git stop there instead of reading the whole history
            git = git.arg(format!("--since=@{since} +0000"));
        }
        // HEAD may be on no branch, or not exist yet
        git = git.args(["--ignore-missing", "--branches", "--remotes", "HEAD", "--"]);
        let is_own = |email: &str| {
            let email = email.trim().to_lowercase();
            emails.contains(&email)
        };
        let commits = read_log(git, |commit, mapped| {
            period.contains(commit.time) && (is_own(&commit.email) || is_own(mapped))
        })?;
        Ok(unite(commits))
    }

    fn count_unpushed(&self, cancel: &Cancel) -> Result<usize> {
        let count = self
            .git()
            .args(["rev-list", "--count", "--branches", "--not", "--remotes", "--"])
            .cancel(cancel)
            .run()?;
        Ok(count.line().parse().unwrap_or_default())
    }
}
