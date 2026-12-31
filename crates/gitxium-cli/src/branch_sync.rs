//! Switching branches with uncommitted changes, putting back what was left on a branch, and following a remote branch
//! that was replaced.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    branches::{Absorbed, TidyBranch},
    carry::{Carried, Carry, waiting_on},
    fingerprint::Watch,
    model::{Risk, Stash},
    remote::Progress,
    runner::Cancel,
    sync::SyncPlan,
};
use serde_json::{Value, json};

use crate::{
    ops::{Bound, Operation, Preview, PreviewCommit},
    output,
    step::{Moves, Step},
};

#[derive(Debug)]
enum BranchSync {
    Switch { name: String, carry: Carry },
    PutBack { stash: Stash },
    TakeNew { plan: Box<SyncPlan> },
}

pub fn switch(name: &str, carry: Carry) -> Operation {
    BranchSync::Switch {
        name: name.to_owned(),
        carry,
    }
    .into()
}

/// The latest changes that wait on the current branch.
pub fn waiting(repo: &Repository) -> Result<Option<Stash>> {
    let Some(branch) = repo.status()?.branch else {
        return Ok(None);
    };
    Ok(waiting_on(&repo.stashes()?, &branch).next().cloned())
}

pub fn put_back(repo: &Repository) -> Result<Operation> {
    let stash = waiting(repo)?.ok_or_else(|| {
        GitError::new(ErrorCode::NotFound, "no changes were left on this branch")
            .with_hint("List the stashes: changes may wait on another branch, or were stashed by hand.")
    })?;
    Ok(BranchSync::PutBack { stash }.into())
}

pub fn take_new(repo: &Repository) -> Result<Operation> {
    let plan = Box::new(repo.sync_plan(None)?);
    if plan.rewritten.is_none() {
        return Err(GitError::new(
            ErrorCode::NotFound,
            "the remote branch was not replaced, as of the last fetch",
        )
        .with_hint("Fetch first. When both sides only have new commits, pull with merge or rebase."));
    }
    Ok(BranchSync::TakeNew { plan }.into())
}

/// Why a pull by merging is probably not what is wanted.
pub fn warn_of_rewritten(repo: &Repository) -> Option<String> {
    let rewritten = repo.sync_plan(None).ok()?.rewritten?;
    Some(format!(
        "The remote branch was replaced, as of the last fetch. Merging brings {} old commit(s) back; take_new follows \
         the new version and keeps the {} commit(s) made here.",
        rewritten.replaced, rewritten.own.count
    ))
}

/// How the changes of a branch got into the main branch without its commits.
pub fn absorbed_text(branch: &TidyBranch) -> Option<String> {
    let absorbed = branch.absorbed.as_ref()?;
    let commit = output::short(absorbed.commit());
    Some(match absorbed {
        Absorbed::Squashed { subject, .. } => {
            format!("squashed as {commit} {}", output::one_line(subject))
        }
        Absorbed::Rebased { commits, .. } => format!("{commits} commit(s) rebased, up to {commit}"),
    })
}

fn carried(done: &Carried) -> Value {
    let mut reply = json!({ "conflicts": done.conflicts, "stash": done.stash });
    if !done.conflicts.is_empty() {
        reply["note"] = json!(
            "Resolve the conflicts with resolve_conflict; there is nothing to continue afterwards. The changes also \
             stay in the stash until it is dropped."
        );
    }
    reply
}

impl Step for BranchSync {
    fn action(&self) -> &'static str {
        match self {
            Self::Switch {
                carry: Carry::Bring, ..
            } => "switch.bring",
            Self::Switch { .. } => "switch.leave",
            Self::PutBack { .. } => "stash.pop",
            Self::TakeNew { .. } => "sync.take_new",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Switch { name, .. } => name.clone(),
            Self::PutBack { stash } => stash.message.clone(),
            Self::TakeNew { plan } => plan.target.clone().unwrap_or_default(),
        }
    }

    fn risk(&self) -> Risk {
        Risk::Caution
    }

    fn watched(&self) -> Vec<Watch> {
        let mut watched = vec![
            Watch::Head,
            Watch::Ongoing,
            Watch::Index(vec![]),
            Watch::Files(vec![]),
        ];
        match self {
            Self::Switch { name, .. } => watched.push(Watch::Revision(name.clone())),
            Self::PutBack { stash } => watched.push(Watch::Revision(stash.id.clone())),
            Self::TakeNew { .. } => watched.push(Watch::Upstream),
        }
        watched
    }

    fn moves(&self) -> Moves {
        match self {
            Self::TakeNew { .. } => Moves::current(),
            _ => Moves::default(),
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Switch { name, .. } => gitxium_core::repo::check_revision(name),
            _ => Ok(()),
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        match self {
            Self::Switch { name, carry } => {
                let obstacle = repo.inspect_switch(name)?;
                preview.summary = match carry {
                    Carry::Bring => format!(
                        "switch to {name} and bring the changes in {} file(s) along",
                        obstacle.changed
                    ),
                    Carry::Leave => format!(
                        "switch to {name} and leave the changes in {} file(s) on {}",
                        obstacle.changed,
                        obstacle.from.as_deref().unwrap_or("HEAD")
                    ),
                };
                if *carry == Carry::Bring && !obstacle.misplaced.is_empty() {
                    preview.notes.push(format!(
                        "This will be refused: {} would be a file and a folder at the same time.",
                        obstacle.misplaced.join(", ")
                    ));
                } else if *carry == Carry::Bring && !obstacle.files.is_empty() {
                    preview.notes.push(format!(
                        "These differ there and may conflict: {}",
                        obstacle.files.join(", ")
                    ));
                }
                preview.details = Some(json!(obstacle));
            }
            Self::PutBack { stash } => {
                let files = repo.stash_files(&stash.id)?;
                preview.summary = format!(
                    "put back the changes left on this branch, in {} file(s)",
                    files.len()
                );
                preview.files = files.into_iter().map(|file| file.change).collect();
            }
            Self::TakeNew { plan } => {
                let Some(rewritten) = &plan.rewritten else {
                    return Ok(());
                };
                let listed = rewritten.own.commits.iter();
                preview.commits = listed
                    .map(|commit| PreviewCommit {
                        id: commit.id.clone(),
                        subject: commit.subject.clone(),
                    })
                    .collect();
                preview.summary = format!(
                    "move the current branch to the new version of {} and put {} own commit(s) on top",
                    self.target(),
                    rewritten.own.count
                );
                preview.notes.push(format!(
                    "{} commit(s) of the old version leave the branch.",
                    rewritten.replaced
                ));
                match &rewritten.dropped {
                    Some(dropped) if dropped.count > 0 => preview.notes.push(format!(
                        "The new version lacks the changes of {} of them; see details.dropped.",
                        dropped.count
                    )),
                    Some(_) => {}
                    None => preview
                        .notes
                        .push("There are too many of them to tell what the new version lacks.".into()),
                }
                preview.details = Some(json!(rewritten));
            }
        }
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        _: &Cancel,
        _: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        Ok(match self {
            Self::Switch { name, carry } => {
                let mut reply = carried(&repo.switch_with(name, *carry)?);
                add_waiting(repo, &mut reply);
                reply
            }
            Self::PutBack { stash } => carried(&repo.put_back(&stash.id)?),
            Self::TakeNew { plan } => {
                let taken = repo.sync_take_new(plan)?;
                let mut reply = json!(taken);
                if taken.stash.is_some() {
                    reply["note"] = json!(
                        "The uncommitted changes did not fit any more. They are kept in the stash; resolve the \
                         conflicts, if there are any, then drop it."
                    );
                }
                reply
            }
        })
    }
}

/// Tells after switching that changes wait there. The switch itself is done, so not knowing is no failure.
pub fn add_waiting(repo: &Repository, reply: &mut Value) {
    if let Ok(Some(stash)) = waiting(repo) {
        reply["waiting"] = json!({ "id": stash.id, "time": stash.time });
    }
}
