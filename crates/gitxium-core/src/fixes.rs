//! Mistakes in local commits, put right in one step: on the wrong branch, under the wrong name, or with a file that
//! should not be there.
//!
//! Each correction is planned first. A plan tells what would happen and what is in the way; carrying it out fails with
//! `StalePlan` once the repository is not as it was. The new commits are made by `rebuild`, and one undo takes back
//! everything.

mod author;
mod file;
mod moving;
mod notice;
mod refusal;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

pub use self::{
    author::{AuthorPlan, AuthorRequest, AuthorScope, AuthoredCommit},
    file::{RemovalPlan, RemovalRequest, UnpushedFile},
    moving::{MovableCommit, MovePlan, MoveRequest, MoveTarget},
    notice::IdentityNotice,
    refusal::{RefusalKind, RefusedFile, names_files, refused_paths},
};
use crate::{
    error::{ErrorCode, GitError, Result},
    model::Oid,
    rebuild::Obstacle,
    repo::Repository,
};

/// Commits that get a new version at most.
pub const MAX_REWRITTEN: usize = crate::rework::MAX_COPIED;

/// Why a correction cannot be made now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FixBlocker {
    /// A merge, rebase or similar operation is unfinished, or files have conflicts.
    Ongoing,
    /// This other worktree has the current branch checked out as well.
    OtherWorktree(PathBuf),
    /// No branch is checked out that the commits could leave.
    Detached,
    /// Some of the commits do not belong to the current branch, or came in with a merge.
    NotIncluded,
    /// Nothing comes before the commits, so the branch could not go back.
    First,
    TooManyCommits,
    /// This many of the commits are on a remote already.
    Published(usize),
    /// Every commit of the branch is on a remote already.
    NothingUnpushed,
    /// All of the commits carry this name and address already.
    NothingToChange,
    /// The commits already are on the branch they are to go to, which is the current one.
    SameBranch,
    /// This worktree has the other branch checked out; its files would not follow.
    TargetElsewhere(PathBuf),
    /// These files have uncommitted changes, or are not known to Git, and would have to be written.
    InTheWay(Vec<String>),
    /// No commit that was not pushed yet touches the file.
    NotInUnpushed,
    /// Nothing at all would be left of the branch.
    NothingLeft,
    Obstacle(Obstacle),
}

impl From<FixBlocker> for GitError {
    fn from(blocker: FixBlocker) -> Self {
        let (code, message, hint) = match blocker {
            FixBlocker::Ongoing => (
                ErrorCode::InvalidArgument,
                "a merge, rebase or similar operation is unfinished".to_owned(),
                "Continue or abort it first.",
            ),
            FixBlocker::OtherWorktree(path) => (
                ErrorCode::InvalidArgument,
                format!("the branch is also checked out in {}", path.display()),
                "Switch that worktree to another branch first.",
            ),
            FixBlocker::Detached => (
                ErrorCode::InvalidArgument,
                "no branch is checked out".into(),
                "Switch to the branch that has the commits.",
            ),
            FixBlocker::NotIncluded => (
                ErrorCode::InvalidArgument,
                "the commits are not in the direct line of the current branch".into(),
                "Switch to their branch, and leave out commits that came in with a merge.",
            ),
            FixBlocker::First => (
                ErrorCode::InvalidArgument,
                "nothing comes before these commits, so the branch cannot go back".into(),
                "Keep at least the first commit, or complete the history of a shallow clone.",
            ),
            FixBlocker::TooManyCommits => (
                ErrorCode::InvalidArgument,
                format!("more than {MAX_REWRITTEN} commits would change"),
                "Choose more recent commits.",
            ),
            FixBlocker::Published(count) => (
                ErrorCode::InvalidArgument,
                format!("{count} of the commits are on a remote already"),
                "Others may have them. Only commits that were not pushed yet can be corrected.",
            ),
            FixBlocker::NothingUnpushed => (
                ErrorCode::NothingToCommit,
                "every commit of this branch is on a remote already".into(),
                "Only commits that were not pushed yet can be corrected.",
            ),
            FixBlocker::NothingToChange => (
                ErrorCode::NothingToCommit,
                "the commits carry this name and address already".into(),
                "Nothing has to be changed.",
            ),
            FixBlocker::SameBranch => (
                ErrorCode::InvalidArgument,
                "the commits are on this branch already".into(),
                "Name another branch.",
            ),
            FixBlocker::TargetElsewhere(path) => (
                ErrorCode::InvalidArgument,
                format!("the other branch is checked out in {}", path.display()),
                "Its files would not follow. Switch that worktree to another branch first.",
            ),
            FixBlocker::InTheWay(files) => (
                ErrorCode::DirtyWorktree,
                format!("uncommitted changes are in the way: {}", files.join(", ")),
                "Commit or stash them first, or switch to the other branch along with the commits.",
            ),
            FixBlocker::NotInUnpushed => (
                ErrorCode::NotFound,
                "no commit that was not pushed yet touches this file".into(),
                "What was pushed cannot be taken back from here. Revoke a secret that was pushed.",
            ),
            FixBlocker::NothingLeft => (
                ErrorCode::InvalidArgument,
                "nothing would be left of the branch".into(),
                "Commit something else first.",
            ),
            FixBlocker::Obstacle(obstacle) => return obstacle.into(),
        };
        Self::new(code, message).with_hint(hint)
    }
}

/// Refuses what the plan already said to be impossible.
fn refuse(blockers: &[FixBlocker]) -> Result<()> {
    blockers
        .first()
        .map_or(Ok(()), |blocker| Err(blocker.clone().into()))
}

impl Repository {
    /// What keeps any commit of the current branch from being replaced.
    fn general_blockers(&self, branch: Option<&str>) -> Result<Vec<FixBlocker>> {
        let mut blockers = vec![];
        if self.ongoing_blocks() || !self.is_bare() && !self.conflicted()?.is_empty() {
            blockers.push(FixBlocker::Ongoing);
        }
        if let Some(path) = self.branch_elsewhere(branch)? {
            blockers.push(FixBlocker::OtherWorktree(path));
        }
        Ok(blockers)
    }

    /// Commits of the current branch that no remote-tracking branch contained at the last fetch, oldest first. One more
    /// than `MAX_REWRITTEN` at most.
    fn unpushed(&self, head: &str) -> Result<Vec<Oid>> {
        let output = self
            .git()
            .args(["rev-list", "--topo-order", "--reverse"])
            // Newest first is what the limit applies to, whatever the order of the list
            .arg(format!("--max-count={}", MAX_REWRITTEN + 1))
            .args([head, "--not", "--remotes"])
            .run()?
            .text();
        Ok(output.lines().map(str::to_owned).collect())
    }
}
