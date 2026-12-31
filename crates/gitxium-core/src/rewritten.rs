//! The remote branch was replaced by another version, for example with a force push. The commits it had before are
//! still in the local branch and look like the user's own, so merging or uploading would bring them back.
//!
//! What the remote branch was before is in the reflog of the remote-tracking branch. Without such a record nothing is
//! claimed, and the two sides are treated as an ordinary divergence.

use std::collections::HashSet;

use serde::Serialize;

use crate::{
    error::{ErrorCode, GitError, Result},
    journal::Raw,
    model::Oid,
    publish::PushCommit,
    repo::Repository,
    sync::{Commits, MAX_COMMITS, SyncPlan},
};

/// Up to this many commits are compared by content; a rewritten history can have as many as the project.
const MAX_COMPARED: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Rewritten {
    /// The last commit of the former version that this branch contains.
    pub fork: Oid,
    /// The user's own commits, which came after it.
    pub own: Commits,
    /// How many of them are merges.
    pub own_merges: usize,
    /// Commits of the former version that the new one lacks.
    pub replaced: usize,
    /// Those of them whose changes the new version lacks as well. `None` when there are too many to compare.
    pub dropped: Option<Commits>,
}

/// How taking the new version ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Taken {
    /// Own commits that were put on top of it.
    pub commits: usize,
    /// Files in which uncommitted changes do not fit any more; the changes are also in `stash` then.
    pub conflicts: Vec<String>,
    pub stash: Option<Oid>,
}

impl Repository {
    /// `target` is the branch as `remote/branch`, now at `theirs`; `only_here` are all commits it lacks, and
    /// `incoming` is the number of commits only it has.
    pub(crate) fn find_rewritten(
        &self,
        target: &str,
        theirs: &str,
        only_here: &HashSet<Oid>,
        incoming: usize,
    ) -> Result<Option<Rewritten>> {
        let full = format!("refs/remotes/{target}");
        // Costs no process, and settles it for nearly everyone
        if !self.past_ids(&full).iter().any(|id| only_here.contains(id)) {
            return Ok(None);
        }
        let output = self
            .git()
            .args(["merge-base", "--fork-point", &full, "HEAD"])
            .output()?;
        let fork = output.line();
        if output.code != 0 || !only_here.contains(&fork) {
            return Ok(None);
        }
        let mut own_merges = 0;
        let own = self.commits_in(&[&format!("{fork}..HEAD"), &format!("^{theirs}")], |merge| {
            own_merges += usize::from(merge);
        })?;
        let replaced = only_here.len().saturating_sub(own.count);
        let dropped = if replaced + incoming <= MAX_COMPARED {
            let sides = format!("{theirs}...{fork}");
            Some(self.commits_in(&["--cherry-pick", "--right-only", "--no-merges", &sides], |_| {})?)
        } else {
            None
        };
        Ok(Some(Rewritten {
            fork,
            own,
            own_merges,
            replaced,
            dropped,
        }))
    }

    /// `each` learns for every commit whether it is a merge.
    fn commits_in(&self, range: &[&str], mut each: impl FnMut(bool)) -> Result<Commits> {
        let mut found = Commits::default();
        self.git()
            .args(["log", "--no-show-signature", "--encoding=UTF-8"])
            .arg("--format=%H%x00%P%x00%s")
            .args(range)
            .arg("--")
            .stream(b'\n', |line| {
                let line = String::from_utf8_lossy(line);
                let mut fields = line.splitn(3, '\0');
                if let (Some(id), Some(parents), Some(subject)) =
                    (fields.next(), fields.next(), fields.next())
                {
                    found.count += 1;
                    each(parents.contains(' '));
                    if found.commits.len() < MAX_COMMITS {
                        found.commits.push(PushCommit {
                            id: id.to_owned(),
                            subject: subject.to_owned(),
                        });
                    }
                }
                true
            })?;
        Ok(found)
    }

    /// Moves the current branch to the new version of the remote branch and puts the user's own commits on top.
    /// Contacts nobody. Uncommitted changes stay; when they do not fit any more, they are kept in a stash as well.
    ///
    /// A `Conflict` means that one of the own commits does not fit: the rebase is in progress then.
    pub fn sync_take_new(&self, plan: &SyncPlan) -> Result<Taken> {
        let (Some(rewritten), Some(target), Some(theirs), Some(branch)) =
            (&plan.rewritten, &plan.target, &plan.target_id, &plan.branch)
        else {
            return Err(
                GitError::invalid("the remote branch was not replaced, as far as is known here")
                    .with_hint("Integrate its new commits as usual."),
            );
        };
        self.require_worktree()?;
        self.refuse_ongoing()?;
        self.still(plan)?;
        let overwrite = self.guard_ignored(theirs)?;
        if rewritten.own.count > 0 {
            self.guard_replayed(&rewritten.fork, "HEAD")?;
        }
        let expected = (plan.branch.clone(), plan.head.clone(), theirs.clone());
        let source = format!("refs/remotes/{target}");
        let known = self.only_if(None, move |repo| {
            if (
                repo.current_branch()?,
                repo.head_commit()?,
                repo.resolve(&source)?,
            ) == expected
            {
                Ok(())
            } else {
                Err(GitError::stale("the versions on one of the two sides"))
            }
        });
        known.mutate("sync.take_new", target, |git| {
            self.refuse_ongoing()?;
            if rewritten.own.count == 0 {
                // This also keeps what is staged. It changes nothing when an uncommitted change is in the way.
                match git
                    .clone()
                    .args(["switch", "-q", overwrite, "--no-track", "-C", branch, theirs])
                    .run()
                {
                    Ok(_) => return Ok(Taken::default()),
                    Err(error) if error.code != ErrorCode::DirtyWorktree => return Err(error),
                    Err(_) => {}
                }
            }
            let before = self.stash_tip()?;
            git.env("GIT_EDITOR", ":")
                .env("GIT_SEQUENCE_EDITOR", ":")
                .args(["rebase", "--autostash"])
                .arg(if rewritten.own_merges > 0 {
                    "--rebase-merges"
                } else {
                    "--no-rebase-merges"
                })
                .args(["--onto", theirs, &rewritten.fork])
                .run()?;
            // Git calls it a success when the changes put aside do not fit any more, and keeps them as a stash
            let stash = self.stash_tip()?.filter(|stash| Some(stash) != before.as_ref());
            let conflicts = if stash.is_some() {
                self.conflicted()?.iter().map(Raw::text).collect()
            } else {
                vec![]
            };
            Ok(Taken {
                commits: rewritten.own.count,
                conflicts,
                stash,
            })
        })
    }
}

#[cfg(test)]
mod tests;
