//! Corrections of commits that were not pushed yet: another branch, another author, or without a file.

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    commit::Author,
    fingerprint::Watch,
    fixes::{
        AuthorPlan, AuthorRequest, AuthorScope, FixBlocker, MovePlan, MoveRequest, MoveTarget, RemovalPlan,
        RemovalRequest,
    },
    model::Risk,
    remote::Progress,
    runner::Cancel,
};
use serde_json::{Value, json};

use crate::{
    ops::{Bound, Operation, Preview, check_path},
    rewriting::listed,
    step::{Moves, Step},
};

#[derive(Debug)]
pub enum Correction {
    Move(Box<MovePlan>),
    Author(Box<AuthorPlan>),
    RemoveFile(Box<RemovalPlan>),
}

fn check(blockers: &[FixBlocker]) -> Result<()> {
    blockers
        .first()
        .map_or(Ok(()), |blocker| Err(blocker.clone().into()))
}

/// Moves the latest commits of the current branch, from the oldest named one on, to another branch.
pub fn move_commits(
    repo: &Repository,
    commits: Vec<String>,
    branch: String,
    create: bool,
    switch: bool,
) -> Result<Operation> {
    let request = MoveRequest {
        commits,
        target: if create {
            MoveTarget::New(branch)
        } else {
            MoveTarget::Existing(branch)
        },
        switch,
    };
    let plan = repo.move_plan(&request)?;
    check(&plan.blockers)?;
    Ok(Correction::Move(Box::new(plan)).into())
}

/// Without commits, all that were not pushed yet. A missing name or email is the one in use now.
pub fn correct_author(
    repo: &Repository,
    commits: Vec<String>,
    from: Vec<String>,
    name: Option<String>,
    email: Option<String>,
) -> Result<Operation> {
    let info = repo.identity_info()?;
    let missing = || {
        GitError::new(ErrorCode::IdentityMissing, "no name or email is set")
            .with_hint("Pass both, or set the identity of this repository first.")
    };
    let author = Author {
        name: name.or(info.name.map(|value| value.value)).ok_or_else(missing)?,
        email: email
            .or(info.email.map(|value| value.value))
            .ok_or_else(missing)?,
    };
    let plan = repo.author_plan(&AuthorRequest {
        scope: if commits.is_empty() {
            AuthorScope::Unpushed
        } else {
            AuthorScope::Commits(commits)
        },
        from,
        author,
    })?;
    check(&plan.blockers)?;
    Ok(Correction::Author(Box::new(plan)).into())
}

pub fn remove_file(repo: &Repository, path: String, delete: bool, ignore: bool) -> Result<Operation> {
    check_path(&path)?;
    let plan = repo.removal_plan(&RemovalRequest {
        path,
        keep_file: !delete,
        ignore,
    })?;
    check(&plan.blockers)?;
    Ok(Correction::RemoveFile(Box::new(plan)).into())
}

/// What could be taken out, suspicious files first.
pub fn unpushed_files(repo: &Repository) -> Result<Vec<Value>> {
    Ok(repo
        .unpushed_files()?
        .into_iter()
        .map(|file| {
            json!({
                "path": file.path,
                "size": file.size,
                "commits": file.commits,
                "note": file.note,
            })
        })
        .collect())
}

/// What replacing commits means besides the change itself.
fn note_rewriting(preview: &mut Preview, rewritten: usize, signed: usize, kept_by: &[String]) {
    preview.notes.push(format!(
        "{rewritten} commit(s) get new IDs or disappear. No hooks run."
    ));
    if signed > 0 {
        preview.notes.push(format!("{signed} signature(s) are lost."));
    }
    if !kept_by.is_empty() {
        preview
            .notes
            .push(format!("The old commits stay in {}.", kept_by.join(", ")));
    }
}

fn preview_move(plan: &MovePlan, preview: &mut Preview) {
    let (branch, target) = (
        plan.branch().unwrap_or("a detached HEAD"),
        plan.request.target.name(),
    );
    preview.commits = listed(plan.commits.iter().cloned());
    preview.summary = format!("move {} commit(s) from {branch} to {target}", plan.commits.len());
    if let Some(base) = &plan.base {
        preview.notes.push(format!(
            "{branch} goes back to {} ({}).",
            &base.id[..10],
            base.subject
        ));
    }
    if plan.along() > 0 {
        preview.notes.push(format!(
            "{} commit(s) that were not named go along, because they come later.",
            plan.along()
        ));
    }
    if plan.copies() {
        preview
            .notes
            .push(format!("{target} gets copies with new IDs. No hooks run."));
        if plan.signed > 0 {
            preview
                .notes
                .push(format!("{} signature(s) are lost.", plan.signed));
        }
    }
    if !plan.present.is_empty() {
        preview.notes.push(format!(
            "{target} has {} of them already; those are not copied again.",
            plan.present.len()
        ));
    }
    if plan.published() > 0 {
        preview.notes.push(format!(
            "{} of them are on the remote already. {branch} would have to be pushed by force, and others may have them.",
            plan.published()
        ));
    }
    preview.notes.push(
        if plan.request.switch {
            "Uncommitted changes come along to the other branch."
        } else {
            "Uncommitted changes stay where they are."
        }
        .into(),
    );
}

fn preview_removal(plan: &RemovalPlan, preview: &mut Preview) {
    let path = &plan.request.path;
    preview.commits = listed(plan.commits.iter().cloned());
    preview.summary = format!("take {path} out of {} commit(s)", plan.commits.len());
    if !plan.dropped.is_empty() {
        let names: Vec<&str> = plan.dropped.iter().map(|title| title.subject.as_str()).collect();
        preview.notes.push(format!(
            "{} commit(s) have nothing else in them and disappear: {}",
            names.len(),
            names.join(", ")
        ));
    }
    if plan.is_published() {
        preview.notes.push(format!(
            "The remote has a version of {path} already. It stays there, and the commits go back to it."
        ));
    }
    if !plan.still_in.is_empty() {
        preview.notes.push(format!(
            "The same content is also in {}.",
            plan.still_in.join(", ")
        ));
    }
    if plan.tracked {
        preview.notes.push(
            if plan.request.keep_file {
                "The file on disk stays."
            } else {
                "The file on disk is deleted, or goes back to the version of the remote."
            }
            .into(),
        );
    }
    if plan.request.ignore {
        preview.notes.push(
            if plan.can_ignore() {
                "A rule in .gitignore is added, but not committed."
            } else {
                "No rule is added to .gitignore: Git follows files it knows whatever the rules say."
            }
            .into(),
        );
    }
    preview.notes.push(
        "A password or key that was ever pushed must be revoked: taking it out here does not take it back."
            .into(),
    );
    note_rewriting(preview, plan.rewritten, plan.signed, &plan.kept_by);
}

impl Step for Correction {
    fn action(&self) -> &'static str {
        match self {
            Self::Move(_) => "commit.move",
            Self::Author(_) => "commit.author",
            Self::RemoveFile(_) => "commit.remove_file",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Move(plan) => format!(
                "{} → {}",
                plan.branch().unwrap_or("HEAD"),
                plan.request.target.name()
            ),
            Self::Author(plan) => {
                let author = &plan.request.author;
                format!("{} <{}>", author.name, author.email)
            }
            Self::RemoveFile(plan) => plan.request.path.clone(),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            // Others may have what leaves the branch
            Self::Move(plan) if plan.published() > 0 => Risk::Danger,
            _ => Risk::Caution,
        }
    }

    fn undoable(&self) -> bool {
        true
    }

    fn watched(&self) -> Vec<Watch> {
        let mut watched = vec![Watch::Head, Watch::Ongoing];
        match self {
            Self::Move(plan) => {
                watched.push(Watch::Revision(format!(
                    "refs/heads/{}",
                    plan.request.target.name()
                )));
            }
            Self::Author(_) => {}
            Self::RemoveFile(plan) => {
                let path = vec![plan.request.path.clone()];
                watched.push(Watch::Index(path.clone()));
                watched.push(Watch::Files(path));
            }
        }
        watched
    }

    fn moves(&self) -> Moves {
        match self {
            Self::Move(plan) => Moves {
                current: true,
                names: vec![plan.request.target.name().to_owned()],
            },
            _ => Moves::current(),
        }
    }

    fn preview(&self, _: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        match self {
            Self::Move(plan) => preview_move(plan, preview),
            Self::Author(plan) => {
                let changed = plan.commits.iter().filter(|commit| commit.changes);
                preview.commits = listed(changed.map(|commit| commit.title.clone()));
                preview.summary = format!(
                    "make {} the author of {} commit(s)",
                    self.target(),
                    plan.changed()
                );
                let authors = plan.authors();
                let authors: Vec<String> = authors
                    .iter()
                    .map(|(author, count)| format!("{} <{}> ({count})", author.name, author.email))
                    .collect();
                preview.notes.push(format!("By now: {}", authors.join(", ")));
                preview
                    .notes
                    .push("Messages, dates, files and merges stay as they are.".into());
                note_rewriting(preview, plan.rewritten, plan.signed, &plan.kept_by);
            }
            Self::RemoveFile(plan) => preview_removal(plan, preview),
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
            Self::Move(plan) => {
                // Reaching this point took the confirmation that `risk` asks for
                repo.move_commits(plan, true)?;
                json!({ "moved": plan.commits.len(), "switched": plan.request.switch })
            }
            Self::Author(plan) => {
                repo.correct_author(plan)?;
                json!({ "corrected": plan.changed() })
            }
            Self::RemoveFile(plan) => {
                repo.remove_from_commits(plan)?;
                json!({ "dropped": listed(plan.dropped.iter().cloned()), "still_in": plan.still_in })
            }
        })
    }

    fn next_step(&self) -> Option<&'static str> {
        match self {
            Self::Move(_) => Some("Look at both branches before pushing."),
            Self::Author(_) => {
                Some("If the setting itself was wrong, correct the identity of the repository, too.")
            }
            Self::RemoveFile(_) => {
                Some("If a secret was in the file and was ever pushed, tell the user to revoke it.")
            }
        }
    }
}
