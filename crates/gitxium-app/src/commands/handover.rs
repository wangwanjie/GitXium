//! Taking over work from other folders, notes for whoever does it, and new tasks.

use std::rc::Rc;

use gitxium_core::{
    handover::{Acceptance, Decision, Piece, TaskSource},
    model::LineSelection,
};
use gpui_kit::{
    ParentElement as _, SharedString, Styled as _,
    component::{ActiveTheme as _, WindowExt as _, scroll::ScrollableElement as _, v_flex},
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{rewrite::inspect, *};
use crate::format;

/// Files a confirmation names before it only counts the rest.
const MAX_NAMED: usize = 8;

/// Checks whether parts of a task fit, asks, and then writes exactly these into the files here.
pub fn accept_pieces(
    repo: &Entity<RepoState>,
    name: String,
    source: TaskSource,
    pieces: Vec<Piece>,
    window: &mut Window,
    cx: &mut App,
) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.inspect_acceptance(&source, &pieces),
        move |repo, plan, window, cx| {
            if plan.check.fits() {
                confirm_acceptance(repo, &name, plan, window, cx);
            } else {
                show_misfit(&plan, window, cx);
            }
        },
    );
}

fn confirm_acceptance(
    repo: &Entity<RepoState>,
    name: &str,
    plan: Acceptance,
    window: &mut Window,
    cx: &mut App,
) {
    let mut scope: Vec<String> = plan
        .pieces
        .iter()
        .take(MAX_NAMED)
        .map(|piece| match &piece.part {
            Some(LineSelection::Hunks(_)) => t!("app.handover.accept_block", name = piece.path),
            Some(LineSelection::Lines(lines)) => {
                t!(
                    "app.handover.accept_lines",
                    name = piece.path,
                    count = lines.len()
                )
            }
            None => piece.path.clone(),
        })
        .collect();
    if plan.pieces.len() > MAX_NAMED {
        scope.push(t!("app.handover.more", count = plan.pieces.len() - MAX_NAMED));
    }
    let repo = repo.clone();
    let plan = Rc::new(plan);
    confirm(
        Confirmation {
            title: t!("app.handover.accept_title", name = name),
            effect: t!("app.handover.accept_effect"),
            scope: scope.join("\n"),
            undo: t!("app.handover.accept_undo"),
            confirm: t!("app.handover.accept"),
        },
        window,
        cx,
        move |_, cx| {
            let plan = Acceptance::clone(&plan);
            run(&repo, Op::new("handover.accept"), cx, move |repo| {
                repo.accept_pieces(&plan)
            });
        },
    );
}

fn show_misfit(plan: &Acceptance, window: &mut Window, cx: &mut App) {
    let failing = plan.check.files.iter().filter_map(|file| {
        let problem = file.problem.as_ref()?;
        Some((file.path.clone(), Some(problem.clone())))
    });
    let others = plan.check.problems.iter().map(|problem| (problem.clone(), None));
    let rows: Rc<[(SharedString, Option<SharedString>)]> = failing
        .chain(others)
        .map(|(name, problem)| (name.into(), problem.map(Into::into)))
        .collect();
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let muted = cx.theme().muted_foreground;
        alert
            .entrance(crate::motion::DIALOG)
            .width(rems(34.).to_pixels(window.rem_size()))
            .title(t!("app.handover.misfit_title"))
            .child(
                v_flex().gap_3().text_sm().child(t!("app.handover.misfit")).child(
                    v_flex()
                        .max_h(rems(18.))
                        .gap_1()
                        .overflow_y_scrollbar()
                        .children(rows.iter().map(|(name, problem)| {
                            v_flex()
                                .child(name.clone())
                                .when_some(problem.clone(), |this, problem| {
                                    this.child(div().text_xs().text_color(muted).child(problem))
                                })
                        })),
                ),
            )
            .ok_text(t!("app.common.close"))
    });
}

/// Leaves a note for whoever works on a task, with or without a decision about it.
pub fn reply_to_task(
    repo: &Entity<RepoState>,
    id: String,
    decision: Option<Decision>,
    window: &mut Window,
    cx: &mut App,
) {
    let note = match decision {
        Some(Decision::Declined) => t!("app.handover.decline_note"),
        _ => t!("app.handover.reply_note"),
    };
    let text = Field::new(t!("app.handover.reply_text"));
    let needs_text = matches!(decision, None | Some(Decision::ChangesWanted));
    let repo = repo.clone();
    prompt(
        Prompt {
            title: match decision {
                None => t!("app.handover.reply_title", name = id),
                Some(decision) => format!("{} · {id}", decision_name(decision)),
            },
            note: Some(note),
            fields: vec![if needs_text { text } else { text.optional() }],
            toggles: Vec::new(),
            submit: t!("app.handover.send"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (id, text) = (id.clone(), answers.text(0).to_owned());
            let op = Op {
                undoable: false,
                ..Op::new("handover.reply")
            };
            run(&repo, op, cx, move |repo| {
                repo.reply_to_task(&id, decision, &text).map(drop)
            });
        },
    );
}

pub fn decision_name(decision: Decision) -> String {
    match decision {
        Decision::Accepted => t!("app.handover.decision.accepted"),
        Decision::ChangesWanted => t!("app.handover.decision.changes"),
        Decision::Declined => t!("app.handover.decision.declined"),
    }
}

/// Shows where the work would start, then creates a branch and a folder there.
pub fn new_task(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        |repo| Ok((repo.commit_detail("HEAD")?, repo.status()?.branch)),
        |repo, (base, branch), window, cx| {
            let root = repo.read(cx).path();
            let repo = repo.clone();
            let id = format::short_id(&base.id).to_owned();
            prompt(
                Prompt {
                    title: t!("app.handover.new_title"),
                    note: Some(t!(
                        "app.handover.new_note",
                        branch = branch.unwrap_or_else(|| "HEAD".to_owned()),
                        id = id,
                        subject = base.subject
                    )),
                    fields: vec![
                        Field::new(t!("app.branch.name")).placeholder("task/login"),
                        Field::new(t!("app.worktree.path"))
                            .placeholder(t!("app.worktree.path_hint"))
                            .optional(),
                        Field::new(t!("app.handover.new_text")).optional(),
                    ],
                    toggles: Vec::new(),
                    submit: t!("app.common.create"),
                },
                window,
                cx,
                move |answers, _, cx| {
                    let name = answers.text(0).to_owned();
                    let path = answers
                        .optional(1)
                        .map_or_else(|| default_worktree_path(&root, &name), PathBuf::from);
                    let text = answers.optional(2).map(str::to_owned);
                    let base = base.id.clone();
                    run(&repo, Op::new("worktree.add"), cx, move |repo| {
                        repo.add_task_worktree(&path, &name, &base)?;
                        match text {
                            Some(text) => repo.reply_to_task(&name, None, &text).map(drop),
                            None => Ok(()),
                        }
                    });
                },
            );
        },
    );
}
