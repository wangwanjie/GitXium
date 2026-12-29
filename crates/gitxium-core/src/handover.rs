//! Work handed over between people and agents: what is in a task, who recorded which part, and notes in both directions.
//!
//! Three kinds of information are kept apart. Commits and files come from the repository. Who made a commit comes from
//! the journal, and only where a snapshot proves it. Everything else, such as "the tests pass", is a statement by
//! whoever wrote the note.

mod accept;
#[cfg(test)]
mod tests;

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

pub use self::accept::{Acceptance, Piece, TaskSource};
use crate::{
    candidate::{Candidate, CommitScope},
    error::{ErrorCode, GitError, Result},
    journal::{self, Activity, Steps},
    model::{Actor, ChangeKind, DiffSource, FileChange, Oid},
    publish::PushCommit,
    repo::Repository,
    runner::Cancel,
    worktree::canonical,
};

/// Commits listed for a task; the count is always complete.
const COMMITS: usize = 200;
/// More changed files than this are not compared one by one.
const COMPARED: usize = 500;
/// More uncommitted files than this are not captured, so later changes to them go unnoticed.
const CAPTURED: usize = 2000;
/// The same for their total size; capturing copies them.
const CAPTURED_BYTES: u64 = 64 << 20;
/// Notes kept in a repository; the oldest go first.
const KEPT: usize = 500;
const TITLE: usize = 200;
const TEXT: usize = 8_000;
const ITEMS: usize = 50;

/// What whoever did the work says about it. GitXium checks none of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Statement {
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub checks: Vec<Check>,
    #[serde(default)]
    pub unfinished: Vec<String>,
}

/// A check the author of a statement reports, such as running the tests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    pub result: CheckResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckResult {
    Passed,
    Failed,
    NotRun,
}

/// What a person decided about a task. It is information for the agent and permits nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Accepted,
    ChangesWanted,
    Declined,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Content {
    Statement(Statement),
    /// From the person to whoever works on the task: an assignment, or an answer when there is a decision.
    Reply {
        decision: Option<Decision>,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    /// Comparable with the IDs of journal entries.
    pub id: String,
    pub time: i64,
    pub actor: Actor,
    /// The worktree it is about, by the name the journal uses.
    pub worktree: String,
    /// `None` when HEAD was detached.
    pub branch: Option<String>,
    pub head: Option<Oid>,
    /// The complete content of the folder at that time as a tree; `None` when it could not be captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Oid>,
    #[serde(flatten)]
    pub body: Content,
}

impl Note {
    pub fn statement(&self) -> Option<&Statement> {
        match &self.body {
            Content::Statement(statement) => Some(statement),
            Content::Reply { .. } => None,
        }
    }
}

/// A line of work that can be looked at as a whole: a folder with its branch, or a branch whose folder is gone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSummary {
    /// The branch, or `@` and the folder when HEAD is detached there.
    pub id: String,
    pub branch: Option<String>,
    pub head: Oid,
    /// `None` when the branch is not checked out anywhere.
    pub folder: Option<PathBuf>,
    /// It is in this very folder, mixed with everything else that happens here.
    pub here: bool,
    /// Commits the current branch does not have. Always 0 for work in this folder.
    pub commits: usize,
    /// Files with uncommitted changes; `None` when nobody can tell.
    pub uncommitted: Option<usize>,
    /// GitXium recorded operations of an agent there.
    pub agent_seen: bool,
    /// When something last happened there as far as anyone can tell: operations, notes, commits and edited files.
    pub last_active: i64,
    /// The latest statement.
    pub statement: Option<Note>,
    /// The latest note from the person.
    pub reply: Option<Note>,
    /// The decision in that note is about what is there now: nothing was committed or handed over since.
    pub decision_holds: bool,
}

/// The recorded operation that made a commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Origin {
    pub entry: String,
    pub actor: Actor,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskCommit {
    pub id: Oid,
    pub subject: String,
    /// `None` means that nothing recorded who made it.
    pub origin: Option<Origin>,
    /// The current branch has a commit with the same change.
    pub taken: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskFile {
    #[serde(flatten)]
    pub change: FileChange,
    /// The file has this very content in the current folder already.
    pub same_here: bool,
}

/// Everything known about one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Task {
    #[serde(flatten)]
    pub summary: TaskSummary,
    /// Where the work starts: the commit it shares with the current branch, or for work in this folder the commit
    /// before the first operation of an agent. `None` when there is no such commit.
    pub base: Option<PushCommit>,
    /// Newest first, up to a limit.
    pub commits: Vec<TaskCommit>,
    pub commit_count: usize,
    /// What the commits change together.
    pub files: Vec<TaskFile>,
    /// Never attributed to anyone: files are edited outside GitXium.
    pub uncommitted: Vec<TaskFile>,
    /// The uncommitted content as a tree, to accept parts of exactly this. `None` when it cannot be captured.
    pub content: Option<Oid>,
    #[serde(flatten)]
    pub steps: Steps,
    /// Oldest first.
    pub notes: Vec<Note>,
    /// Whether commits or files changed after the latest statement; `None` without one, or when nobody can tell.
    pub changed_since: Option<bool>,
}

/// The notes about the work in this folder, for whoever does it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnNotes {
    pub branch: Option<String>,
    /// Oldest first.
    pub notes: Vec<Note>,
    /// See `Task::changed_since`.
    pub changed_since: Option<bool>,
}

/// Where a task is, before anything about it is worked out.
struct Place {
    branch: Option<String>,
    head: Oid,
    /// Set while the folder exists.
    repo: Option<Repository>,
    key: Option<String>,
    here: bool,
    notes: Vec<Note>,
}

impl Place {
    fn id(&self) -> String {
        match (&self.branch, &self.repo) {
            (Some(branch), _) => branch.clone(),
            (None, Some(repo)) => format!("@{}", repo.root().display()),
            (None, None) => format!("@{}", self.head),
        }
    }

    fn statement(&self) -> Option<&Note> {
        self.notes.iter().rfind(|note| note.statement().is_some())
    }
}

fn file(repo: &Repository) -> PathBuf {
    journal::folder(repo).join("handover.jsonl")
}

/// Oldest first. Damaged lines are skipped.
fn read(repo: &Repository) -> Result<Vec<Note>> {
    let data = match fs::read(file(repo)) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(error) => return Err(error.into()),
    };
    Ok(data
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect())
}

/// Adds a note; the journal lock must be held.
fn write(repo: &Repository, note: &Note) -> Result<()> {
    let encode = |note: &Note| {
        serde_json::to_vec(note)
            .map(|mut line| {
                line.push(b'\n');
                line
            })
            .map_err(|error| GitError::invalid(error.to_string()))
    };
    let mut line = encode(note)?;
    let notes = read(repo)?;
    if notes.len() >= KEPT {
        let mut data = vec![];
        // Each side has its own share, so that no agent can push out what the person wrote
        let mut left = [KEPT / 4; 2];
        let mut kept: Vec<&Note> = notes
            .iter()
            .rev()
            .filter(|note| {
                let share = &mut left[usize::from(note.statement().is_some())];
                let fits = *share > 0;
                *share = share.saturating_sub(1);
                fits
            })
            .collect();
        kept.reverse();
        for kept in kept {
            data.extend(encode(kept)?);
        }
        data.extend(line);
        let draft = file(repo).with_extension("new");
        fs::write(&draft, data)?;
        fs::rename(draft, file(repo))?;
        return Ok(());
    }
    let mut out = fs::File::options()
        .create(true)
        .read(true)
        .append(true)
        .open(file(repo))?;
    if out.metadata()?.len() > 0 {
        out.seek(SeekFrom::End(-1))?;
        let mut last = [0];
        out.read_exact(&mut last)?;
        if last != *b"\n" {
            // A crash cut the last line short; keep the damage to that line
            line.insert(0, b'\n');
        }
    }
    out.write_all(&line)?;
    Ok(())
}

/// Drops characters that would let a text pretend to be something else: control characters except line breaks and
/// tabs, and those that change the direction of writing.
pub fn plain(text: &str) -> String {
    text.chars()
        .filter(|character| {
            let steers = matches!(
                character,
                '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
            );
            !steers && (!character.is_control() || matches!(character, '\n' | '\t'))
        })
        .collect()
}

impl Statement {
    fn plain(&self) -> Self {
        Self {
            title: plain(&self.title),
            summary: plain(&self.summary),
            checks: self
                .checks
                .iter()
                .map(|check| Check {
                    name: plain(&check.name),
                    result: check.result,
                })
                .collect(),
            unfinished: self.unfinished.iter().map(|text| plain(text)).collect(),
        }
    }

    fn check(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            return Err(GitError::invalid("the title is empty").with_hint("Name the task in a few words."));
        }
        let texts = self
            .checks
            .iter()
            .map(|check| &check.name)
            .chain(&self.unfinished);
        let too_long = self.title.chars().count() > TITLE
            || self.title.contains('\n')
            || self.summary.chars().count() > TEXT
            || self.checks.len() > ITEMS
            || self.unfinished.len() > ITEMS
            || texts.clone().any(|text| text.chars().count() > TITLE * 5);
        if too_long {
            return Err(GitError::invalid("the statement is too long").with_hint(format!(
                "Use a title of one line with up to {TITLE} characters, a summary of up to {TEXT}, and lists of up to {ITEMS} short items."
            )));
        }
        if texts.into_iter().any(|text| text.trim().is_empty()) {
            return Err(GitError::invalid("a check or unfinished item is empty"));
        }
        Ok(())
    }
}

/// Everything in the folder of `repo` that differs from its last commit, as one candidate.
fn uncommitted(repo: &Repository) -> Result<Candidate> {
    let status = repo.status()?;
    let paths: Vec<String> = status
        .unstaged
        .iter()
        .flat_map(|file| file.old_path.iter().chain([&file.path]))
        .cloned()
        .collect();
    let size: u64 = paths
        .iter()
        .filter_map(|path| repo.root().join(path).symlink_metadata().ok())
        .map(|found| found.len())
        .sum();
    if paths.len() + status.staged.len() > CAPTURED || size > CAPTURED_BYTES {
        return Err(GitError::invalid("too much is changed to capture it"));
    }
    let scope = if paths.is_empty() {
        CommitScope::Index
    } else {
        CommitScope::IndexAndPaths(paths)
    };
    repo.candidate(&scope, &Cancel::new())
}

impl Repository {
    /// Leaves a statement about the work in this folder, for the person to look at.
    pub fn hand_over(&self, statement: &Statement) -> Result<Note> {
        let statement = &statement.plain();
        statement.check()?;
        self.mutate(journal::HAND_OVER, statement.title.trim(), |_| {
            let head = self.head_commit()?;
            let note = Note {
                content: uncommitted(self).ok().map(|found| found.info.id.tree),
                branch: self.current_branch()?,
                worktree: self.worktree_id()?,
                ..self.new_note(head, Content::Statement(statement.clone()))?
            };
            write(self, &note)?;
            Ok(note)
        })
    }

    /// Leaves a note for whoever works on a task. Nothing of the task changes.
    pub fn reply_to_task(&self, id: &str, decision: Option<Decision>, text: &str) -> Result<Note> {
        let text = text.trim();
        if text.is_empty() && decision.is_none_or(|decision| decision == Decision::ChangesWanted) {
            return Err(GitError::invalid("the note is empty").with_hint("Write what should be done."));
        }
        if text.chars().count() > TEXT {
            return Err(GitError::invalid(format!(
                "the note is longer than {TEXT} characters"
            )));
        }
        let place = self.place(id)?;
        self.mutate(journal::REPLY, id, |_| {
            let body = Content::Reply {
                decision,
                text: text.to_owned(),
            };
            let worktree = match (&place.key, &place.repo) {
                (Some(key), _) => key.clone(),
                (None, Some(repo)) => repo.worktree_id()?,
                (None, None) => String::new(),
            };
            let note = Note {
                branch: place.branch.clone(),
                worktree,
                ..self.new_note(Some(place.head.clone()), body)?
            };
            write(self, &note)?;
            Ok(note)
        })
    }

    fn new_note(&self, head: Option<Oid>, body: Content) -> Result<Note> {
        let now = journal::now();
        let last = read(self)?
            .last()
            .and_then(|note| note.id.parse::<u128>().ok())
            .unwrap_or(0);
        Ok(Note {
            id: format!("{:016}", now.as_micros().max(last + 1)),
            time: i64::try_from(now.as_secs()).unwrap_or(i64::MAX),
            actor: self.actor(),
            worktree: String::new(),
            branch: None,
            head,
            content: None,
            body,
        })
    }

    /// Creates a branch and a folder for a task, starting at exactly the commit that was shown.
    pub fn add_task_worktree(&self, path: &Path, branch: &str, base: &Oid) -> Result<()> {
        self.check_ref_name("refs/heads/", branch)?;
        let full = self.root().join(path);
        let base = self.resolve(base)?;
        self.mutate("worktree.add", &full.to_string_lossy(), |git| {
            git.args(["worktree", "add", "-q", "-b", branch, "--"])
                .arg(&full)
                .arg(&base)
                .run()?;
            Ok(())
        })
    }

    /// The notes about the work in this folder. Reads only.
    pub fn own_notes(&self) -> Result<OwnNotes> {
        let branch = self.current_branch()?;
        let Some(head) = self.head_commit()? else {
            return Ok(OwnNotes {
                branch,
                notes: vec![],
                changed_since: None,
            });
        };
        let key = journal::known_key(self);
        let notes = self.notes_about(&read(self)?, branch.as_deref(), key.as_deref(), &head)?;
        let place = Place {
            branch: branch.clone(),
            head,
            repo: Some(self.clone()),
            key,
            here: true,
            notes,
        };
        let content = uncommitted(self).ok().map(|found| found.info.id.tree);
        Ok(OwnNotes {
            branch,
            changed_since: changed_since(&place, content.as_ref()),
            notes: place.notes,
        })
    }

    /// Tasks in the worktrees and branches of this repository. Reads only.
    pub fn tasks(&self) -> Result<Vec<TaskSummary>> {
        let activity = journal::activity(self)?;
        let places = self.places()?;
        places
            .iter()
            .map(|place| self.summarize(place, &activity))
            .collect()
    }

    /// Everything about one task. Reads only.
    pub fn task(&self, id: &str) -> Result<Task> {
        let place = self.place(id)?;
        let summary = self.summarize(&place, &journal::activity(self)?)?;
        let steps = match &place.key {
            Some(key) => self.steps_of(key, place.branch.as_deref())?,
            None => Steps::default(),
        };
        let found = match &place.repo {
            Some(repo) => uncommitted(repo).ok(),
            None => None,
        };
        let (uncommitted, content) = match (&found, &place.repo) {
            (Some(found), _) => (found.info.files.clone(), Some(found.info.id.tree.clone())),
            // Conflicts for example: still listed, but not to be accepted
            (None, Some(repo)) => (repo.changed_files(&DiffSource::Worktree)?, None),
            (None, None) => (vec![], None),
        };
        let (steps, base) = if place.here {
            let steps = since_first_agent(steps, &place.notes);
            let first = steps.steps.first().and_then(|step| step.head_before.clone());
            let base = match first {
                Some(first) if self.is_ancestor(&first, &place.head)? => Some(first),
                _ => None,
            };
            (steps, base)
        } else {
            let output = self.git().args(["merge-base", "HEAD", &place.head]).output()?;
            (steps, (output.code == 0).then(|| output.line()))
        };
        let (listed, commit_count) = match (&base, place.here) {
            (Some(base), true) => self.log_range(&[&format!("{base}..{}", place.head)], COMMITS)?,
            (None, true) => (vec![], 0),
            (_, false) => self.log_range(&[&format!("HEAD..{}", place.head)], COMMITS)?,
        };
        let changed = match &base {
            Some(base) => self.changed_files(&DiffSource::Range {
                from: base.clone(),
                to: place.head.clone(),
                three_dot: false,
            })?,
            None => vec![],
        };
        let taken = if place.here || listed.is_empty() {
            HashSet::new()
        } else {
            self.taken(&place.head, &changed)?
        };
        let origins: HashMap<&Oid, Origin> = steps
            .steps
            .iter()
            .flat_map(|step| {
                let origin = Origin {
                    entry: step.entry.id.clone(),
                    actor: step.entry.actor,
                };
                step.commits.iter().map(move |id| (id, origin.clone()))
            })
            .collect();
        let commits = listed
            .into_iter()
            .map(|commit| TaskCommit {
                origin: origins.get(&commit.id).cloned(),
                taken: taken.contains(&commit.id),
                id: commit.id,
                subject: commit.subject,
            })
            .collect();
        let base = match base {
            Some(base) => self.log_range(&["-1", &base], 1)?.0.pop(),
            None => None,
        };
        Ok(Task {
            base,
            commits,
            commit_count,
            files: self.mark_same(changed, &place, true)?,
            uncommitted: self.mark_same(uncommitted, &place, false)?,
            changed_since: changed_since(&place, content.as_ref()),
            content,
            steps,
            notes: place.notes,
            summary,
        })
    }

    fn summarize(&self, place: &Place, activity: &HashMap<String, Activity>) -> Result<TaskSummary> {
        let commits = if place.here {
            0
        } else {
            let range = format!("HEAD..{}", place.head);
            let count = self.git().args(["rev-list", "--count", &range, "--"]).run()?;
            count.line().parse().unwrap_or(0)
        };
        let recorded = place.key.as_ref().and_then(|key| activity.get(key));
        let moments = [
            recorded.map(|activity| activity.last),
            place.notes.iter().map(|note| note.time).max(),
            self.last_move(place)?,
            place.repo.as_ref().and_then(last_edit),
        ];
        let reply = place.notes.iter().rfind(|note| note.statement().is_none());
        let decision_holds = reply.is_some_and(|reply| {
            reply.head.as_ref() == Some(&place.head)
                && place.statement().is_none_or(|statement| statement.id < reply.id)
        });
        Ok(TaskSummary {
            id: place.id(),
            branch: place.branch.clone(),
            head: place.head.clone(),
            folder: place.repo.as_ref().map(|repo| repo.root().to_owned()),
            here: place.here,
            commits,
            uncommitted: match &place.repo {
                Some(repo) => self.uncommitted_in(repo.root()).ok(),
                None => Some(0),
            },
            agent_seen: recorded.is_some_and(|activity| activity.agent),
            last_active: moments.into_iter().flatten().max().unwrap_or(0),
            statement: place.statement().cloned(),
            reply: reply.cloned(),
            decision_holds,
        })
    }

    /// When HEAD last moved there, which includes the creation of the folder. Without a record of that, the date of
    /// the commit has to do.
    fn last_move(&self, place: &Place) -> Result<Option<i64>> {
        if let Some(repo) = &place.repo {
            let output = repo
                .git()
                .args(["log", "-g", "-1", "--format=%gd", "--date=unix", "HEAD", "--"])
                .output()?;
            // `HEAD@{1766530000}`
            let line = output.line();
            let time = line.split_once("@{").and_then(|(_, rest)| rest.strip_suffix('}'));
            if let Some(time) = time.and_then(|time| time.parse().ok()) {
                return Ok(Some(time));
            }
        }
        let output = self
            .git()
            .args(["log", "-1", "--format=%ct", &place.head, "--"])
            .run()?;
        Ok(output.line().parse().ok())
    }

    fn place(&self, id: &str) -> Result<Place> {
        self.places()?
            .into_iter()
            .find(|place| place.id() == id)
            .ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("no task named {id}"))
                    .with_hint("Refresh the list; its branch or folder may have been removed.")
            })
    }

    /// Other worktrees first in the order git lists them, then branches that only have a statement left, and this
    /// folder at the end if an agent was here.
    fn places(&self) -> Result<Vec<Place>> {
        let Some(own_head) = self.head_commit()? else {
            return Ok(vec![]);
        };
        let own_branch = self.current_branch()?;
        let notes = read(self)?;
        let mut places = vec![];
        for worktree in self.worktrees()? {
            let Some(head) = worktree.head else {
                continue;
            };
            if canonical(&worktree.path) == canonical(self.root()) {
                continue;
            }
            // A folder that is gone or damaged leaves the branch to look at
            let repo = self.open_worktree(&worktree.path).ok();
            if repo.as_ref().is_some_and(Repository::is_bare) || (repo.is_none() && worktree.branch.is_none())
            {
                continue;
            }
            let key = repo.as_ref().and_then(journal::known_key);
            let mut about = self.notes_about(&notes, worktree.branch.as_deref(), key.as_deref(), &head)?;
            let key = key.or_else(|| about.last().map(|note| note.worktree.clone()));
            about.sort_by(|a, b| a.id.cmp(&b.id));
            places.push(Place {
                branch: worktree.branch,
                head,
                repo,
                key,
                here: false,
                notes: about,
            });
        }
        let mut seen: HashSet<String> = places
            .iter()
            .filter_map(|place| place.branch.clone())
            .chain(own_branch.clone())
            .collect();
        for note in notes.iter().rev() {
            let Some(branch) = note.branch.as_ref().filter(|_| note.statement().is_some()) else {
                continue;
            };
            if !seen.insert(branch.clone()) {
                continue;
            }
            let Ok(head) = self.resolve(&format!("refs/heads/{branch}")) else {
                continue;
            };
            let about = self.notes_about(&notes, Some(branch), Some(&note.worktree), &head)?;
            places.push(Place {
                branch: Some(branch.clone()),
                head,
                repo: None,
                key: Some(note.worktree.clone()),
                here: false,
                notes: about,
            });
        }
        let key = journal::known_key(self);
        let about = self.notes_about(&notes, own_branch.as_deref(), key.as_deref(), &own_head)?;
        let mut here = Place {
            branch: own_branch,
            head: own_head,
            repo: Some(self.clone()),
            key,
            here: true,
            notes: about,
        };
        let worked = match &here.key {
            Some(key) if here.notes.is_empty() => {
                let steps = self.steps_of(key, here.branch.as_deref())?;
                steps.steps.iter().any(|step| step.entry.actor == Actor::Agent)
            }
            _ => !here.notes.is_empty(),
        };
        if worked {
            here.notes.sort_by(|a, b| a.id.cmp(&b.id));
            places.push(here);
        }
        Ok(places)
    }

    /// Notes about this line of work. Names of branches get used again, so a note from another folder only counts
    /// while the branch still contains the commit it was written for.
    fn notes_about(
        &self,
        notes: &[Note],
        branch: Option<&str>,
        key: Option<&str>,
        head: &str,
    ) -> Result<Vec<Note>> {
        let mut found = vec![];
        for note in notes.iter().filter(|note| note.branch.as_deref() == branch) {
            let same_folder = key == Some(note.worktree.as_str());
            let fits = match &note.head {
                _ if same_folder && branch.is_some() => true,
                Some(old) if branch.is_some() || same_folder => self.is_ancestor(old, head).unwrap_or(false),
                _ => false,
            };
            if fits {
                found.push(note.clone());
            }
        }
        Ok(found)
    }

    /// Commits of `head` whose change the current branch has under another ID.
    fn taken(&self, head: &str, changed: &[FileChange]) -> Result<HashSet<Oid>> {
        let range = format!("HEAD...{head}");
        let mut git = self.git().env("GIT_LITERAL_PATHSPECS", "1").args([
            "rev-list",
            "--cherry-mark",
            "--right-only",
            "--no-merges",
            &range,
            "--",
        ]);
        // Comparing changes reads every diff, so other files are left out of it. A file changed back and forth is
        // missing here, and its commits then only count as not taken
        if changed.len() <= 100 {
            git = git.args(
                changed
                    .iter()
                    .flat_map(|file| file.old_path.iter().chain([&file.path])),
            );
        }
        Ok(git
            .run()?
            .text()
            .lines()
            .filter_map(|line| line.strip_prefix('='))
            .map(str::to_owned)
            .collect())
    }

    /// Finds out which files are in the current folder already, just as the task has them.
    fn mark_same(&self, files: Vec<FileChange>, place: &Place, committed: bool) -> Result<Vec<TaskFile>> {
        let mut same = HashSet::new();
        if !place.here && files.len() <= COMPARED {
            let paths: Vec<&str> = files
                .iter()
                .filter(|file| file.kind != ChangeKind::Deleted)
                .map(|file| file.path.as_str())
                .collect();
            let theirs = match (&place.repo, committed) {
                (_, true) => self.blobs(&place.head, &paths)?,
                (Some(repo), false) => repo.hashes(&paths)?,
                (None, false) => HashMap::new(),
            };
            let ours = self.hashes(&paths)?;
            let exists = |path: &str| {
                journal::blocker(self.root(), &journal::Raw::from(path)).is_none()
                    && self.root().join(path).symlink_metadata().is_ok()
            };
            for (ix, file) in files.iter().enumerate() {
                let old_is_gone = file.old_path.as_ref().is_none_or(|old| !exists(old));
                // Without changed lines it is about the mode or the type, which the content does not show
                let is_content = file.kind != ChangeKind::Modified
                    || file.additions.unwrap_or(1) > 0
                    || file.deletions.unwrap_or(1) > 0;
                let equal = match file.kind {
                    ChangeKind::Deleted => !exists(&file.path),
                    ChangeKind::TypeChanged | ChangeKind::Conflicted => false,
                    _ => {
                        let mine = ours.get(file.path.as_str());
                        mine.is_some() && mine == theirs.get(file.path.as_str())
                    }
                };
                if equal && old_is_gone && is_content {
                    same.insert(ix);
                }
            }
        }
        Ok(files
            .into_iter()
            .enumerate()
            .map(|(ix, change)| TaskFile {
                change,
                same_here: same.contains(&ix),
            })
            .collect())
    }

    /// Object IDs of files in a commit. Names git would read differently are left out.
    fn blobs<'a>(&self, commit: &str, paths: &[&'a str]) -> Result<HashMap<&'a str, Oid>> {
        let paths: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|path| !path.contains('\n'))
            .collect();
        let input: String = paths.iter().map(|path| format!("{commit}:{path}\n")).collect();
        let output = self
            .git()
            .args(["cat-file", "--batch-check=%(objectname)"])
            .stdin(input)
            .run()?
            .text();
        Ok(paths
            .into_iter()
            .zip(output.lines())
            .filter(|(_, id)| id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .map(|(path, id)| (path, id.to_owned()))
            .collect())
    }

    /// Object IDs the files on disk would get.
    fn hashes<'a>(&self, paths: &[&'a str]) -> Result<HashMap<&'a str, Oid>> {
        let mut blockers = journal::Blockers::new(self.root());
        let paths: Vec<&str> = paths
            .iter()
            .copied()
            .filter(|path| !path.contains('\n') && !path.starts_with('"'))
            // Behind a link is another file
            .filter(|path| blockers.of(&journal::Raw::from(*path)).is_none())
            .filter(|path| {
                let found = self.root().join(path).symlink_metadata();
                found.is_ok_and(|found| found.is_file() && found.len() <= CAPTURED_BYTES)
            })
            .collect();
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let output = self
            .git()
            .args(["hash-object", "--stdin-paths"])
            .stdin(paths.join("\n") + "\n")
            .run()?
            .text();
        Ok(paths
            .into_iter()
            .zip(output.lines())
            .map(|(path, id)| (path, id.to_owned()))
            .collect())
    }
}

/// When the newest of the changed files was written. Editing leaves no other trace.
fn last_edit(repo: &Repository) -> Option<i64> {
    let output = repo
        .git()
        .args(["ls-files", "-z", "-m", "-o", "--exclude-standard"])
        .output()
        .ok()?;
    journal::nul_split(&output.stdout)
        .take(CAPTURED)
        .filter_map(|path| path.under(repo.root()).symlink_metadata().ok()?.modified().ok())
        .filter_map(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .filter_map(|time| i64::try_from(time.as_secs()).ok())
        .max()
}

/// Drops what was done here before the agent came, or before the person last decided about its work.
fn since_first_agent(mut steps: Steps, notes: &[Note]) -> Steps {
    let decided = notes.iter().rfind(|note| {
        matches!(
            note.body,
            Content::Reply {
                decision: Some(Decision::Accepted | Decision::Declined),
                ..
            }
        )
    });
    let first = steps.steps.iter().position(|step| {
        step.entry.actor == Actor::Agent && decided.is_none_or(|note| step.entry.id > note.id)
    });
    match first {
        Some(first) => {
            steps.steps.drain(..first);
        }
        None => steps.steps.clear(),
    }
    steps
}

/// Compares with what the latest statement was written about.
fn changed_since(place: &Place, content: Option<&Oid>) -> Option<bool> {
    let note = place.statement()?;
    if note.head.as_ref() != Some(&place.head) {
        return Some(true);
    }
    // Uncommitted files went away together with the folder
    place.repo.as_ref()?;
    Some(note.content.as_ref()? != content?)
}
