//! Bringing two branches together, and deleting one afterwards: which branch moves where, before anything moves.

use std::path::PathBuf;

use crate::{
    error::{GitError, Result},
    integrate::MergeMode,
    model::{Oid, RefKind},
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

    pub fn blocker(&self, strategy: Strategy) -> Option<StrategyBlocker> {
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
            Strategy::Rebase if self.dirty => Some(StrategyBlocker::Dirty),
            // Moving forward keeps staged changes; everything else needs the index
            Strategy::Merge if self.own_count == 0 => None,
            Strategy::Merge | Strategy::MergeCommit | Strategy::Squash if self.staged => {
                Some(StrategyBlocker::Staged)
            }
            _ => None,
        }
    }
}

/// What deleting a local branch means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRemoval {
    pub name: String,
    pub head: Oid,
    /// Commits no other branch or tag contains, newest first; at most `MAX_LISTED`.
    pub own: Vec<CommitTitle>,
    pub own_count: usize,
    /// The current branch contains all of it.
    pub merged: bool,
    pub upstream: Option<String>,
    /// The remote branch it tracked is gone. That alone does not mean the work was merged.
    pub upstream_gone: bool,
    /// Another worktree has it checked out, so Git refuses.
    pub worktree: Option<PathBuf>,
    /// Remotes that call a branch of this name their default.
    pub default_of: Vec<String>,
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
        let source_head = self.resolve(source)?;
        let head = self.resolve("HEAD")?;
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
            branch: self.current_branch()?,
            source_head,
            head,
        })
    }

    /// Integrates as planned; fails with `StalePlan` when either branch moved or another one is checked out.
    pub fn integrate(&self, plan: &IntegrationPlan, strategy: Strategy) -> Result<()> {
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
            match now.blocker(strategy) {
                Some(blocker) if plan.blocker(strategy) == Some(blocker) => Err(GitError::invalid(
                    "this way of combining the branches is not possible now",
                )
                .with_hint("Preview it again to see what is in the way.")),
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
            Strategy::Rebase => return self.rebase_checked(source, &recheck),
        };
        self.merge_checked(source, mode, &recheck)
    }

    /// Finds out what would be lost with a branch. Changes nothing.
    pub fn branch_removal(&self, name: &str) -> Result<BranchRemoval> {
        self.check_ref_name("refs/heads/", name)?;
        let info = self
            .refs()?
            .into_iter()
            .find(|info| info.kind == RefKind::LocalBranch && info.name == name)
            .ok_or_else(|| {
                GitError::new(
                    crate::ErrorCode::NotFound,
                    format!("no local branch named {name}"),
                )
                .with_hint("It may have been deleted already. Refresh the list.")
            })?;
        let output = self
            .git()
            .args(["rev-list", &info.target, "--not"])
            // Names cannot contain pattern characters. Remote branches count too: what is published is not lost
            .args([&format!("--exclude={name}"), "--branches"])
            .args(["--remotes", "--tags"])
            .run()?
            .text();
        let own: Vec<String> = output.lines().map(str::to_owned).collect();
        let defaults = self
            .git()
            .args(["for-each-ref", "--format=%(refname)%00%(symref)", "refs/remotes"])
            .run()?
            .text();
        let default_of = defaults
            .lines()
            .filter_map(|line| line.split_once('\0'))
            .filter_map(|(from, to)| {
                let prefix = from.strip_suffix("/HEAD")?;
                let branch = to.strip_prefix(prefix)?.strip_prefix('/')?;
                (branch == name).then(|| prefix.trim_start_matches("refs/remotes/").to_owned())
            })
            .collect();
        Ok(BranchRemoval {
            name: name.to_owned(),
            own: self.titles(&own[..own.len().min(MAX_LISTED)])?,
            own_count: own.len(),
            merged: match self.resolve("HEAD") {
                Ok(head) => self.is_ancestor(&info.target, &head)?,
                Err(_) => false,
            },
            head: info.target,
            upstream: info.upstream,
            upstream_gone: info.upstream_gone,
            worktree: info.worktree,
            default_of,
        })
    }

    /// Deletes the branch if it is still what the preview showed.
    pub fn delete_branch_planned(&self, plan: &BranchRemoval) -> Result<()> {
        let recheck = || {
            if self.branch_removal(&plan.name)? == *plan {
                return Ok(());
            }
            Err(GitError::stale(format!("the branch {}", plan.name)))
        };
        recheck()?;
        self.delete_branch_checked(&plan.name, true, &recheck)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{error::ErrorCode, remote::PushOptions, runner::Cancel, testing::TestRepo};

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

    #[test]
    fn deleting_a_branch_tells_what_is_lost() {
        let repo = diverged();
        let plan = repo.repo.branch_removal("topic").unwrap();
        assert_eq!((plan.own_count, plan.merged), (1, false));
        assert_eq!(plan.own[0].subject, "topic");
        repo.git(&["branch", "copy", "topic"]);
        assert_eq!(repo.repo.branch_removal("topic").unwrap().own_count, 0);
        // What the preview said no longer holds
        assert_eq!(
            repo.repo.delete_branch_planned(&plan).unwrap_err().code,
            ErrorCode::StalePlan
        );
        repo.git(&["branch", "-D", "copy"]);
        repo.repo.delete_branch_planned(&plan).unwrap();
        assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["rev-parse", "topic"]), plan.head);
    }

    #[test]
    fn deleting_a_branch_reports_remotes_and_worktrees() {
        let repo = diverged();
        repo.add_origin();
        repo.git(&["remote", "set-head", "origin", "main"]);
        repo.git(&["push", "-q", "-u", "origin", "topic"]);
        repo.git(&["branch", "x/main", "--no-track", "topic"]);
        assert_eq!(repo.repo.branch_removal("main").unwrap().default_of, ["origin"]);
        let plan = repo.repo.branch_removal("x/main").unwrap();
        assert_eq!((plan.own_count, plan.default_of.len()), (0, 0));
        repo.git(&["branch", "-D", "x/main"]);
        assert_eq!(repo.repo.branch_removal("topic").unwrap().own_count, 0);
        repo.git(&["push", "-q", "origin", ":topic"]);
        let plan = repo.repo.branch_removal("topic").unwrap();
        assert!(plan.upstream_gone && !plan.merged);
        assert_eq!(plan.own_count, 1);
        let worktree = repo.sibling("wt");
        repo.repo.add_worktree(&worktree, "topic", false).unwrap();
        assert!(repo.repo.branch_removal("topic").unwrap().worktree.is_some());
        assert_eq!(
            repo.repo.branch_removal("missing").unwrap_err().code,
            ErrorCode::NotFound
        );
    }
}
