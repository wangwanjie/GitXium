//! Getting back lost work.

use gitxium_core::rescue::{RescueCandidate, RescueSource};

use super::*;
use crate::{format, settings::settings};

/// Gives a lost commit a branch. The current branch does not move, and the note says so before anything happens.
pub fn rescue_branch(
    repo: &Entity<RepoState>,
    candidate: &RescueCandidate,
    window: &mut Window,
    cx: &mut App,
) {
    let mut note = if settings(cx).simple {
        t!("app.rescue.branch_note_simple")
    } else {
        t!("app.rescue.branch_note", id = format::short_id(&candidate.id))
    };
    if candidate.source == RescueSource::Checkpoint {
        note = format!("{note} {}", t!("app.rescue.checkpoint_note"));
    }
    let (repo, id) = (repo.clone(), candidate.id.clone());
    prompt(
        Prompt {
            title: if candidate.subject.is_empty() {
                t!("app.rescue.branch_title")
            } else {
                candidate.subject.clone()
            },
            note: Some(note),
            fields: vec![
                Field::new(t!("app.branch.name")).value(format!("rescue/{}", format::short_id(&id))),
            ],
            toggles: Vec::new(),
            submit: t!("app.common.create"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (name, id) = (answers.text(0).to_owned(), id.clone());
            run(&repo, Op::new("rescue.branch"), cx, move |repo| {
                repo.rescue_branch(&name, &id)
            });
        },
    );
}
