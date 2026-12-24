//! Bringing in branches and single commits: what the plans of core say, in the form of a preview.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    integration::{IntegrationPlan, Strategy, StrategyBlocker},
    model::{DiffSource, FileChange},
    rewrite::CommitTitle,
    sequence::{ReplayAction, ReplayNote, ReplayPlan},
};

use crate::{
    ops::{Operation, Preview, PreviewCommit},
    output::short,
};

/// Reading the files of more commits than this takes too long for a preview.
const FILES_OF: usize = 20;

pub fn listed(titles: impl IntoIterator<Item = CommitTitle>) -> Vec<PreviewCommit> {
    let commits = titles.into_iter().map(|title| PreviewCommit {
        id: title.id,
        subject: title.subject,
    });
    commits.collect()
}

/// Copies or reverts exactly these commits, in the order that fits.
pub fn replay(
    repo: &Repository,
    action: ReplayAction,
    commits: &[String],
    mainline: Option<usize>,
) -> Result<Operation> {
    for commit in commits {
        gitxium_core::repo::check_revision(commit)?;
    }
    let plan = repo.replay_plan(action, commits)?;
    if plan.ongoing {
        return Err(
            GitError::invalid("another merge, rebase or similar operation is unfinished")
                .with_hint("Continue or abort it first."),
        );
    }
    if plan.staged {
        return Err(GitError::new(
            ErrorCode::DirtyWorktree,
            "something is staged, and git needs the index for this",
        )
        .with_hint("Commit, unstage or stash it first."));
    }
    for commit in &plan.commits {
        let id = short(&commit.title.id);
        if let Some(file) = commit.in_the_way.first() {
            return Err(GitError::new(
                ErrorCode::DirtyWorktree,
                format!("{id} changes {file}, which has uncommitted changes"),
            )
            .with_hint("Commit or stash them first."));
        }
        // Git would stop at these with nothing to commit
        let reason = match commit.note {
            Some(ReplayNote::AlreadyIncluded) => "is part of the current branch already",
            Some(ReplayNote::Empty) => "changes no files",
            _ => {
                if commit.merge_parents.is_empty() {
                    continue;
                }
                if plan.commits.len() > 1 {
                    "is a merge and has to be taken alone"
                } else if !mainline.is_some_and(|parent| (1..=commit.merge_parents.len()).contains(&parent)) {
                    "is a merge; name the parent to compare it with as `mainline`, counted from 1"
                } else {
                    continue;
                }
            }
        };
        return Err(
            GitError::invalid(format!("{id} {reason}")).with_hint("Nothing was changed. Adjust the list.")
        );
    }
    Ok(Operation::Replay {
        plan: Box::new(plan),
        mainline,
    })
}

pub fn preview_replay(repo: &Repository, plan: &ReplayPlan, preview: &mut Preview) -> Result<()> {
    let verb = match plan.action {
        ReplayAction::CherryPick => "copy",
        ReplayAction::Revert => "revert",
    };
    let branch = plan.branch.as_deref().unwrap_or("a detached HEAD");
    preview.summary = format!("{verb} {} commit(s) on {branch}", plan.commits.len());
    preview.commits = listed(plan.commits.iter().map(|commit| commit.title.clone()));
    if plan.commits.len() <= FILES_OF {
        for commit in &plan.commits {
            let source = DiffSource::Commit {
                id: commit.title.id.clone(),
            };
            for file in repo.changed_files(&source)? {
                if !preview.files.iter().any(|known| known.path == file.path) {
                    // The counts of one commit say nothing about all of them
                    preview.files.push(FileChange {
                        additions: None,
                        deletions: None,
                        ..file
                    });
                }
            }
        }
    }
    for commit in &plan.commits {
        let id = short(&commit.title.id);
        match commit.note {
            Some(ReplayNote::SameChange) => preview
                .notes
                .push(format!("The branch has the same change as {id} already.")),
            Some(ReplayNote::NotIncluded) => {
                preview.notes.push(format!("{id} never was part of this branch."))
            }
            _ => {}
        }
    }
    if plan.order_unclear {
        preview
            .notes
            .push("The commits come from separate lines of history, so their order is a guess.".into());
    }
    Ok(())
}

/// Brings a whole branch in. `left_out` counts uncommitted files of the task, which do not come along.
pub fn integrate(repo: &Repository, source: &str, strategy: Strategy, left_out: usize) -> Result<Operation> {
    let plan = repo.integration_plan(source)?;
    let Some(blocker) = plan.blocker(strategy) else {
        return Ok(Operation::Integrate {
            plan: Box::new(plan),
            strategy,
            left_out,
        });
    };
    let (code, reason) = match blocker {
        StrategyBlocker::Ongoing => (
            ErrorCode::InvalidArgument,
            "another merge, rebase or similar operation is unfinished",
        ),
        StrategyBlocker::UpToDate => (
            ErrorCode::NothingToCommit,
            "the current branch has every commit of it already",
        ),
        StrategyBlocker::Unrelated => (ErrorCode::InvalidArgument, "the histories have nothing in common"),
        StrategyBlocker::Diverged => (ErrorCode::NonFastForward, "both sides have commits of their own"),
        StrategyBlocker::Dirty => (ErrorCode::DirtyWorktree, "there are uncommitted changes"),
        StrategyBlocker::Staged => (ErrorCode::DirtyWorktree, "something is staged"),
    };
    Err(GitError::new(code, reason).with_hint("Nothing was changed."))
}

pub fn preview_integration(
    repo: &Repository,
    plan: &IntegrationPlan,
    left_out: usize,
    preview: &mut Preview,
) -> Result<()> {
    let branch = plan.branch.as_deref().unwrap_or("a detached HEAD");
    preview.summary = format!(
        "bring {} commit(s) of {} into {branch}",
        plan.incoming_count,
        plan.source_name()
    );
    preview.commits = listed(plan.incoming.iter().cloned());
    preview.files = repo.changed_files(&DiffSource::Range {
        from: plan.head.clone(),
        to: plan.source_head.clone(),
        three_dot: true,
    })?;
    if left_out > 0 {
        preview.notes.push(format!(
            "{left_out} file(s) with uncommitted changes in the folder of the task do not come along."
        ));
    }
    Ok(())
}
