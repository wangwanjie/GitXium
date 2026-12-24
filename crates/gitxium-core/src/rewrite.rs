//! Previewing and carrying out a rewrite of the latest commits. The rebase itself is `Repository::rebase_interactive`;
//! a range that contains merges is rebuilt by `topology` instead.

use std::{collections::HashSet, path::PathBuf};

use crate::{
    error::{GitError, Result},
    integrate::{Combined, RebaseStep, combine},
    integration::RebaseOptions,
    model::Oid,
    repo::Repository,
};

/// More commits than this are not rearranged by hand.
pub const MAX_COMMITS: usize = 300;

/// A commit with the first line of its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitTitle {
    pub id: Oid,
    pub subject: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebaseCommit {
    pub id: Oid,
    /// The complete message without trailing newlines.
    pub message: String,
    pub parents: Vec<Oid>,
    /// Some remote-tracking branch contained it at the last fetch.
    pub published: bool,
    pub signed: bool,
}

impl RebaseCommit {
    pub fn subject(&self) -> &str {
        self.message.lines().next().unwrap_or_default()
    }

    pub fn is_merge(&self) -> bool {
        self.parents.len() > 1
    }
}

/// Why the range cannot be rewritten now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RebaseBlocker {
    /// The base does not belong to the history of the current branch.
    NotAnAncestor,
    /// Nothing comes after the base.
    NoCommits,
    TooManyCommits,
    /// Another merge, rebase or similar operation is unfinished.
    Ongoing,
    /// Tracked files have uncommitted changes.
    Dirty,
    /// This other worktree has the same branch checked out, and its files would not follow.
    OtherWorktree(PathBuf),
}

/// The commits after `base`, as they were when the plan was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RebasePlan {
    /// Stays as it is.
    pub base: CommitTitle,
    pub head: Oid,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Oldest first.
    pub commits: Vec<RebaseCommit>,
    pub blockers: Vec<RebaseBlocker>,
}

impl RebasePlan {
    pub fn published(&self) -> usize {
        self.commits.iter().filter(|commit| commit.published).count()
    }

    /// Merges keep both of their sides, which limits what can be rearranged. See `topology::misplaced`.
    pub fn has_merges(&self) -> bool {
        self.commits.iter().any(RebaseCommit::is_merge)
    }

    /// What still is in the way with these options. A range with merges is rebuilt instead of replayed, which cannot put
    /// changes aside.
    pub fn blockers_with(&self, options: RebaseOptions) -> Vec<&RebaseBlocker> {
        let autostash = options.autostash && !self.has_merges();
        self.blockers
            .iter()
            .filter(|blocker| !(autostash && matches!(blocker, RebaseBlocker::Dirty)))
            .collect()
    }
}

/// The same stretch of history before and after a rebase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewritten {
    /// Oldest first; at most `MAX_COMMITS`, like `after`.
    pub before: Vec<CommitTitle>,
    pub after: Vec<CommitTitle>,
    /// The files did not change.
    pub same_files: bool,
}

impl Repository {
    /// Lists what a rewrite of the commits after `base` works on. Changes nothing.
    pub fn rebase_plan(&self, base: &str) -> Result<RebasePlan> {
        let base = self.resolve(base)?;
        let head = self.resolve("HEAD")?;
        let mut blockers = vec![];
        if self.ongoing_blocks() {
            blockers.push(RebaseBlocker::Ongoing);
        }
        if self.has_tracked_changes()? {
            blockers.push(RebaseBlocker::Dirty);
        }
        let branch = self.current_branch()?;
        if let Some(path) = self.branch_elsewhere(branch.as_deref())? {
            blockers.push(RebaseBlocker::OtherWorktree(path));
        }
        let mut commits = vec![];
        if !self.is_ancestor(&base, &head)? {
            blockers.push(RebaseBlocker::NotAnAncestor);
        } else {
            let range = format!("{base}..{head}");
            let limit = format!("--max-count={}", MAX_COMMITS + 1);
            let unpublished = self
                .git()
                .args(["rev-list", &limit, &range, "--not", "--remotes"])
                .run()?
                .text();
            let unpublished: HashSet<&str> = unpublished.lines().collect();
            let output = self
                .git()
                .args(["log", "--topo-order", "--reverse", "-z", "--no-show-signature"])
                .args(["--encoding=UTF-8", "--format=%H%n%P%n%B", &limit, &range])
                .run()?
                .text();
            for record in output.split('\0') {
                let mut fields = record.splitn(3, '\n');
                let (Some(id), Some(parents), Some(message)) = (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                commits.push(RebaseCommit {
                    id: id.to_owned(),
                    message: message.trim_end().to_owned(),
                    parents: parents.split_whitespace().map(str::to_owned).collect(),
                    published: !unpublished.contains(id),
                    signed: false,
                });
            }
            if commits.is_empty() {
                blockers.push(RebaseBlocker::NoCommits);
            }
            if commits.len() > MAX_COMMITS {
                blockers.push(RebaseBlocker::TooManyCommits);
                // The rest is missing anyway, and an incomplete list must not be taken for the whole
                commits.clear();
            }
            let ids: Vec<Oid> = commits.iter().map(|commit| commit.id.clone()).collect();
            for (commit, raw) in commits.iter_mut().zip(self.raw_commits(&ids)?) {
                commit.signed = raw.is_signed();
            }
        }
        Ok(RebasePlan {
            base: self.title(&base)?,
            head,
            branch,
            commits,
            blockers,
        })
    }

    /// The commits `steps` would lead to, after the same checks as when they are carried out. Changes nothing.
    pub fn rewrite_outcome(&self, plan: &RebasePlan, steps: &[RebaseStep]) -> Result<Vec<Combined>> {
        let steps = if plan.has_merges() {
            // Such a range is changed as a whole or not at all, so everything in the way is known beforehand
            self.rebuild_preview(plan, steps)??;
            steps.to_vec()
        } else {
            self.guard_ignored(&plan.base.id)?;
            self.check_steps(&plan.base.id, steps)?
        };
        combine(&steps, &mut |id| {
            let commit = plan.commits.iter().find(|commit| commit.id == id);
            commit
                .map(|commit| commit.message.clone())
                .ok_or_else(|| GitError::stale("the commits after the base"))
        })
    }

    /// Carries out `steps` if the repository still looks exactly as in `plan`, and fails with `StalePlan` otherwise.
    /// On a conflict the rebase stops and can be continued or aborted.
    pub fn rebase_planned(&self, plan: &RebasePlan, steps: &[RebaseStep]) -> Result<Rewritten> {
        self.rebase_planned_with(plan, steps, RebaseOptions::default())
    }

    /// Merges in the range always keep both sides, whatever `options` say.
    pub fn rebase_planned_with(
        &self,
        plan: &RebasePlan,
        steps: &[RebaseStep],
        options: RebaseOptions,
    ) -> Result<Rewritten> {
        let recheck = || self.recheck_rebase(plan);
        // Refused before anything is recorded
        recheck()?;
        if !plan.blockers_with(options).is_empty() {
            return Err(GitError::invalid("these commits cannot be rewritten now")
                .with_hint("Preview it again to see what is in the way."));
        }
        if plan.has_merges() {
            self.rebuild_planned(plan, steps)?;
        } else {
            self.rebase_interactive_checked(&plan.base.id, steps, options.autostash, &recheck)?;
        }
        self.rewritten(&plan.base.id, &plan.head)
    }

    pub(crate) fn recheck_rebase(&self, plan: &RebasePlan) -> Result<()> {
        if self.rebase_plan(&plan.base.id)? == *plan {
            return Ok(());
        }
        Err(GitError::stale("the branch, its commits or the worktree"))
    }

    /// Compares the commits after `base` up to an old branch position with those up to HEAD.
    pub fn rewritten(&self, base: &str, old_head: &str) -> Result<Rewritten> {
        let head = self.resolve("HEAD")?;
        Ok(Rewritten {
            before: self.titles_between(base, old_head, MAX_COMMITS)?,
            after: self.titles_between(base, &head, MAX_COMMITS)?,
            same_files: self.tree_id(old_head)? == self.tree_id(&head)?,
        })
    }

    pub(crate) fn is_ancestor(&self, ancestor: &str, descendant: &str) -> Result<bool> {
        let output = self
            .git()
            .args(["merge-base", "--is-ancestor", ancestor, descendant])
            .output()?;
        match output.code {
            0 => Ok(true),
            1 => Ok(false),
            _ => Err(GitError::from_output(
                "git merge-base --is-ancestor",
                &String::from_utf8_lossy(&output.stderr),
            )),
        }
    }

    /// Uncommitted changes to files Git knows; untracked files do not count.
    pub(crate) fn has_tracked_changes(&self) -> Result<bool> {
        let output = self
            .git()
            .args(["status", "--porcelain", "-z", "--untracked-files=no"])
            // Rebase does not mind submodules either
            .arg("--ignore-submodules=all")
            .run()?;
        Ok(!output.stdout.is_empty())
    }

    /// Takes a full or shortened commit ID, not a name.
    pub(crate) fn title(&self, commit: &str) -> Result<CommitTitle> {
        self.titles(&[commit.to_owned()])?
            .pop()
            .ok_or_else(|| GitError::invalid(format!("no commit {commit}")))
    }

    /// Full IDs and subjects in the given order. Takes full or shortened commit IDs, not names.
    pub(crate) fn titles(&self, commits: &[String]) -> Result<Vec<CommitTitle>> {
        if commits.is_empty() {
            return Ok(vec![]);
        }
        let output = self
            .git()
            .args(["log", "--no-walk=unsorted", "-z", "--no-show-signature"])
            .args(["--encoding=UTF-8", "--format=%H%n%s", "--stdin"])
            .stdin(commits.join("\n"))
            .run()?
            .text();
        let found: Vec<CommitTitle> = output.split('\0').filter_map(parse_title).collect();
        // Git lists a commit once even when it was named twice
        Ok(commits
            .iter()
            .filter_map(|id| found.iter().find(|title| title.id.starts_with(id.as_str())))
            .cloned()
            .collect())
    }

    /// The newest `limit` commits of `from..to`, oldest first.
    pub(crate) fn titles_between(&self, from: &str, to: &str, limit: usize) -> Result<Vec<CommitTitle>> {
        let output = self
            .git()
            .args(["log", "--topo-order", "--reverse", "-z", "--no-show-signature"])
            .args(["--encoding=UTF-8", "--format=%H%n%s"])
            .args([format!("--max-count={limit}"), format!("{from}..{to}")])
            .run()?
            .text();
        Ok(output.split('\0').filter_map(parse_title).collect())
    }
}

fn parse_title(record: &str) -> Option<CommitTitle> {
    let (id, subject) = record.split_once('\n')?;
    Some(CommitTitle {
        id: id.to_owned(),
        subject: subject.trim_end().to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        conflict::Resolution,
        error::ErrorCode,
        integrate::{RebaseAction, combine},
        testing::TestRepo,
    };

    fn steps(plan: &RebasePlan, actions: &[(usize, RebaseAction, Option<&str>)]) -> Vec<RebaseStep> {
        actions
            .iter()
            .map(|(ix, action, message)| RebaseStep {
                action: *action,
                commit: plan.commits[*ix].id.clone(),
                message: message.map(str::to_owned),
            })
            .collect()
    }

    /// Published `base`, then five attempts at two things.
    fn attempts() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("base", "base", "base");
        repo.add_origin();
        for (path, text, message) in [
            ("login", "1", "login"),
            ("docs", "1", "docs"),
            ("login", "2", "fix login"),
            ("docs", "2", "fix docs"),
            ("login", "3", "fix login again\n\nThe reason."),
        ] {
            repo.commit(path, text, message);
        }
        repo
    }

    #[test]
    fn five_attempts_become_two_commits() {
        let repo = attempts();
        let (tree, old) = (
            repo.git(&["rev-parse", "HEAD^{tree}"]),
            repo.git(&["rev-parse", "HEAD"]),
        );
        let remote = repo.git(&["ls-remote", "origin"]);
        let plan = repo.repo.rebase_plan("HEAD~5").unwrap();
        assert_eq!(plan.blockers, []);
        assert_eq!(plan.published(), 0);
        assert_eq!(plan.branch.as_deref(), Some("main"));
        assert_eq!(plan.base.subject, "base");
        assert_eq!(plan.commits[4].message, "fix login again\n\nThe reason.");
        let steps = steps(
            &plan,
            &[
                (1, RebaseAction::Pick, None),
                (3, RebaseAction::Fixup, None),
                (0, RebaseAction::Pick, None),
                (2, RebaseAction::Fixup, None),
                (4, RebaseAction::Squash, Some("Log in\n\nWith a reason.")),
            ],
        );
        let result = repo.repo.rebase_planned(&plan, &steps).unwrap();
        assert!(result.same_files);
        assert_eq!(result.before.len(), 5);
        let after: Vec<_> = result.after.iter().map(|title| title.subject.as_str()).collect();
        assert_eq!(after, ["docs", "Log in"]);
        assert_eq!(
            repo.git(&["log", "-1", "--format=%B"]).trim(),
            "Log in\n\nWith a reason."
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD^{tree}"]), tree);
        assert_eq!(repo.git(&["ls-remote", "origin"]), remote);
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "main"]), old);
    }

    #[test]
    fn the_preview_matches_the_result() {
        let repo = attempts();
        let plan = repo.repo.rebase_plan("HEAD~5").unwrap();
        let steps = steps(
            &plan,
            &[
                (0, RebaseAction::Reword, Some("Reworded")),
                (2, RebaseAction::Squash, None),
                (3, RebaseAction::Drop, None),
                (4, RebaseAction::Squash, None),
                (1, RebaseAction::Pick, None),
            ],
        );
        let message = |id: &str| {
            let commit = plan.commits.iter().find(|commit| commit.id == id).unwrap();
            commit.message.clone()
        };
        let expected: Vec<String> = combine(&steps, &mut |id| Ok(message(id)))
            .unwrap()
            .into_iter()
            .map(|group| group.message.unwrap_or_else(|| message(&group.commits[0])))
            .collect();
        repo.repo.rebase_planned(&plan, &steps).unwrap();
        let actual: Vec<String> = repo
            .repo
            .rebase_plan("HEAD~2")
            .unwrap()
            .commits
            .into_iter()
            .map(|commit| commit.message)
            .collect();
        assert_eq!(actual, expected);
        assert_eq!(
            actual[0],
            "Reworded\n\nfix login\n\nfix login again\n\nThe reason."
        );
    }

    #[test]
    fn an_outdated_plan_changes_nothing() {
        let repo = attempts();
        let plan = repo.repo.rebase_plan("HEAD~2").unwrap();
        let steps = steps(
            &plan,
            &[(0, RebaseAction::Pick, None), (1, RebaseAction::Fixup, None)],
        );
        let refused = |change: &dyn Fn()| {
            change();
            let head = repo.git(&["rev-parse", "HEAD"]);
            let error = repo.repo.rebase_planned(&plan, &steps).unwrap_err();
            assert_eq!(error.code, ErrorCode::StalePlan);
            assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        };
        refused(&|| repo.write("docs", "edited"));
        repo.git(&["checkout", "-q", "--", "docs"]);
        refused(&|| drop(repo.git(&["switch", "-qc", "elsewhere"])));
        repo.git(&["switch", "-q", "main"]);
        // Somebody pushed: rewriting now would touch published commits
        refused(&|| drop(repo.git(&["push", "-q", "origin", "main"])));
        refused(&|| drop(repo.commit("new", "new", "new")));
        assert_eq!(repo.repo.journal(10).unwrap(), vec![]);
        assert_eq!(repo.repo.rebase_plan("HEAD~3").unwrap().published(), 2);
    }

    #[test]
    fn explains_what_cannot_be_rewritten() {
        let repo = attempts();
        let blockers = |base: &str| repo.repo.rebase_plan(base).unwrap().blockers;
        assert_eq!(blockers("HEAD"), [RebaseBlocker::NoCommits]);
        let before = repo.git(&["rev-parse", "HEAD~3"]);
        repo.git(&["switch", "-qc", "side", "HEAD~2"]);
        let side = repo.commit("side", "side", "side");
        repo.git(&["switch", "-q", "main"]);
        assert_eq!(blockers(&side), [RebaseBlocker::NotAnAncestor]);
        repo.write("login", "dirty");
        assert_eq!(blockers("HEAD~1"), [RebaseBlocker::Dirty]);
        repo.git(&["checkout", "-q", "--", "login"]);
        repo.git(&["merge", "-q", "--no-edit", "side"]);
        // A merge alone is no reason to refuse; see `topology`
        let plan = repo.repo.rebase_plan(&before).unwrap();
        assert_eq!(plan.blockers, []);
        assert!(plan.has_merges());
        // The same branch in another folder, whose files would stay behind
        let other = repo.sibling("other");
        repo.git(&[
            "worktree",
            "add",
            "-q",
            "--force",
            &other.to_string_lossy(),
            "main",
        ]);
        let plan = repo.repo.rebase_plan(&before).unwrap();
        assert!(matches!(plan.blockers[..], [RebaseBlocker::OtherWorktree(_)]));
        let error = repo.repo.rebase_planned(&plan, &[]).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
        repo.git(&["worktree", "remove", &other.to_string_lossy()]);
        // An untracked file is not in the way
        repo.write("untracked", "x");
        assert_eq!(blockers("HEAD"), [RebaseBlocker::NoCommits]);
        assert_eq!(repo.repo.journal(10).unwrap(), vec![]);
    }

    #[test]
    fn a_conflict_survives_reopening_and_can_be_finished_or_aborted() {
        for finish in [true, false] {
            let repo = attempts();
            let old = repo.git(&["rev-parse", "HEAD"]);
            let plan = repo.repo.rebase_plan("HEAD~5").unwrap();
            // The second fix before the first one
            let steps = steps(
                &plan,
                &[
                    (0, RebaseAction::Pick, None),
                    (4, RebaseAction::Fixup, None),
                    (2, RebaseAction::Drop, None),
                    (1, RebaseAction::Pick, None),
                    (3, RebaseAction::Fixup, None),
                ],
            );
            let error = repo.repo.rebase_planned(&plan, &steps).unwrap_err();
            assert_eq!(error.code, ErrorCode::Conflict);
            let again = Repository::open(repo.path()).unwrap();
            assert_eq!(
                again.rebase_plan("HEAD").unwrap().blockers[0],
                RebaseBlocker::Ongoing
            );
            if finish {
                again.resolve_conflict("login", &Resolution::Theirs).unwrap();
                again.continue_ongoing().unwrap();
                let result = again.rewritten(&plan.base.id, &plan.head).unwrap();
                assert!(result.same_files);
                assert_eq!(result.after.len(), 2);
            } else {
                again.abort_ongoing().unwrap();
                assert_eq!(repo.git(&["rev-parse", "main"]), old);
                assert_eq!(repo.git(&["status", "--porcelain"]), "");
            }
        }
    }
}
