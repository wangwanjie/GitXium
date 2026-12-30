//! Worktrees beyond adding and removing: what they hold, moving, locking, repairing and tidying them up, and new ones
//! that take ignored folders along.

use std::path::{Path, PathBuf};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    fingerprint::Watch,
    model::Risk,
    remote::Progress,
    runner::Cancel,
    worktree::{NewWorktree, WorktreeStart},
};
use serde_json::{Value, json};

use crate::{
    ops::{Bound, Operation, Preview, same_path},
    step::{Moves, Step},
};

#[derive(Debug)]
pub enum TreeChange {
    Add(NewWorktree),
    Move {
        from: PathBuf,
        to: PathBuf,
    },
    Lock {
        path: PathBuf,
        reason: Option<String>,
    },
    Unlock {
        path: PathBuf,
    },
    Detach {
        path: PathBuf,
    },
    Repair {
        moved: Vec<PathBuf>,
    },
    /// The records to forget, as they were found.
    Prune {
        stale: Vec<PathBuf>,
    },
}

/// Forgets worktrees whose folder is gone; which ones is settled here.
pub fn prune(repo: &Repository) -> Result<Operation> {
    let stale = repo.stale_worktrees()?;
    if stale.is_empty() {
        return Err(
            GitError::new(ErrorCode::NotFound, "every worktree still has its folder")
                .with_hint("Nothing has to be tidied up."),
        );
    }
    Ok(TreeChange::Prune { stale }.into())
}

/// What a new worktree checks out, from the arguments both entry points have.
pub fn start(
    name: Option<String>,
    create: bool,
    start: Option<String>,
    detach: bool,
) -> Result<WorktreeStart> {
    let name = name
        .filter(|name| !name.is_empty())
        .ok_or_else(|| GitError::invalid("name the branch, or the commit to check out without one"))?;
    if start.is_some() && !create {
        return Err(GitError::invalid("only a new branch has a starting point"));
    }
    Ok(match (create, detach) {
        (true, true) => return Err(GitError::invalid("either create a branch or detach")),
        (true, false) => WorktreeStart::NewBranch { name, start },
        (false, true) => WorktreeStart::Detached(name),
        (false, false) => WorktreeStart::Branch(name),
    })
}

/// All worktrees with their changes and what they are busy with, records without a folder, and leftover folders.
pub fn overview(repo: &Repository) -> Result<Value> {
    let overview = repo.worktree_overview()?;
    Ok(json!({
        "worktrees": overview.worktrees,
        "stale": repo.stale_worktrees()?,
        "leftovers": overview.leftovers,
    }))
}

impl TreeChange {
    /// The folder the change is about, for those that have a single one.
    fn path(&self) -> Option<&Path> {
        match self {
            Self::Add(new) => Some(&new.path),
            Self::Move { from: path, .. }
            | Self::Lock { path, .. }
            | Self::Unlock { path }
            | Self::Detach { path } => Some(path),
            Self::Repair { .. } | Self::Prune { .. } => None,
        }
    }
}

fn joined(paths: &[PathBuf]) -> String {
    let names: Vec<_> = paths.iter().map(|path| path.display().to_string()).collect();
    names.join(", ")
}

impl Step for TreeChange {
    fn action(&self) -> &'static str {
        match self {
            Self::Add(_) => "worktree.add",
            Self::Move { .. } => "worktree.move",
            Self::Lock { .. } => "worktree.lock",
            Self::Unlock { .. } => "worktree.unlock",
            Self::Detach { .. } => "checkout.detached",
            Self::Repair { .. } => "worktree.repair",
            Self::Prune { .. } => "worktree.prune",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Move { from, to } => format!("{} -> {}", from.display(), to.display()),
            Self::Repair { moved } => joined(moved),
            Self::Prune { stale } => joined(stale),
            _ => self
                .path()
                .map_or_else(String::new, |path| path.display().to_string()),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::Add(_) | Self::Lock { .. } | Self::Unlock { .. } => Risk::Safe,
            _ => Risk::Caution,
        }
    }

    /// A snapshot does not record locks and the links between folders.
    fn undoable(&self) -> bool {
        !matches!(
            self,
            Self::Lock { .. } | Self::Unlock { .. } | Self::Repair { .. }
        )
    }

    fn watched(&self) -> Vec<Watch> {
        match self {
            Self::Add(new) => match &new.start {
                WorktreeStart::Branch(name) => vec![Watch::Revision(format!("refs/heads/{name}"))],
                WorktreeStart::NewBranch { name, start } => vec![
                    Watch::Revision(format!("refs/heads/{name}")),
                    Watch::Revision(start.clone().unwrap_or_else(|| "HEAD".into())),
                ],
                WorktreeStart::Detached(name) => vec![Watch::Revision(name.clone())],
            },
            _ => self
                .path()
                .map(|path| Watch::Worktree(path.to_owned()))
                .into_iter()
                .collect(),
        }
    }

    fn moves(&self) -> Moves {
        match self {
            Self::Add(NewWorktree {
                start: WorktreeStart::NewBranch { name, .. },
                ..
            }) => Moves::names([name.clone()]),
            _ => Moves::default(),
        }
    }

    fn folders(&self) -> Vec<PathBuf> {
        match self {
            Self::Move { from, to } => vec![from.clone(), to.clone()],
            Self::Repair { moved } => moved.clone(),
            _ => self.path().map(Path::to_owned).into_iter().collect(),
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        if let Self::Move { .. } | Self::Lock { .. } | Self::Unlock { .. } | Self::Detach { .. } = self
            && let Some(path) = self.path()
        {
            let found = repo
                .worktrees()?
                .into_iter()
                .find(|worktree| same_path(&worktree.path, path))
                .ok_or_else(|| {
                    GitError::new(ErrorCode::NotFound, format!("no worktree at {}", path.display()))
                })?;
            if found.locked && matches!(self, Self::Move { .. }) {
                preview.notes.push("It is locked, which rules this out.".into());
            }
            preview.details = Some(json!(found));
        }
        preview.summary = match self {
            Self::Add(new) => {
                if !new.carry.is_empty() {
                    preview.notes.push(format!(
                        "These ignored files and folders are taken along: {}.",
                        new.carry.join(", ")
                    ));
                }
                format!("add a worktree at {}", new.path.display())
            }
            Self::Move { from, to } => {
                if to.symlink_metadata().is_ok() {
                    preview
                        .notes
                        .push("The new folder exists already, which rules this out.".into());
                }
                format!("move the worktree {} to {}", from.display(), to.display())
            }
            Self::Lock { path, .. } => format!("protect {} from being moved or removed", path.display()),
            Self::Unlock { path } => format!("take the protection off {}", path.display()),
            Self::Detach { path } => {
                if !same_path(path, repo.root()) {
                    preview
                        .notes
                        .push("It is recorded in that worktree and can only be undone there.".into());
                }
                format!(
                    "leave the branch checked out in {}; its files stay",
                    path.display()
                )
            }
            Self::Repair { .. } => "reconnect worktrees whose folders were moved by hand".into(),
            Self::Prune { stale } => format!("forget {} worktree(s) without a folder", stale.len()),
        };
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match self {
            Self::Add(new) => {
                let carried = repo.add_worktree_with(new, cancel, on_progress)?;
                return Ok(json!({ "carried": carried }));
            }
            Self::Move { from, to } => repo.move_worktree(from, to)?,
            Self::Lock { path, reason } => repo.lock_worktree(path, reason.as_deref())?,
            Self::Unlock { path } => repo.unlock_worktree(path)?,
            Self::Detach { path } => {
                repo.detach_worktree(path)?;
                // Undo only looks at the journal of the worktree it is called in
                return Ok(json!({ "recorded_in": path }));
            }
            Self::Repair { moved } => repo.repair_worktrees(moved)?,
            Self::Prune { stale } => {
                repo.prune_worktrees(stale)?;
                return Ok(json!({ "forgotten": stale }));
            }
        }
        Ok(Value::Null)
    }
}
