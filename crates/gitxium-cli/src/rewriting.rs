//! Bringing in branches and single commits, and rewriting the latest ones: what the plans of core say, in the form of a preview.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    integrate::{Combined, RebaseAction, RebaseStep},
    integration::{IntegrationPlan, Strategy, StrategyBlocker},
    model::{DiffSource, FileChange, RefKind},
    rewrite::{CommitTitle, MAX_COMMITS, RebaseBlocker, RebasePlan},
    sequence::{ReplayAction, ReplayNote, ReplayPlan},
};

use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    ops::{Operation, Preview, PreviewCommit},
    output::short,
    page::{self, Key},
};

/// Characters of a message in the list of commits; `show` has all of it.
const MESSAGE: usize = 400;
/// Commits per page of that list.
const PAGE: usize = 100;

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

/// The commits after `base` with everything a list of steps has to cover.
pub fn describe(repo: &Repository, base: &str, cursor: Option<&str>) -> Result<Value> {
    gitxium_core::repo::check_revision(base)?;
    let plan = repo.rebase_plan(base)?;
    let commits: Vec<Value> = plan
        .commits
        .iter()
        .map(|commit| {
            let cut = commit.message.char_indices().nth(MESSAGE).map(|(end, _)| end);
            json!({
                "id": commit.id,
                "message": &commit.message[..cut.unwrap_or(commit.message.len())],
                "message_cut": cut.is_some(),
                "published": commit.published,
            })
        })
        .collect();
    let key = Key::new("rewrite", repo.root(), base);
    let seed = format!("{} {}", plan.base.id, plan.head);
    let page = page::list(&key, commits, &seed, cursor, PAGE)?;
    Ok(json!({
        "base": { "id": plan.base.id, "subject": plan.base.subject },
        "head": plan.head,
        "branch": plan.branch,
        "commits": page,
        "published": plan.published(),
        "can_rewrite": plan.blockers.is_empty(),
        "in_the_way": plan.blockers.iter().map(blocker).collect::<Vec<_>>(),
    }))
}

fn blocker(blocker: &RebaseBlocker) -> String {
    match blocker {
        RebaseBlocker::NotAnAncestor => "the base is not part of the current branch".into(),
        RebaseBlocker::NoCommits => "there are no commits after the base".into(),
        RebaseBlocker::TooManyCommits => format!("there are more than {MAX_COMMITS} commits after the base"),
        RebaseBlocker::Merges(merges) => {
            let ids: Vec<_> = merges.iter().take(5).map(|merge| short(&merge.id)).collect();
            format!(
                "a rewrite would flatten {} merge(s): {}",
                merges.len(),
                ids.join(", ")
            )
        }
        RebaseBlocker::Ongoing => "another merge, rebase or similar operation is unfinished".into(),
        RebaseBlocker::Dirty => "tracked files have uncommitted changes".into(),
    }
}

pub fn rewrite(repo: &Repository, base: &str, steps: Vec<RebaseStep>) -> Result<Operation> {
    gitxium_core::repo::check_revision(base)?;
    let plan = repo.rebase_plan(base)?;
    if !plan.blockers.is_empty() {
        let reasons: Vec<_> = plan.blockers.iter().map(blocker).collect();
        let code = if plan.blockers.contains(&RebaseBlocker::Dirty) {
            ErrorCode::DirtyWorktree
        } else {
            ErrorCode::InvalidArgument
        };
        return Err(GitError::new(
            code,
            format!("these commits cannot be rewritten now: {}", reasons.join("; ")),
        )
        .with_hint("Nothing was changed. Remove what is in the way, or choose another base."));
    }
    for step in &steps {
        let takes_message = matches!(step.action, RebaseAction::Reword | RebaseAction::Squash);
        let empty = step.message.as_ref().is_none_or(|text| text.trim().is_empty());
        if step.message.is_some() && !takes_message {
            return Err(GitError::invalid("only reword and squash take a message"));
        }
        if step.action == RebaseAction::Reword && empty {
            return Err(GitError::invalid("reword needs the new message"));
        }
        // Names could mean another commit by the time the steps are carried out
        if !plan.commits.iter().any(|commit| commit.id == step.commit) {
            return Err(GitError::invalid(format!(
                "{:?} is not one of the commits after the base",
                step.commit
            ))
            .with_hint("Use the full IDs from the list of commits."));
        }
    }
    let result = repo.rewrite_outcome(&plan, &steps)?;
    Ok(Operation::Rewrite {
        plan: Box::new(plan),
        steps,
        result,
    })
}

/// A commit a rewrite leads to.
#[derive(Debug, Clone, Serialize)]
pub struct Resulting {
    /// What it is made of, oldest first.
    pub commits: Vec<String>,
    pub message: String,
}

pub fn preview_rewrite(plan: &RebasePlan, steps: &[RebaseStep], result: &[Combined], preview: &mut Preview) {
    let branch = plan.branch.as_deref().unwrap_or("a detached HEAD");
    preview.summary = format!(
        "rewrite {} commit(s) of {branch} after {} into {}",
        plan.commits.len(),
        short(&plan.base.id),
        result.len()
    );
    preview.commits = plan
        .commits
        .iter()
        .map(|commit| PreviewCommit {
            id: commit.id.clone(),
            subject: commit.subject().to_owned(),
        })
        .collect();
    let message_of = |id: &String| {
        let commit = plan.commits.iter().find(|commit| commit.id == *id);
        commit.map(|commit| commit.message.clone()).unwrap_or_default()
    };
    preview.resulting_commits = result
        .iter()
        .map(|group| Resulting {
            message: match &group.message {
                Some(message) => message.trim_end().to_owned(),
                None => group.commits.first().map(message_of).unwrap_or_default(),
            },
            commits: group.commits.clone(),
        })
        .collect();
    for step in steps.iter().filter(|step| step.action == RebaseAction::Drop) {
        preview
            .notes
            .push(format!("The changes of {} go away.", short(&step.commit)));
    }
    if plan.published() > 0 {
        preview.notes.push(format!(
            "{} of these commits are on a remote already. It keeps the old ones, and publishing the new ones \
takes a force push that affects everyone who has the old ones.",
            plan.published()
        ));
    }
    // Snapshots have all of it, although it needs a confirmation
    preview.undoable = true;
}

pub fn tag(
    repo: &Repository,
    name: String,
    target: Option<&str>,
    message: Option<String>,
) -> Result<Operation> {
    repo.check_ref_name("refs/tags/", &name)?;
    let refs = repo.refs()?;
    // Git prefers a tag to a branch, so the plain name of the branch would mean something else from then on
    for (kind, what) in [(RefKind::Tag, "tag"), (RefKind::LocalBranch, "branch")] {
        if refs.iter().any(|info| info.kind == kind && info.name == name) {
            return Err(GitError::new(
                ErrorCode::AlreadyExists,
                format!("there is a {what} named {name} already"),
            )
            .with_hint("Choose another name; existing tags are not moved."));
        }
    }
    let target = target.unwrap_or("HEAD");
    gitxium_core::repo::check_revision(target)?;
    Ok(Operation::TagCreate {
        name,
        target: repo.resolve(target)?,
        message,
    })
}
