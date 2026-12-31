//! The question when the branch on the remote was replaced by another version.

use gitxium_core::{
    rewritten::Rewritten,
    sync::{Commits, SyncPlan, SyncState},
};
use gpui_kit::component::notification::Notification;

use super::{
    carry::tell_conflicts,
    sync::{PLANNING, ask_how, present_upload, step, subjects},
    *,
};
use crate::impact::{Question, Run, ask};

fn counted(commits: &Commits) -> Vec<String> {
    let mut lines = vec![t!("app.sync.count", count = commits.count)];
    lines.extend(subjects(commits));
    lines
}

/// What the former version had and the new one lacks.
fn missing(rewritten: &Rewritten) -> Vec<String> {
    match &rewritten.dropped {
        None => vec![t!("branch_sync.rewritten.many", count = rewritten.replaced)],
        Some(dropped) if dropped.count == 0 => vec![t!("branch_sync.rewritten.nothing_missing")],
        Some(dropped) => counted(dropped),
    }
}

/// Explains what happened, tells the user's own commits from the others, and recommends to build on the new version.
pub(super) fn ask_about_rewritten(
    repo: &Entity<RepoState>,
    plan: SyncPlan,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(rewritten) = &plan.rewritten else {
        return;
    };
    let target = plan.target.clone().unwrap_or_default();
    let own = rewritten.own.count;
    let mut effect = vec![if own > 0 {
        t!("branch_sync.rewritten.effect", name = target, count = own)
    } else {
        t!("branch_sync.rewritten.effect_none", name = target)
    }];
    if rewritten.own_merges > 0 {
        effect.push(t!("branch_sync.rewritten.merges", count = rewritten.own_merges));
    }
    if repo.read(cx).change_count() > 0 {
        effect.push(t!("branch_sync.rewritten.uncommitted"));
    }
    let facts = vec![
        (
            t!("branch_sync.rewritten.label_what"),
            vec![t!("branch_sync.rewritten.what", name = target)],
        ),
        (
            t!("branch_sync.rewritten.label_own"),
            if own > 0 {
                counted(&rewritten.own)
            } else {
                vec![t!("branch_sync.rewritten.no_own")]
            },
        ),
        (t!("branch_sync.rewritten.label_missing"), missing(rewritten)),
        (t!("app.confirm.effect"), effect),
        (t!("app.confirm.undo"), vec![t!("app.impact.undoable")]),
    ];
    let confirm = if own > 0 {
        t!("branch_sync.rewritten.take", count = own)
    } else {
        t!("branch_sync.rewritten.take_none")
    };
    let other: Run = {
        let (repo, plan) = (repo.clone(), plan.clone());
        std::rc::Rc::new(move |window, cx| {
            if plan.state == SyncState::Ahead {
                present_upload(&repo, plan.clone(), cx);
            } else {
                ask_how(&repo, plan.clone(), window, cx);
            }
        })
    };
    let repo = repo.clone();
    ask(
        Question {
            title: t!("branch_sync.rewritten.title", name = target),
            facts,
            confirm,
            danger: false,
            blocked: false,
            other: Some((t!("branch_sync.rewritten.other"), other)),
        },
        window,
        cx,
        move |_, cx| take_new(&repo, plan.clone(), cx),
    );
}

fn take_new(repo: &Entity<RepoState>, plan: SyncPlan, cx: &mut App) {
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let taken = step(&repo, Op::new("sync.take_new"), cx, move |repo, _, _| {
            repo.sync_take_new(&plan)
        })
        .await?;
        if taken.stash.is_some() {
            cx.update(|cx| {
                if taken.conflicts.is_empty() {
                    let text = t!("branch_sync.rewritten.kept_aside");
                    windows::tell(&repo, Notification::warning(text).autohide(false), cx);
                } else {
                    tell_conflicts(&repo, taken.conflicts.len(), cx);
                }
            });
            return None;
        }
        let plan = step(&repo, Op::quiet(PLANNING), cx, |repo, _, _| repo.sync_plan(None)).await?;
        if plan.state == SyncState::Ahead {
            cx.update(|cx| present_upload(&repo, plan, cx));
        }
        Some(())
    })
    .detach();
}
