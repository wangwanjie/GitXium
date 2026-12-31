//! Bringing two branches together: which branch moves where, before anything moves.

use crate::{
    error::{ErrorCode, GitError, Result},
    integrate::MergeMode,
    model::Oid,
    repo::Repository,
    rewrite::CommitTitle,
};

/// Commits listed in a preview; the counts are always complete.
pub const MAX_LISTED: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// Only moves the current branch forward; refused when it has commits of its own.
    FastForward,
    /// Moves forward when possible and creates a merge commit otherwise.
    Merge,
    /// Always creates a merge commit.
    MergeCommit,
    /// Stages the combined changes and leaves the commit to the user.
    Squash,
    /// Puts the current branch's own commits on top of the other branch.
    Rebase,
}

impl Strategy {
    pub const ALL: [Self; 5] = [
        Self::FastForward,
        Self::Merge,
        Self::MergeCommit,
        Self::Squash,
        Self::Rebase,
    ];
}

/// How a rebase deals with what it would otherwise refuse or flatten.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebaseOptions {
    /// Puts uncommitted changes aside and brings them back at the end. What was staged is not staged any more then.
    pub autostash: bool,
    /// Makes merges again instead of putting all commits in one line.
    pub keep_merges: bool,
}

/// Why a strategy is not available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrategyBlocker {
    /// Another operation is unfinished.
    Ongoing,
    /// The current branch already contains everything.
    UpToDate,
    /// The histories have nothing in common.
    Unrelated,
    /// Both sides have commits, so moving forward is not enough.
    Diverged,
    /// Uncommitted changes to tracked files.
    Dirty,
    /// Something is staged.
    Staged,
}

/// How the current branch relates to another one. Only the current branch ever moves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationPlan {
    /// The other branch or commit as given. A full name such as `refs/heads/topic` cannot be mistaken for a tag.
    pub source: String,
    pub source_head: Oid,
    /// The branch that moves; `None` when HEAD is detached.
    pub branch: Option<String>,
    pub head: Oid,
    /// Commits only the other branch has, oldest first; at most `MAX_LISTED`.
    pub incoming: Vec<CommitTitle>,
    pub incoming_count: usize,
    /// Commits only the current branch has.
    pub own_count: usize,
    /// How many of them a remote-tracking branch contained at the last fetch.
    pub own_published: usize,
    /// How many of them are merges, which a rebase flattens.
    pub own_merges: usize,
    pub unrelated: bool,
    pub ongoing: bool,
    pub dirty: bool,
    pub staged: bool,
}

impl IntegrationPlan {
    /// The other branch as people call it.
    pub fn source_name(&self) -> &str {
        short_ref(&self.source)
    }

    /// Whether the rewritten branch can only be uploaded by replacing the one on the remote.
    pub fn needs_force(&self, strategy: Strategy) -> bool {
        strategy == Strategy::Rebase && self.own_published > 0
    }

    pub fn blocker(&self, strategy: Strategy) -> Option<StrategyBlocker> {
        self.blocker_with(strategy, RebaseOptions::default())
    }

    pub fn blocker_with(&self, strategy: Strategy, options: RebaseOptions) -> Option<StrategyBlocker> {
        if self.ongoing {
            return Some(StrategyBlocker::Ongoing);
        }
        if self.incoming_count == 0 {
            return Some(StrategyBlocker::UpToDate);
        }
        if self.unrelated {
            return Some(StrategyBlocker::Unrelated);
        }
        match strategy {
            Strategy::FastForward if self.own_count > 0 => Some(StrategyBlocker::Diverged),
            Strategy::Rebase if self.dirty && !options.autostash => Some(StrategyBlocker::Dirty),
            // Moving forward keeps staged changes; everything else needs the index
            Strategy::Merge if self.own_count == 0 => None,
            Strategy::Merge | Strategy::MergeCommit | Strategy::Squash if self.staged => {
                Some(StrategyBlocker::Staged)
            }
            _ => None,
        }
    }
}

/// Removes the part of a full reference name that only tells its kind.
pub(crate) fn short_ref(name: &str) -> &str {
    ["refs/heads/", "refs/remotes/", "refs/tags/"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
}

impl Repository {
    /// Compares the current branch with another one. Changes nothing.
    pub fn integration_plan(&self, source: &str) -> Result<IntegrationPlan> {
        let (source_head, head) = (self.resolve(source)?, self.resolve("HEAD")?);
        self.relate(source, source_head, self.current_branch()?, head)
    }

    /// Like `integration_plan` with the sides swapped: how another local branch relates to the current one, which stays
    /// where it is. Only meant for a rebase with `switch_and_rebase`. Changes nothing.
    pub fn switch_rebase_plan(&self, branch: &str) -> Result<IntegrationPlan> {
        self.check_ref_name("refs/heads/", branch)?;
        let Some(current) = self.current_branch()? else {
            return Err(GitError::invalid("no branch is checked out")
                .with_hint("Check out the branch that the other one should be based on."));
        };
        if current == branch {
            return Err(GitError::invalid(format!("{branch} is already checked out"))
                .with_hint("Choose another branch to put on top of it."));
        }
        let head = self.resolve(&format!("refs/heads/{branch}"))?;
        let source_head = self.resolve("HEAD")?;
        self.relate(
            &format!("refs/heads/{current}"),
            source_head,
            Some(branch.to_owned()),
            head,
        )
    }

    fn relate(
        &self,
        source: &str,
        source_head: Oid,
        branch: Option<String>,
        head: Oid,
    ) -> Result<IntegrationPlan> {
        let count = |args: &[&str]| -> Result<usize> {
            let output = self.git().args(["rev-list", "--count"]).args(args).run()?;
            output
                .line()
                .parse()
                .map_err(|_| GitError::invalid("unexpected rev-list output"))
        };
        let incoming = format!("{head}..{source_head}");
        let own = format!("{source_head}..{head}");
        let own_count = count(&[&own])?;
        let index = self
            .git()
            .args(["diff-index", "--cached", "--quiet", "HEAD", "--"])
            .output()?;
        Ok(IntegrationPlan {
            source: source.to_owned(),
            incoming: self.titles_between(&head, &source_head, MAX_LISTED)?,
            incoming_count: count(&[&incoming])?,
            own_count,
            own_published: own_count - count(&[&own, "--not", "--remotes"])?,
            own_merges: count(&["--merges", &own])?,
            unrelated: self
                .git()
                .args(["merge-base", &head, &source_head])
                .output()?
                .code
                != 0,
            ongoing: self.ongoing_blocks(),
            dirty: self.has_tracked_changes()?,
            staged: index.code != 0,
            branch,
            source_head,
            head,
        })
    }

    /// Checks out the branch of a plan from `switch_rebase_plan` and puts its own commits on top of the branch that was
    /// checked out until then. One undo takes back both steps.
    pub fn switch_and_rebase(&self, plan: &IntegrationPlan, keep_merges: bool) -> Result<()> {
        self.require_worktree()?;
        let options = RebaseOptions {
            autostash: false,
            keep_merges,
        };
        let branch = plan
            .branch
            .as_deref()
            .ok_or_else(|| GitError::invalid("no branch to rebase"))?;
        let recheck = || {
            let now = self.switch_rebase_plan(branch)?;
            if (&now.source, &now.head, &now.source_head) != (&plan.source, &plan.head, &plan.source_head)
                || now.own_published != plan.own_published
            {
                return Err(GitError::stale("one of the two branches"));
            }
            if now.blocker_with(Strategy::Rebase, options).is_some() {
                return Err(GitError::invalid("the branch cannot be rebased now")
                    .with_hint("Preview it again to see what is in the way."));
            }
            // Git would only notice at the commit that brings the file, and stop in the middle
            if let Some(path) = self.inspect_switch(branch)?.files.first() {
                return Err(GitError::new(
                    ErrorCode::DirtyWorktree,
                    format!("{path} is in the way of a file of {branch}"),
                )
                .with_hint("Commit it, stash it or move it away first."));
            }
            Ok(())
        };
        // Refused before anything is recorded
        recheck()?;
        self.guard_ignored(&plan.head)?;
        self.guard_replayed(&plan.source_head, &plan.head)?;
        self.mutate("switch.rebase", branch, |git| {
            recheck()?;
            git.env("GIT_EDITOR", ":")
                .env("GIT_SEQUENCE_EDITOR", ":")
                .arg("rebase")
                .args(keep_merges.then_some("--rebase-merges"))
                .args([&plan.source, branch])
                .run()?;
            Ok(())
        })
    }

    /// Integrates as planned; fails with `StalePlan` when either branch moved or another one is checked out.
    pub fn integrate(&self, plan: &IntegrationPlan, strategy: Strategy) -> Result<()> {
        self.integrate_with(plan, strategy, RebaseOptions::default())
    }

    /// `options` only matter for a rebase.
    pub fn integrate_with(
        &self,
        plan: &IntegrationPlan,
        strategy: Strategy,
        options: RebaseOptions,
    ) -> Result<()> {
        self.integrate_restoring(plan, strategy, options, &[])
    }

    /// First takes back `reverts`, which removed something the other side still counts as included; see `taken_back`.
    /// Everything is one step in the journal.
    pub fn integrate_restoring(
        &self,
        plan: &IntegrationPlan,
        strategy: Strategy,
        options: RebaseOptions,
        reverts: &[Oid],
    ) -> Result<()> {
        // Git writes the name it is given into the merge message, so the short one is better unless it means a tag
        let means_source = |name: &str| self.resolve(name).is_ok_and(|id| id == plan.source_head);
        let source = Some(plan.source_name())
            .filter(|name| means_source(name))
            .unwrap_or(&plan.source);
        let recheck = || {
            let now = self.integration_plan(&plan.source)?;
            if !means_source(source) {
                return Err(GitError::stale("one of the two branches"));
            }
            if (&now.branch, &now.head, &now.source_head) != (&plan.branch, &plan.head, &plan.source_head)
                || now.own_published != plan.own_published
            {
                return Err(GitError::stale("one of the two branches"));
            }
            match now.blocker_with(strategy, options) {
                Some(blocker) if plan.blocker_with(strategy, options) == Some(blocker) => Err(
                    GitError::invalid("this way of combining the branches is not possible now")
                        .with_hint("Preview it again to see what is in the way."),
                ),
                Some(_) => Err(GitError::stale("the worktree")),
                None => Ok(()),
            }
        };
        // Refused before anything is recorded
        recheck()?;
        let mode = match strategy {
            Strategy::FastForward => MergeMode::FastForwardOnly,
            Strategy::Merge => MergeMode::Auto,
            Strategy::MergeCommit => MergeMode::NoFastForward,
            Strategy::Squash => MergeMode::Squash,
            Strategy::Rebase if reverts.is_empty() => return self.rebase_checked(source, options, &recheck),
            Strategy::Rebase => return self.restore_and_rebase(reverts, source, options, &recheck),
        };
        if reverts.is_empty() {
            self.merge_checked(source, mode, &recheck)
        } else {
            self.restore_and_merge(reverts, source, mode, &recheck)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{prediction::Prediction, remote::PushOptions, runner::Cancel, testing::TestRepo};

    /// `main` and `topic` each have one commit of their own.
    fn diverged() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit("a", "a", "one");
        repo.git(&["switch", "-qc", "topic"]);
        repo.commit("t", "t", "topic");
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main");
        repo
    }

    /// `topic` is like in `diverged`, but had the ignored file `env` for the time of one commit. It is on disk as well.
    fn with_a_passing_file() -> TestRepo {
        let repo = TestRepo::new();
        repo.commit(".gitignore", "env\n", "one");
        repo.git(&["switch", "-qc", "topic"]);
        repo.write("env", "committed");
        repo.git(&["add", "-f", "env"]);
        repo.git(&["commit", "-qm", "by mistake"]);
        repo.git(&["rm", "-q", "--cached", "env"]);
        repo.git(&["commit", "-qm", "taken out"]);
        repo.git(&["switch", "-q", "main"]);
        repo.commit("m", "m", "main");
        repo.write("env", "secret");
        repo
    }

    #[test]
    fn a_rebase_does_not_run_over_an_ignored_file_on_its_way() {
        let refused = |repo: &TestRepo, result: Result<()>| {
            let error = result.unwrap_err();
            assert_eq!(error.code, ErrorCode::DirtyWorktree, "{error:?}");
            assert!(error.message.contains("env"), "{error:?}");
            assert_eq!(repo.read("env"), "secret");
            assert!(repo.repo.status().unwrap().ongoing.is_none());
        };
        let repo = with_a_passing_file();
        let plan = repo.repo.switch_rebase_plan("topic").unwrap();
        refused(&repo, repo.repo.switch_and_rebase(&plan, false));
        repo.git(&["switch", "-q", "topic"]);
        refused(&repo, repo.repo.rebase("main"));
        // Nothing is lost when it is not there
        std::fs::remove_file(repo.path().join("env")).unwrap();
        repo.repo.rebase("main").unwrap();
    }

    #[test]
    fn every_strategy_moves_only_the_current_branch() {
        let parents = |repo: &TestRepo| repo.git(&["log", "-1", "--format=%P"]).split(' ').count();
        for strategy in Strategy::ALL {
            let repo = diverged();
            let topic = repo.git(&["rev-parse", "topic"]);
            let plan = repo.repo.integration_plan("topic").unwrap();
            assert_eq!((plan.incoming_count, plan.own_count), (1, 1));
            assert_eq!(plan.incoming[0].subject, "topic");
            let result = repo.repo.integrate(&plan, strategy);
            assert_eq!(repo.git(&["rev-parse", "topic"]), topic, "{strategy:?}");
            match strategy {
                Strategy::FastForward => {
                    assert_eq!(plan.blocker(strategy), Some(StrategyBlocker::Diverged));
                    assert_eq!(result.unwrap_err().code, ErrorCode::InvalidArgument);
                    assert_eq!(repo.repo.journal(1).unwrap(), vec![]);
                }
                Strategy::Merge | Strategy::MergeCommit => {
                    result.unwrap();
                    assert_eq!(parents(&repo), 2);
                    // The branch is named, not its commit ID
                    assert!(repo.git(&["log", "-1", "--format=%s"]).contains("'topic'"));
                }
                Strategy::Squash => {
                    result.unwrap();
                    assert_eq!(repo.git(&["rev-parse", "HEAD"]), plan.head);
                    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "t");
                }
                Strategy::Rebase => {
                    result.unwrap();
                    assert_eq!(repo.git(&["log", "--format=%s"]), "main\ntopic\none");
                }
            }
        }
        let repo = diverged();
        repo.git(&["reset", "-q", "--hard", "HEAD~"]);
        let plan = repo.repo.integration_plan("topic").unwrap();
        repo.repo.integrate(&plan, Strategy::FastForward).unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), plan.source_head);
        let plan = repo.repo.integration_plan("topic").unwrap();
        for strategy in Strategy::ALL {
            assert_eq!(plan.blocker(strategy), Some(StrategyBlocker::UpToDate));
        }
    }

    #[test]
    fn another_branch_is_checked_out_and_rebased_in_one_step() {
        let repo = diverged();
        // Git would take the tag for the branch
        repo.git(&["tag", "topic", "main"]);
        repo.write("untracked", "mine");
        let (main, topic) = (
            repo.git(&["rev-parse", "refs/heads/main"]),
            repo.git(&["rev-parse", "refs/heads/topic"]),
        );
        let plan = repo.repo.switch_rebase_plan("topic").unwrap();
        assert_eq!(
            (plan.source_name(), plan.branch.as_deref()),
            ("main", Some("topic"))
        );
        assert_eq!((plan.incoming_count, plan.own_count), (1, 1));
        assert_eq!(
            repo.repo
                .predict(&plan, Strategy::Rebase, false, &Cancel::new())
                .unwrap(),
            Prediction::Clean
        );
        repo.repo.switch_and_rebase(&plan, false).unwrap();
        assert_eq!(repo.git(&["branch", "--show-current"]), "topic");
        assert_eq!(repo.git(&["log", "--format=%s", "HEAD"]), "topic\nmain\none");
        assert_eq!(repo.git(&["rev-parse", "refs/heads/main"]), main);
        assert_eq!(repo.repo.journal(1).unwrap()[0].action, "switch.rebase");
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["branch", "--show-current"]), "main");
        assert_eq!(repo.git(&["rev-parse", "refs/heads/topic"]), topic);
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), main);
        assert_eq!(repo.read("untracked"), "mine");
    }

    #[test]
    fn a_conflict_while_rebasing_another_branch_can_be_taken_back() {
        let repo = diverged();
        repo.commit("t", "ours", "main too");
        let (main, topic) = (
            repo.git(&["rev-parse", "main"]),
            repo.git(&["rev-parse", "topic"]),
        );
        let plan = repo.repo.switch_rebase_plan("topic").unwrap();
        let error = repo.repo.switch_and_rebase(&plan, false).unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        repo.repo.abort_ongoing().unwrap();
        assert_eq!(repo.git(&["rev-parse", "topic"]), topic);
        // The abort is a step of its own
        repo.repo.undo().unwrap();
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["branch", "--show-current"]), "main");
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), main);
        assert_eq!(repo.git(&["rev-parse", "topic"]), topic);
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn rebasing_another_branch_is_refused_before_anything_changes() {
        let repo = diverged();
        let refused = |plan: &IntegrationPlan, code: ErrorCode| {
            let error = repo.repo.switch_and_rebase(plan, false).unwrap_err();
            assert_eq!(error.code, code, "{error:?}");
            assert_eq!(repo.git(&["branch", "--show-current"]), "main");
            assert_eq!(repo.repo.journal(1).unwrap(), vec![]);
        };
        let plan = repo.repo.switch_rebase_plan("topic").unwrap();
        // A new file where the branch has one of its own
        repo.write("t", "mine");
        refused(&plan, ErrorCode::DirtyWorktree);
        std::fs::remove_file(repo.path().join("t")).unwrap();
        repo.write("a", "edited");
        refused(&plan, ErrorCode::InvalidArgument);
        repo.git(&["checkout", "-q", "--", "a"]);
        repo.commit("m", "more", "moved on");
        refused(&plan, ErrorCode::StalePlan);
        for name in ["main", "missing", "--all"] {
            assert!(repo.repo.switch_rebase_plan(name).is_err(), "{name}");
        }
        repo.git(&["switch", "-q", "--detach"]);
        assert!(repo.repo.switch_rebase_plan("topic").is_err());
    }

    #[test]
    fn a_rebase_puts_changes_aside_and_brings_them_back() {
        let options = RebaseOptions {
            autostash: true,
            keep_merges: false,
        };
        let repo = diverged();
        repo.write("a", "edited");
        repo.write("untracked", "mine");
        let plan = repo.repo.integration_plan("topic").unwrap();
        assert_eq!(plan.blocker(Strategy::Rebase), Some(StrategyBlocker::Dirty));
        let head = plan.head.clone();
        repo.repo
            .integrate_with(&plan, Strategy::Rebase, options)
            .unwrap();
        assert_eq!(repo.git(&["log", "--format=%s"]), "main\ntopic\none");
        assert_eq!(repo.read("a"), "edited");
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(repo.git(&["status", "--porcelain"]), " M a\n?? untracked");
        assert_eq!(repo.repo.latest_stash().unwrap(), None);
    }

    #[test]
    fn changes_put_aside_survive_a_conflict_and_an_abort() {
        let repo = diverged();
        repo.git(&["switch", "-q", "topic"]);
        repo.commit("m", "theirs", "topic too");
        repo.git(&["switch", "-q", "main"]);
        repo.write("a", "edited");
        let options = RebaseOptions {
            autostash: true,
            keep_merges: false,
        };
        let plan = repo.repo.integration_plan("topic").unwrap();
        let error = repo
            .repo
            .integrate_with(&plan, Strategy::Rebase, options)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Conflict);
        assert_eq!(repo.read("a"), "a");
        repo.repo.abort_ongoing().unwrap();
        assert_eq!(repo.read("a"), "edited");
        // Back in the middle, and from there all the way to the start
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("a"), "a");
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("a"), "edited");
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), plan.head);
    }

    #[test]
    fn a_rebase_can_keep_merges() {
        let repo = diverged();
        repo.git(&["switch", "-qc", "side", "HEAD~"]);
        repo.commit("s", "s", "side");
        repo.git(&["switch", "-q", "main"]);
        repo.git(&["merge", "-q", "--no-edit", "side"]);
        let plan = repo.repo.integration_plan("topic").unwrap();
        assert_eq!(plan.own_merges, 1);
        for (keep_merges, merges) in [(true, "1"), (false, "0")] {
            let options = RebaseOptions {
                autostash: false,
                keep_merges,
            };
            let plan = repo.repo.integration_plan("topic").unwrap();
            repo.repo
                .integrate_with(&plan, Strategy::Rebase, options)
                .unwrap();
            assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), merges);
            assert_eq!(repo.git(&["ls-files"]), "a\nm\ns\nt");
            repo.repo.undo().unwrap();
        }
    }

    #[test]
    fn a_tag_of_the_same_name_is_not_taken_for_the_branch() {
        for strategy in [Strategy::Merge, Strategy::Rebase] {
            let repo = diverged();
            let plan = repo.repo.integration_plan("refs/heads/topic").unwrap();
            repo.repo.integrate(&plan, Strategy::MergeCommit).unwrap();
            assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Merge branch 'topic'");

            let repo = diverged();
            repo.git(&["tag", "topic", "main"]);
            let plan = repo.repo.integration_plan("refs/heads/topic").unwrap();
            assert_eq!(plan.source_name(), "topic");
            assert_eq!(plan.source_head, repo.git(&["rev-parse", "refs/heads/topic"]));
            repo.repo.integrate(&plan, strategy).unwrap();
            repo.git(&["cat-file", "-e", "HEAD:t"]);
            assert_eq!(repo.repo.journal(1).unwrap()[0].target, "topic");
        }
    }

    #[test]
    fn a_moved_branch_or_new_changes_need_another_look() {
        let repo = diverged();
        let code = |plan: &IntegrationPlan, strategy| repo.repo.integrate(plan, strategy).unwrap_err().code;
        let plan = repo.repo.integration_plan("topic").unwrap();
        repo.write("a", "dirty");
        assert_eq!(code(&plan, Strategy::Rebase), ErrorCode::StalePlan);
        repo.git(&["add", "a"]);
        assert_eq!(code(&plan, Strategy::Merge), ErrorCode::StalePlan);
        let dirty = repo.repo.integration_plan("topic").unwrap();
        assert_eq!(dirty.blocker(Strategy::Rebase), Some(StrategyBlocker::Dirty));
        assert_eq!(dirty.blocker(Strategy::Merge), Some(StrategyBlocker::Staged));
        repo.git(&["reset", "-q", "--hard"]);
        repo.git(&["update-ref", "refs/heads/topic", "main~"]);
        assert_eq!(code(&plan, Strategy::Merge), ErrorCode::StalePlan);
        repo.git(&["update-ref", "refs/heads/topic", &plan.source_head]);
        repo.git(&["switch", "-qc", "other"]);
        assert_eq!(code(&plan, Strategy::Merge), ErrorCode::StalePlan);
        assert_eq!(repo.repo.journal(1).unwrap(), vec![]);
    }

    #[test]
    fn retrying_after_a_failed_push_merges_only_once() {
        let repo = diverged();
        let origin = repo.add_origin();
        let remote = repo.git(&["ls-remote", "origin", "refs/heads/main"]);
        let push = || {
            repo.repo
                .push(&PushOptions::default(), &Cancel::new(), &mut |_| {})
        };
        let plan = repo.repo.integration_plan("topic").unwrap();
        repo.repo.integrate(&plan, Strategy::Merge).unwrap();
        let merged = repo.git(&["rev-parse", "HEAD"]);
        // The remote cannot be reached
        let gone = repo.sibling("offline.git");
        std::fs::rename(&origin, &gone).unwrap();
        assert!(push().is_err());
        // The same request again, and a fresh look: both leave the finished merge alone
        let error = repo.repo.integrate(&plan, Strategy::Merge).unwrap_err();
        assert_eq!(error.code, ErrorCode::StalePlan);
        let again = repo.repo.integration_plan("topic").unwrap();
        assert_eq!(again.blocker(Strategy::Merge), Some(StrategyBlocker::UpToDate));
        std::fs::rename(&gone, &origin).unwrap();
        assert_eq!(repo.git(&["ls-remote", "origin", "refs/heads/main"]), remote);
        push().unwrap();
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), merged);
        assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
        assert!(
            repo.git(&["ls-remote", "origin", "refs/heads/main"])
                .starts_with(&merged)
        );
    }
}
