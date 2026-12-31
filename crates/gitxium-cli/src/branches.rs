//! Many local branches at once: bringing them forward, and deleting those whose upstream is gone.

use std::fmt::Write as _;

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    branches::{BranchPull, BranchPullOptions, Deletion, Picked, Protection, RemoteCheck, TidyBranch},
};
use serde::Serialize;
use serde_json::Value;

use crate::{
    branch_sync,
    ops::{Operation, Preview},
    output,
};

/// Branches whose upstream is gone, as they were looked at.
#[derive(Debug, Clone, Serialize)]
pub struct Gone {
    pub delete: Vec<TidyBranch>,
    /// Those that stay, because they are protected or have commits of their own.
    pub keep: Vec<TidyBranch>,
    /// Commits that only the branches to delete lead to.
    pub lonely_commits: usize,
    /// When the remotes were last fetched from.
    pub remotes: Vec<RemoteCheck>,
    #[serde(skip)]
    pub agreed: Deletion,
}

impl Gone {
    pub fn picked(&self) -> Vec<Picked> {
        self.delete.iter().map(Picked::from).collect()
    }
}

fn why_kept(protection: &Protection) -> String {
    match protection {
        Protection::Current => "it is checked out here".into(),
        Protection::Main => "it is a long-lived branch".into(),
        Protection::Worktree { path } => format!("it is checked out in {}", path.display()),
        Protection::InUse { path } => {
            format!("an unfinished rebase or bisect in {} needs it", path.display())
        }
    }
}

/// Chooses what to delete. Without names, that is every branch that can go; without `force`, none that would take
/// commits along.
pub fn delete_gone(repo: &Repository, names: &[String], force: bool) -> Result<Operation> {
    let plan = repo.gone_plan()?;
    for name in names {
        let branch = plan
            .branches
            .iter()
            .find(|branch| branch.name == *name)
            .ok_or_else(|| {
                GitError::new(
                    ErrorCode::NotFound,
                    format!("{name} is not a local branch whose upstream is gone"),
                )
                .with_hint("Fetch first: only that tells which upstreams were deleted.")
            })?;
        if let Some(protection) = &branch.protection {
            return Err(GitError::invalid(format!(
                "{name} cannot be deleted: {}",
                why_kept(protection)
            )));
        }
    }
    let (delete, keep): (Vec<_>, Vec<_>) = plan.branches.into_iter().partition(|branch| {
        if names.is_empty() {
            branch.protection.is_none() && (force || branch.kept)
        } else {
            names.contains(&branch.name)
        }
    });
    let picked: Vec<Picked> = delete.iter().map(Picked::from).collect();
    let agreed = repo.inspect_deletion(&picked)?;
    if agreed.lonely_commits > 0 && !force {
        return Err(GitError::new(
            ErrorCode::ConfirmationRequired,
            format!("{} commit(s) are only in these branches", agreed.lonely_commits),
        )
        .with_hint("Nothing was deleted. Use force to delete them all the same."));
    }
    Ok(Operation::BranchDeleteGone {
        gone: Box::new(Gone {
            delete,
            keep,
            lonely_commits: agreed.lonely_commits,
            remotes: plan.remotes,
            agreed,
        }),
    })
}

pub fn preview_deletion(gone: &Gone, preview: &mut Preview) {
    preview.summary = format!(
        "delete {} local branch(es) whose upstream is gone; {} commit(s) are only in them",
        gone.delete.len(),
        gone.lonely_commits
    );
    // Unlike other dangerous work: the snapshot keeps the commits
    preview.undoable = true;
    for branch in &gone.keep {
        preview.notes.push(match &branch.protection {
            Some(protection) => format!("{} stays: {}.", branch.name, why_kept(protection)),
            None => match branch_sync::absorbed_text(branch) {
                Some(how) => format!(
                    "{} stays without force: its commits are only there, although the main branch has the same \
                     changes ({how}).",
                    branch.name
                ),
                None => format!("{} stays: it has commits that no other branch has.", branch.name),
            },
        });
    }
    for remote in &gone.remotes {
        let checked = remote.checked.map_or_else(
            || "never".to_owned(),
            |time| format!("{} UTC", output::date(time)),
        );
        preview
            .notes
            .push(format!("Last fetched from {}: {checked}.", remote.remote));
    }
    preview.gone = Some(gone.clone());
}

pub fn preview_pull(repo: &Repository, options: &BranchPullOptions, preview: &mut Preview) -> Result<()> {
    preview.pulls = repo.inspect_branch_pull(options)?;
    preview.summary = format!(
        "fetch, then fast-forward up to {} local branch(es)",
        preview.pulls.len()
    );
    preview
        .notes
        .push("What is listed reflects the last fetch; a new fetch may bring more.".into());
    Ok(())
}

/// One line per branch, from the JSON of `BranchPull`.
pub fn pull_text(pulls: &Value) -> String {
    let mut text = String::new();
    for pull in pulls.as_array().into_iter().flatten() {
        let field = |name: &str| pull[name].as_str().unwrap_or_default();
        let detail = match field("result") {
            "updated" => format!("updated by {} commit(s)", pull["commits"]),
            "up_to_date" => "up to date".into(),
            "skipped" => format!("skipped: {}", field("reason").replace('_', " ")),
            _ => {
                let error = pull["error"]["message"].as_str().unwrap_or_default();
                format!(
                    "failed: {}",
                    output::one_line(error.lines().next().unwrap_or_default())
                )
            }
        };
        let _ = write!(text, "\n  {}: {detail}", field("branch"));
        if !field("worktree").is_empty() {
            let _ = write!(text, " (in {})", field("worktree"));
        }
    }
    text
}

/// Names of the branches a pull may move.
pub fn names(pulls: &[BranchPull]) -> impl Iterator<Item = String> + '_ {
    pulls.iter().map(|pull| pull.branch.clone())
}
