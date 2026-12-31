//! Switching branches with uncommitted changes that are in the way: they come along, or they wait on their branch.
//!
//! Both are one operation, so one undo takes back the whole step. When something goes wrong halfway, that is done here
//! right away, and nothing has changed.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::{
    error::{ErrorCode, GitError, Result},
    index::LITERAL,
    journal::{Raw, nul_joined, nul_split},
    model::{Oid, Stash},
    refs::Destination,
    repo::Repository,
    stash::StashOptions,
};

/// Marks a stash that waits on its branch. Git puts `On <branch>: ` in front, but older versions shorten the name
/// there, so it is repeated.
const LEFT: (&str, &str) = ("left on ", " (GitXium)");
const BROUGHT: (&str, &str) = ("brought to ", " (GitXium)");

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Carry {
    /// Uncommitted changes are put into the files of the other branch.
    Bring,
    /// They are put aside, and wait until this branch is checked out again.
    Leave,
}

/// What stands between here and another branch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Obstacle {
    /// `None` when no branch is checked out.
    pub from: Option<String>,
    pub to: String,
    /// Files with uncommitted changes, and new files, that the other branch has in another version. Empty when nothing
    /// is in the way.
    pub files: Vec<String>,
    /// New files at a place where the other branch has a folder, or the other way round. They cannot come along.
    pub misplaced: Vec<String>,
    /// All files with uncommitted changes, including new ones.
    pub changed: usize,
}

/// How switching with changes ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Carried {
    /// Files with conflicts to resolve; everything is still in `stash` then.
    pub conflicts: Vec<String>,
    /// The stash that holds the changes; `None` when they are back in the files.
    pub stash: Option<Oid>,
}

fn between<'a>(message: &'a str, (start, end): (&str, &str)) -> Option<&'a str> {
    // Names of branches contain neither spaces nor colons
    let (_, message) = message.split_once(": ")?;
    let name = message.strip_prefix(start)?.strip_suffix(end)?;
    (!name.is_empty() && !name.contains(' ')).then_some(name)
}

/// The branch on which the changes of a stash were left when switching away from it, told by its message.
pub fn left_on(message: &str) -> Option<&str> {
    between(message, LEFT)
}

/// The branch to which the changes of a stash were brought. It stays only when they did not fit.
pub fn brought_to(message: &str) -> Option<&str> {
    between(message, BROUGHT)
}

/// The changes that wait on a branch, newest first.
pub fn waiting_on<'a>(stashes: &'a [Stash], branch: &'a str) -> impl Iterator<Item = &'a Stash> {
    stashes
        .iter()
        .filter(move |stash| left_on(&stash.message) == Some(branch))
}

/// New files the other branch has as well, and those that cannot exist next to its files.
struct Clash {
    same_place: BTreeSet<Raw>,
    misplaced: BTreeSet<Raw>,
    tracked: BTreeSet<Raw>,
    changed: usize,
    /// Repositories inside this one, which Git cannot stash.
    nested: bool,
}

impl Repository {
    /// Works out which uncommitted changes are in the way of switching to a branch. Reads only.
    pub fn inspect_switch(&self, name: &str) -> Result<Obstacle> {
        self.require_worktree()?;
        let mut obstacle = Obstacle {
            from: self.current_branch()?,
            to: name.to_owned(),
            ..Obstacle::default()
        };
        let Some(destination) = self.destination(name)? else {
            return Ok(obstacle);
        };
        if self.head_commit()?.is_none() {
            return Ok(obstacle);
        }
        let clash = self.clash(&destination.target)?;
        obstacle.changed = clash.changed;
        obstacle.misplaced = clash.misplaced.iter().map(Raw::text).collect();
        obstacle.files = [&clash.tracked, &clash.same_place, &clash.misplaced]
            .into_iter()
            .flatten()
            .map(Raw::text)
            .collect();
        obstacle.files.sort_unstable();
        Ok(obstacle)
    }

    fn clash(&self, target: &str) -> Result<Clash> {
        let list = |args: &[&str]| -> Result<BTreeSet<Raw>> {
            let output = self.git().args(args).run()?;
            Ok(nul_split(&output.stdout).collect())
        };
        let there = self
            .git()
            .args(["diff", "--name-status", "-z", "--no-renames", "--no-ext-diff"])
            .args([&format!("HEAD..{target}"), "--"])
            .run()?;
        let mut fields = nul_split(&there.stdout);
        // Only what the other branch brings; files that are not there any more leave room
        let (mut differs, mut arriving) = (BTreeSet::new(), BTreeSet::new());
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            if status.0 != b"D" {
                arriving.insert(path.clone());
            }
            differs.insert(path);
        }
        let changed = list(&[
            "diff",
            "--name-only",
            "-z",
            "--no-renames",
            "--no-ext-diff",
            "--ignore-submodules=all",
            "HEAD",
            "--",
        ])?;
        let mut new = list(&["ls-files", "-z", "--others", "--exclude-standard"])?;
        let before = new.len();
        new.retain(|path| !path.0.ends_with(b"/"));
        let nested = new.len() < before;
        let (mut same_place, mut misplaced) = (BTreeSet::new(), BTreeSet::new());
        for path in &new {
            if arriving.contains(path) {
                same_place.insert(path.clone());
                continue;
            }
            let above = path
                .0
                .iter()
                .enumerate()
                .filter(|(_, byte)| **byte == b'/')
                .any(|(end, _)| arriving.contains(&Raw::from(&path.0[..end])));
            let mut inside = path.clone();
            inside.0.push(b'/');
            let below = arriving
                .range(&inside..)
                .next()
                .is_some_and(|next| next.0.starts_with(&inside.0));
            if above || below {
                misplaced.insert(path.clone());
            }
        }
        Ok(Clash {
            tracked: changed.intersection(&differs).cloned().collect(),
            changed: changed.union(&new).count(),
            same_place,
            misplaced,
            nested,
        })
    }

    /// Switches branches and takes care of all uncommitted changes on the way, in one step that one undo takes back.
    ///
    /// Bringing them along may end in conflicts, which is not an error: the files have both versions then, and the
    /// changes also stay in a stash.
    pub fn switch_with(&self, name: &str, carry: Carry) -> Result<Carried> {
        self.require_worktree()?;
        let Some(destination) = self.destination(name)? else {
            return Ok(Carried::default());
        };
        let from = self.current_branch()?;
        if from.as_ref().map(|name| format!("refs/heads/{name}")).as_ref() == Some(&destination.target) {
            // Already there, so neither has a meaning
            return Ok(Carried::default());
        }
        if carry == Carry::Leave && from.is_none() {
            return Err(
                GitError::invalid("no branch is checked out on which the changes could wait")
                    .with_hint("Bring them along, or create a branch here first."),
            );
        }
        let overwrite = self.guard_ignored(&destination.target)?;
        let mut touched = false;
        let action = match carry {
            Carry::Bring => "switch.bring",
            Carry::Leave => "switch.leave",
        };
        let result = self.mutate(action, name, |git| {
            self.refuse_ongoing()?;
            if !self.conflicted()?.is_empty() {
                return Err(
                    GitError::new(ErrorCode::Conflict, "some files still have conflicts")
                        .with_hint("Resolve them first."),
                );
            }
            let clash = self.clash(&destination.target)?;
            let switch = |destination: &Destination| -> Result<()> {
                self.git()
                    .writes()
                    .args(["switch", "-q", overwrite])
                    .args(&destination.args)
                    .run()?;
                Ok(())
            };
            touched = true;
            let before = self.stash_tip()?;
            match carry {
                Carry::Leave => self.put_aside(git, from.as_deref().unwrap_or_default(), clash.nested)?,
                Carry::Bring => {
                    if let Some(path) = clash.misplaced.first() {
                        return Err(GitError::new(
                            ErrorCode::DirtyWorktree,
                            format!(
                                "{} is a file here and a folder there, or the other way round",
                                path.text()
                            ),
                        )
                        .with_hint("Move it away, or leave the changes on this branch."));
                    }
                    if !clash.same_place.is_empty() {
                        // As new files of a stash they could only be refused. Known to Git, they are compared.
                        self.git()
                            .writes()
                            .args([LITERAL, "update-index", "--add", "-z", "--stdin"])
                            .stdin(nul_joined(&clash.same_place))
                            .run()?;
                    }
                    let message = format!("{}{name}{}", BROUGHT.0, BROUGHT.1);
                    let stashed = self.stash_now(git, &[], Some(&message), &StashOptions::default());
                    if let Err(error) = stashed
                        && error.code != ErrorCode::NothingToCommit
                    {
                        return Err(error);
                    }
                }
            }
            let stash = self.stash_tip()?.filter(|stash| Some(stash) != before.as_ref());
            switch(&destination)?;
            let Some(id) = stash else {
                return Ok(Carried::default());
            };
            if carry == Carry::Leave {
                return Ok(Carried {
                    conflicts: vec![],
                    stash: Some(id),
                });
            }
            // Nothing but the ID is needed to find it, and the list was not asked for
            let stash = Stash {
                index: 0,
                id: id.clone(),
                time: 0,
                message: String::new(),
            };
            match self.apply_now(self.git().writes(), &stash, true) {
                Ok(()) => Ok(Carried::default()),
                Err(error) if error.code == ErrorCode::Conflict => {
                    let conflicts: Vec<String> = self.conflicted()?.iter().map(Raw::text).collect();
                    if conflicts.is_empty() {
                        return Err(error);
                    }
                    Ok(Carried {
                        conflicts,
                        stash: Some(id),
                    })
                }
                Err(error) => Err(error),
            }
        });
        match result {
            Err(error) if touched => Err(self.take_back(action, error)),
            result => result,
        }
    }

    /// Stashes everything, new files included, for the time someone comes back to this branch.
    fn put_aside(&self, git: crate::runner::Git, branch: &str, nested: bool) -> Result<()> {
        let message = format!("{}{branch}{}", LEFT.0, LEFT.1);
        let done = if nested {
            // Git gives up on new files altogether when one of them is a repository. That one stays where it is.
            self.stash_files_only(&[], Some(&message), false, true).map(drop)
        } else {
            let options = StashOptions {
                include_untracked: true,
                ..StashOptions::default()
            };
            self.stash_now(git, &[], Some(&message), &options)
        };
        match done {
            // The changes may be gone since someone looked
            Err(error) if error.code == ErrorCode::NothingToCommit => Ok(()),
            done => done,
        }
    }

    /// Undoes an operation of this kind that failed halfway and tells so in the error.
    fn take_back(&self, action: &str, error: GitError) -> GitError {
        let latest = self.journal(1).ok().and_then(|mut entries| entries.pop());
        match latest.filter(|entry| entry.action == action && !entry.success) {
            Some(entry) if entry.changed => match self.undo() {
                Ok(_) => error,
                Err(_) => error.with_hint(
                    "It stopped halfway. Your changes are in the newest stash; undo takes the whole step back.",
                ),
            },
            _ => error,
        }
    }

    /// Puts changes back that were left on the current branch. With conflicts, the stash stays as well.
    pub fn put_back(&self, id: &str) -> Result<Carried> {
        let stash = self.find_stash(id)?;
        let branch = self.current_branch()?;
        if left_on(&stash.message) != branch.as_deref() || branch.is_none() {
            return Err(
                GitError::invalid("these changes were not left on the current branch")
                    .with_hint("Switch to their branch first, or apply the stash as it is."),
            );
        }
        match self.stash_apply_id(id, true) {
            Ok(()) => Ok(Carried::default()),
            Err(error) if error.code == ErrorCode::Conflict => {
                let conflicts: Vec<String> = self.conflicted()?.iter().map(Raw::text).collect();
                if conflicts.is_empty() {
                    return Err(error);
                }
                Ok(Carried {
                    conflicts,
                    stash: Some(id.to_owned()),
                })
            }
            Err(error) => Err(self.take_back("stash.pop", error)),
        }
    }
}

#[cfg(test)]
mod tests;
