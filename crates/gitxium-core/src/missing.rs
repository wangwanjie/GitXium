//! What one branch has and another one lacks, told apart by content and not only by history: a fix that was copied
//! over is not missing, and one that was merged and taken back again is.

use std::collections::{HashMap, HashSet};

use crate::{
    error::Result, model::Oid, repo::Repository, rewrite::CommitTitle, runner::Cancel,
    taken_back::MAX_COMPARED,
};

/// Commits that are listed, the latest first.
pub const MAX_LISTED: usize = 500;
/// Commits whose changes are compared one by one in order to find a copy that was reverted.
const MAX_PAIRED: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MissingState {
    /// The other branch has nothing like it.
    Missing,
    /// The other branch has the same change under another ID.
    SameChange,
    /// It was in the other branch until this commit there took it out again.
    TakenBack { by: CommitTitle },
    /// Its own branch took it back, so there is nothing to miss.
    Reverted { by: CommitTitle },
    /// It takes back this commit, which is not in the other branch either.
    Reverts { what: CommitTitle },
}

impl MissingState {
    /// Whether the change is not in the other branch but could be.
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing | Self::TakenBack { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingCommit {
    pub title: CommitTitle,
    pub author: String,
    /// Seconds since the Unix epoch, when the change was written.
    pub time: i64,
    pub state: MissingState,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingCommits {
    /// The commits both names stood for.
    pub source: Oid,
    pub target: Oid,
    /// Latest first; those that were taken back over there come last.
    pub commits: Vec<MissingCommit>,
    /// Commits that only the source has, without merges. More than are listed when there are too many.
    pub total: usize,
    /// Merges are not listed: what they bring in is.
    pub merges: usize,
    /// Too many commits to recognize copies, so some may not be missing after all.
    pub uncompared: bool,
    /// Too much history to find all reverts.
    pub incomplete: bool,
}

impl MissingCommits {
    pub fn missing_count(&self) -> usize {
        self.commits
            .iter()
            .filter(|commit| commit.state.is_missing())
            .count()
    }
}

struct Row {
    equal: bool,
    commit: MissingCommit,
}

fn parse(record: &str) -> Option<Row> {
    let mut fields = record.splitn(5, '\n');
    let (mark, id, time, author) = (fields.next()?, fields.next()?, fields.next()?, fields.next()?);
    Some(Row {
        equal: mark == "=",
        commit: MissingCommit {
            title: CommitTitle {
                id: id.to_owned(),
                subject: fields.next().unwrap_or_default().trim_end().to_owned(),
            },
            author: author.to_owned(),
            time: time.parse().unwrap_or(0),
            state: MissingState::Missing,
        },
    })
}

const FORMAT: &str = "--format=%m%n%H%n%at%n%an%n%s";

impl Repository {
    /// The commits of `source` that `target` does not have. Changes nothing.
    pub fn missing_commits(&self, source: &str, target: &str, cancel: &Cancel) -> Result<MissingCommits> {
        let (source, target) = (self.resolve(source)?, self.resolve(target)?);
        let count = |kind: &str| -> Result<usize> {
            let output = self
                .git()
                .cancel(cancel)
                .args(["rev-list", "--count", kind, &format!("{target}..{source}")])
                .run()?;
            Ok(output.line().parse().unwrap_or(0))
        };
        let (total, merges) = (count("--no-merges")?, count("--merges")?);
        let uncompared = self.count_compared(&target, &source)? > MAX_COMPARED;
        let list = |side: &str, limit: usize| -> Result<Vec<Row>> {
            let output = self
                .git()
                .cancel(cancel)
                .args(["log", "-z", "--topo-order", "--no-show-signature", "--no-merges"])
                .args(["--encoding=UTF-8", FORMAT, side])
                .args((!uncompared).then_some("--cherry-mark"))
                .arg(format!("--max-count={limit}"))
                .args([&format!("{target}...{source}"), "--"])
                .run()?
                .text();
            Ok(output.split('\0').filter_map(parse).collect())
        };
        let mut rows = list("--right-only", MAX_LISTED)?;
        let own = self.reverts_between(&target, &source, cancel)?;
        let there = self.reverts_between(&source, &target, cancel)?;

        // A copy over there counts only as long as it was not taken back
        let mut lost = HashMap::new();
        if !there.standing.is_empty() && rows.iter().any(|row| row.equal) {
            let reverted: Vec<Oid> = list("--left-only", MAX_COMPARED)?
                .into_iter()
                .filter(|row| row.equal && there.standing.contains_key(&row.commit.title.id))
                .map(|row| row.commit.title.id)
                .collect();
            let equal = rows.iter().filter(|row| row.equal);
            let equal: Vec<Oid> = equal.map(|row| row.commit.title.id.clone()).collect();
            if !reverted.is_empty() && reverted.len() + equal.len() <= MAX_PAIRED {
                let changes = self.change_ids(reverted.iter().chain(&equal), cancel)?;
                for copy in &reverted {
                    for id in &equal {
                        if changes.contains_key(id) && changes.get(id) == changes.get(copy) {
                            lost.insert(id.clone(), there.standing[copy].by.clone());
                        }
                    }
                }
            }
        }
        let listed: HashMap<Oid, CommitTitle> = rows
            .iter()
            .map(|row| (row.commit.title.id.clone(), row.commit.title.clone()))
            .collect();
        let reverting: HashMap<&Oid, &CommitTitle> = own
            .standing
            .iter()
            .filter_map(|(what, standing)| Some((&standing.by.id, listed.get(what)?)))
            .collect();
        for row in &mut rows {
            let id = &row.commit.title.id;
            row.commit.state = if let Some(standing) = own.standing.get(id) {
                MissingState::Reverted {
                    by: standing.by.clone(),
                }
            } else if let Some(what) = reverting.get(id) {
                MissingState::Reverts {
                    what: (*what).clone(),
                }
            } else if let Some(by) = lost.get(id) {
                MissingState::TakenBack { by: by.clone() }
            } else if row.equal {
                MissingState::SameChange
            } else {
                MissingState::Missing
            };
        }
        let mut commits: Vec<MissingCommit> = rows.into_iter().map(|row| row.commit).collect();
        // Part of both histories, and yet not there
        let search = self.taken_back(&target, &source, false, cancel)?;
        let mut known: HashSet<Oid> = listed.into_keys().collect();
        for found in &search.found {
            let ids: Vec<Oid> = found.commits.iter().map(|title| title.id.clone()).collect();
            for mut commit in self.described(&ids)? {
                if known.insert(commit.title.id.clone()) {
                    commit.state = MissingState::TakenBack {
                        by: found.revert.clone(),
                    };
                    commits.push(commit);
                }
            }
        }
        Ok(MissingCommits {
            source,
            target,
            commits,
            total,
            merges,
            uncompared,
            incomplete: search.incomplete || own.incomplete || there.incomplete,
        })
    }

    fn described(&self, commits: &[Oid]) -> Result<Vec<MissingCommit>> {
        let output = self
            .git()
            .args(["log", "--no-walk=unsorted", "-z", "--no-show-signature"])
            .args(["--encoding=UTF-8", FORMAT, "--stdin"])
            .stdin(commits.join("\n"))
            .run()?
            .text();
        Ok(output
            .split('\0')
            .filter_map(parse)
            .map(|row| row.commit)
            .collect())
    }

    /// The same value for commits that make the same change, wherever they make it.
    fn change_ids<'a>(
        &self,
        commits: impl Iterator<Item = &'a Oid>,
        cancel: &Cancel,
    ) -> Result<HashMap<Oid, String>> {
        let input: String = commits.map(|id| format!("{id}\n")).collect();
        let changes = self
            .git()
            .cancel(cancel)
            .args(["diff-tree", "--stdin", "-r", "-p", "--root"])
            .stdin(input)
            .run()?
            .stdout;
        let output = self
            .git()
            .cancel(cancel)
            .args(["patch-id", "--stable"])
            .stdin(changes)
            .run()?
            .text();
        Ok(output
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(change, commit)| (commit.to_owned(), change.to_owned()))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::ErrorCode, testing::TestRepo};

    fn missing(repo: &TestRepo) -> MissingCommits {
        repo.repo
            .missing_commits("release", "main", &Cancel::new())
            .unwrap()
    }

    fn states(found: &MissingCommits) -> Vec<(&str, &str)> {
        let name = |state: &MissingState| match state {
            MissingState::Missing => "missing",
            MissingState::SameChange => "same",
            MissingState::TakenBack { .. } => "taken back",
            MissingState::Reverted { .. } => "reverted",
            MissingState::Reverts { .. } => "reverts",
        };
        let commits = found.commits.iter();
        commits
            .map(|commit| (commit.title.subject.as_str(), name(&commit.state)))
            .collect()
    }

    /// `release` has fixes; `main` goes on.
    fn released() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("base", "base", "base");
        repo.git(&["switch", "-qc", "release"]);
        repo.commit("one", "1", "fix one");
        repo.commit("two", "2", "fix two");
        repo.commit("oops", "x", "mistake");
        repo.git(&["revert", "--no-edit", "HEAD"]);
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main");
        repo
    }

    #[test]
    fn copies_and_reverted_commits_are_told_from_missing_ones() {
        let repo = released();
        repo.git(&["cherry-pick", "release~3"]);
        let found = missing(&repo);
        assert_eq!(
            states(&found),
            [
                ("Revert \"mistake\"", "reverts"),
                ("mistake", "reverted"),
                ("fix two", "missing"),
                ("fix one", "same"),
            ]
        );
        assert_eq!((found.total, found.merges, found.missing_count()), (4, 0, 1));
        assert!(!found.uncompared && !found.incomplete);
        assert!(found.commits.iter().all(|commit| commit.time > 0));
        assert!(!found.commits[0].author.is_empty());

        // The copy is taken back over there
        repo.git(&["revert", "--no-edit", "HEAD"]);
        let found = missing(&repo);
        assert_eq!(states(&found)[3], ("fix one", "taken back"));
        assert_eq!(found.missing_count(), 2);
        // And brought back again
        repo.git(&["revert", "--no-edit", "HEAD"]);
        assert_eq!(states(&missing(&repo))[3], ("fix one", "same"));
    }

    #[test]
    fn a_merge_that_was_reverted_does_not_count_as_there() {
        let repo = released();
        repo.git(&["merge", "-q", "--no-edit", "release"]);
        let found = missing(&repo);
        assert!(found.commits.is_empty() && found.total == 0);
        repo.git(&["revert", "--no-edit", "-m", "1", "HEAD"]);
        let found = missing(&repo);
        assert!(found.commits.iter().all(|commit| commit.state.is_missing()));
        let names = states(&found);
        assert!(names.contains(&("fix one", "taken back")) && names.contains(&("fix two", "taken back")));
        // The other way around
        let back = repo
            .repo
            .missing_commits("main", "release", &Cancel::new())
            .unwrap();
        assert_eq!((back.merges, back.missing_count()), (1, 2), "{back:?}");
    }

    #[test]
    fn unknown_names_and_a_cancelled_search_fail() {
        let repo = released();
        let ask = |name: &str, cancel: &Cancel| repo.repo.missing_commits(name, "main", cancel);
        assert!(ask("nowhere", &Cancel::new()).is_err());
        assert!(ask("--all", &Cancel::new()).is_err());
        let cancel = Cancel::new();
        cancel.cancel();
        assert_eq!(ask("release", &cancel).unwrap_err().code, ErrorCode::Cancelled);
        // Unrelated histories have everything to offer
        repo.git(&["checkout", "-q", "--orphan", "alone"]);
        repo.commit("alone", "alone", "alone");
        let found = ask("alone", &Cancel::new()).unwrap();
        assert_eq!(found.missing_count(), found.total);
    }
}
