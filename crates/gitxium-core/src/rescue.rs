//! Finding commits that no branch leads to any more, and giving them a branch again.
//!
//! Three places remember such commits: the reflog, the journal and the checkpoints. They are reported apart, because
//! they expire differently and mean different things.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    error::{ErrorCode, GitError, Result},
    journal,
    model::Oid,
    repo::Repository,
    runner::Git,
};

/// The newest lines read from each reflog.
const LINES: usize = 1000;
/// The newest candidates reported per source.
const CANDIDATES: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RescueSource {
    /// Git's own record of where HEAD and the branches have been.
    Reflog,
    /// A snapshot GitXium took around an operation.
    Journal,
    /// A checkpoint the user named.
    Checkpoint,
}

/// A commit that may be worth getting back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RescueCandidate {
    pub source: RescueSource,
    /// The commit; for a checkpoint whose snapshot is gone, that snapshot.
    pub id: Oid,
    /// Empty when the commit no longer exists.
    pub subject: String,
    pub author: String,
    /// When the source recorded it, in Unix seconds.
    pub time: i64,
    /// The branch or `HEAD` it was seen on; the name of a checkpoint.
    pub name: String,
    /// What happened: the reflog message, or the journal action. `None` when the journal only noticed the result.
    pub event: Option<String>,
    /// A branch or tag leads to it, so it is not lost.
    pub reachable: bool,
    /// The commit and its top folder are still stored. `rescue_branch` checks the rest.
    pub exists: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RescueCandidates {
    /// Newest first; a commit is listed at most once per source, except for checkpoints.
    pub candidates: Vec<RescueCandidate>,
    /// Older entries exist that were not examined.
    pub truncated: bool,
}

/// What a list shows about a commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CommitSummary {
    pub id: Oid,
    pub subject: String,
    pub author: String,
    pub time: i64,
}

impl Repository {
    /// Commits the reflog, the journal and the checkpoints remember. Reads only.
    pub fn rescue_candidates(&self) -> Result<RescueCandidates> {
        let (mut candidates, mut truncated) = self.reflog_candidates()?;
        let traces = journal::traces(self)?;
        truncated |= traces.truncated;
        for (source, traces) in [
            (RescueSource::Journal, traces.operations),
            (RescueSource::Checkpoint, traces.checkpoints),
        ] {
            truncated |= traces.len() > CANDIDATES;
            candidates.extend(traces.into_iter().take(CANDIDATES).map(|trace| RescueCandidate {
                source,
                id: trace.id,
                subject: String::new(),
                author: String::new(),
                time: trace.time,
                name: trace.name,
                event: trace.action,
                reachable: false,
                exists: trace.kept,
            }));
        }
        self.examine(&mut candidates)?;
        // Stable, so entries of the same second keep the order of their source
        candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.time));
        Ok(RescueCandidates {
            candidates,
            truncated,
        })
    }

    /// Creates a branch at a commit found by `rescue_candidates`. The current branch and all files stay as they are.
    pub fn rescue_branch(&self, name: &str, id: &str) -> Result<()> {
        self.check_ref_name("refs/heads/", name)?;
        if !id.bytes().all(|byte| byte.is_ascii_hexdigit()) || !matches!(id.len(), 40 | 64) {
            return Err(GitError::invalid(format!("not a full commit ID: {id:?}")));
        }
        self.require_complete(id)?;
        self.mutate("rescue.branch", name, |git| {
            git.args(["branch", "--no-track", "--", name, id]).run()?;
            Ok(())
        })
    }

    /// Fails when a file or an earlier commit is missing: a branch there would only look rescued.
    fn require_complete(&self, id: &str) -> Result<()> {
        let output = local(self.git())
            .args([
                "rev-list",
                "--objects",
                "--quiet",
                "--exclude-promisor-objects",
                id,
            ])
            .args(["--not", "--branches", "--tags", "--remotes"])
            .output()?;
        if output.code == 0 {
            return Ok(());
        }
        Err(GitError::new(
            ErrorCode::NotFound,
            format!(
                "commit {id} is no longer complete: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        )
        .with_hint("Git has already removed part of it. Another entry nearby may still be complete."))
    }

    /// Fills in what the object store knows about the candidates.
    fn examine(&self, candidates: &mut [RescueCandidate]) -> Result<()> {
        let ids: HashSet<&Oid> = candidates
            .iter()
            .filter(|candidate| candidate.exists)
            .map(|candidate| &candidate.id)
            .collect();
        let existing = self.existing(ids.into_iter().cloned().collect())?;
        let summaries = self.summaries(&existing)?;
        let lost = self.unreachable(&existing)?;
        for candidate in candidates {
            candidate.exists = candidate.exists && summaries.contains_key(&candidate.id);
            candidate.reachable = candidate.exists && !lost.contains(&candidate.id);
            if let Some(summary) = summaries.get(&candidate.id) {
                candidate.subject.clone_from(&summary.subject);
                candidate.author.clone_from(&summary.author);
            }
        }
        Ok(())
    }

    /// The commits whose own object and top folder are stored.
    pub(crate) fn existing(&self, ids: Vec<Oid>) -> Result<Vec<Oid>> {
        if ids.is_empty() {
            return Ok(ids);
        }
        let input: String = ids
            .iter()
            .map(|id| format!("{id}^{{commit}}\n{id}^{{tree}}\n"))
            .collect();
        let output = local(self.git())
            .args(["cat-file", "--batch-check=%(objecttype)"])
            .stdin(input)
            .run()?
            .text();
        let answers: Vec<&str> = output.lines().collect();
        Ok(ids
            .into_iter()
            .zip(answers.chunks(2))
            .filter(|(_, answer)| *answer == ["commit", "tree"])
            .map(|(id, _)| id)
            .collect())
    }

    /// Subjects and authors of commits that are known to exist.
    pub(crate) fn summaries(&self, ids: &[Oid]) -> Result<HashMap<Oid, CommitSummary>> {
        if ids.is_empty() {
            // Without any commit, git would describe HEAD
            return Ok(HashMap::new());
        }
        let input: String = ids.iter().map(|id| format!("{id}\n")).collect();
        let output = self
            .git()
            .args(["log", "--no-walk=unsorted", "-z", "--no-show-signature"])
            .args(["--format=%H%x1f%s%x1f%an%x1f%ct", "--stdin"])
            .stdin(input)
            .run()?
            .text();
        Ok(output
            .split('\0')
            .filter_map(|record| {
                let mut fields = record.split('\x1f');
                let id = fields.next().filter(|id| !id.is_empty())?.to_owned();
                let summary = CommitSummary {
                    id: id.clone(),
                    subject: fields.next()?.to_owned(),
                    author: fields.next()?.to_owned(),
                    time: fields.next()?.parse().unwrap_or(0),
                };
                Some((id, summary))
            })
            .collect())
    }

    /// The given commits that no branch or tag leads to.
    fn unreachable(&self, ids: &[Oid]) -> Result<HashSet<Oid>> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let wanted: HashSet<&str> = ids.iter().map(String::as_str).collect();
        let input: String = ids.iter().map(|id| format!("{id}\n")).collect();
        let mut lost = HashSet::new();
        let walked = local(self.git())
            .args([
                "rev-list",
                "--stdin",
                "--not",
                "--branches",
                "--tags",
                "--remotes",
            ])
            .stdin(input)
            .stream(b'\n', |line| {
                let id = String::from_utf8_lossy(line);
                if wanted.contains(id.as_ref()) {
                    lost.insert(id.into_owned());
                }
                true
            });
        if walked.is_ok() {
            return Ok(lost);
        }
        // One candidate with a missing ancestor stops the walk above. Walking from the branches instead is slower but
        // never touches the damaged part
        let mut lost: HashSet<Oid> = ids.iter().cloned().collect();
        self.git()
            .args(["rev-list", "--branches", "--tags", "--remotes"])
            .stream(b'\n', |line| {
                lost.remove(String::from_utf8_lossy(line).as_ref());
                !lost.is_empty()
            })?;
        Ok(lost)
    }

    /// Reflog entries, newest first, one per commit.
    fn reflog_candidates(&self) -> Result<(Vec<RescueCandidate>, bool)> {
        let (mut entries, mut truncated) = if self.common_dir().join("reftable").is_dir() {
            (self.reflog_from_git()?, false)
        } else {
            self.reflog_from_files()?
        };
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.time));
        let mut seen = HashSet::new();
        entries.retain(|entry| seen.insert(entry.id.clone()));
        truncated |= entries.len() > CANDIDATES;
        entries.truncate(CANDIDATES);
        Ok((entries, truncated))
    }

    /// Git leaves out entries whose commit is gone, and stops at damaged ones. The files say what was there.
    fn reflog_from_files(&self) -> Result<(Vec<RescueCandidate>, bool)> {
        let common = self.common_dir();
        let mut logs: Vec<(String, PathBuf)> = vec![("HEAD".into(), common.join("logs").join("HEAD"))];
        // Commits made in another worktree are just as lost once it moves on
        for (worktree, _) in journal::linked_worktrees(self) {
            let path = common.join("worktrees").join(worktree).join("logs").join("HEAD");
            logs.push(("HEAD".into(), path));
        }
        for namespace in ["heads", "remotes"] {
            collect_logs(&common.join("logs").join("refs").join(namespace), "", &mut logs);
        }
        let mut entries = vec![];
        let mut truncated = false;
        for (name, path) in logs {
            let data = match fs::read(&path) {
                Ok(data) => data,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            truncated |= parse_log(&String::from_utf8_lossy(&data), &name, &mut entries);
        }
        Ok((entries, truncated))
    }

    fn reflog_from_git(&self) -> Result<Vec<RescueCandidate>> {
        let output = self
            .git()
            .args(["log", "-g", "--all", "-z", "--no-show-signature", "--date=unix"])
            .arg(format!("--max-count={}", LINES * 10))
            .args(["--format=%H%x1f%gD%x1f%gs", "--"])
            .run()?
            .text();
        Ok(output
            .split('\0')
            .filter_map(|record| {
                let mut fields = record.split('\x1f');
                let (id, selector, message) = (fields.next()?, fields.next()?, fields.next()?);
                let (name, time) = selector.strip_suffix('}')?.rsplit_once("@{")?;
                let name = ["refs/heads/", "refs/remotes/"]
                    .iter()
                    .find_map(|prefix| name.strip_prefix(prefix))
                    .or_else(|| name.ends_with("HEAD").then_some("HEAD"))?;
                Some(reflog_entry(id, name, time.parse().ok()?, message))
            })
            .collect())
    }
}

/// Reads must not download anything: in a partial clone, a missing object would otherwise be fetched.
fn local(git: Git) -> Git {
    git.env("GIT_NO_LAZY_FETCH", "1")
}

fn reflog_entry(id: &str, name: &str, time: i64, message: &str) -> RescueCandidate {
    RescueCandidate {
        source: RescueSource::Reflog,
        id: id.to_owned(),
        subject: String::new(),
        author: String::new(),
        time,
        name: name.to_owned(),
        event: Some(message.to_owned()).filter(|message| !message.is_empty()),
        reachable: false,
        exists: true,
    }
}

fn collect_logs(dir: &Path, prefix: &str, logs: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => collect_logs(&entry.path(), &format!("{name}/"), logs),
            Ok(_) => logs.push((name, entry.path())),
            Err(_) => {}
        }
    }
}

/// Lines look like `<old> <new> <name> <<mail>> <time> <zone>\t<message>`, newest last.
/// Returns whether older lines were left out.
fn parse_log(text: &str, name: &str, entries: &mut Vec<RescueCandidate>) -> bool {
    let is_commit = |id: &str| id.bytes().any(|byte| byte != b'0') && matches!(id.len(), 40 | 64);
    let mut oldest = None;
    let mut lines = text.lines().rev();
    for line in lines.by_ref().take(LINES) {
        let (head, message) = line.split_once('\t').unwrap_or((line, ""));
        let mut fields = head.split(' ');
        let (Some(old), Some(new)) = (fields.next(), fields.next()) else {
            continue;
        };
        let Some(time) = fields.rev().nth(1).and_then(|time| time.parse().ok()) else {
            continue;
        };
        if is_commit(new) {
            entries.push(reflog_entry(new, name, time, message));
        }
        oldest = Some((old, time));
    }
    // Every other commit is also the new value of the line before
    if let Some((old, time)) = oldest.filter(|(old, _)| is_commit(old)) {
        entries.push(reflog_entry(old, name, time, ""));
    }
    lines.next().is_some()
}

#[cfg(test)]
mod tests;
