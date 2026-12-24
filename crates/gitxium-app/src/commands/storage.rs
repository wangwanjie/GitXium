//! Cleaning old snapshots, after showing what can no longer be undone.

use gitxium_core::storage::CleaningPlan;
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;
use crate::format;

/// Offered numbers of latest operations to keep.
const KEEP: [usize; 4] = [500, 200, 50, 10];

/// Asks how much to keep, works out what that would lose, and cleans once that is confirmed.
pub fn clean_snapshots(repo: &Entity<RepoState>, operations: usize, window: &mut Window, cx: &mut App) {
    let options: Vec<(String, usize)> = KEEP
        .into_iter()
        .filter(|keep| *keep < operations)
        .map(|keep| (t!("app.storage.keep_latest", count = keep), keep))
        .collect();
    if options.is_empty() {
        window.push_notification(Notification::info(t!("app.storage.nothing")), cx);
        return;
    }
    let repo = repo.clone();
    let labels = options.iter().map(|(label, _)| label.clone()).collect();
    choose(
        t!("app.storage.clean_title"),
        t!("app.storage.keep_note"),
        labels,
        window,
        cx,
        move |chosen, window, cx| {
            if let Some((_, keep)) = options.iter().find(|(label, _)| label == chosen) {
                preview(&repo, *keep, window, cx);
            }
        },
    );
}

fn preview(repo: &Entity<RepoState>, keep: usize, window: &mut Window, cx: &mut App) {
    // Estimating sizes walks all snapshots, so it shows progress and can be cancelled
    let op = Op {
        quiet: true,
        ..Op::network("app.storage.checking")
    };
    let work = repo.update(cx, |state, cx| {
        state.run(op, cx, move |repo, cancel, _| repo.inspect_cleaning(keep, cancel))
    });
    let repo = repo.clone();
    window
        .spawn(cx, async move |cx| {
            let Some(plan) = work.await else {
                return;
            };
            let _ = cx.update(|window, cx| confirm_cleaning(&repo, plan, window, cx));
        })
        .detach();
}

fn confirm_cleaning(repo: &Entity<RepoState>, plan: CleaningPlan, window: &mut Window, cx: &mut App) {
    let Some(newest) = plan.newest else {
        window.push_notification(Notification::info(t!("app.storage.nothing")), cx);
        return;
    };
    let mut scope = vec![
        t!("app.storage.clean_count", count = plan.operations.len()),
        t!(
            "app.storage.clean_undoable",
            count = plan.undoable,
            time = format::date_time(newest)
        ),
    ];
    if plan.lost_commits > 0 {
        scope.push(t!("app.storage.clean_commits", count = plan.lost_commits));
    }
    scope.push(t!("app.storage.clean_checkpoints", count = plan.checkpoints));
    if let Some(size) = plan.size {
        scope.push(t!("app.storage.clean_size", size = format::bytes(size)));
    }
    let repo = repo.clone();
    confirm(
        Confirmation {
            title: t!("app.storage.clean_title"),
            effect: t!("app.storage.clean_effect", count = plan.keep),
            scope: scope.join("\n"),
            undo: t!("app.storage.clean_undo"),
            confirm: t!("app.storage.clean"),
        },
        window,
        cx,
        move |_, cx| {
            let plan = plan.clone();
            let op = Op {
                undoable: false,
                ..Op::new("snapshots.clean")
            };
            run(&repo, op, cx, move |repo| repo.clean_snapshots(&plan));
        },
    );
}
