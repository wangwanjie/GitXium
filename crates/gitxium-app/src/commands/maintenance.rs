//! Tidying up the object store on request.

use gitxium_core::maintenance::{MaintenanceReport, MaintenanceTask};
use gpui_kit::component::notification::Notification;

use super::*;
use crate::{
    format,
    views::sheet::{self, Part, Sheet},
};

pub fn maintain(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let options = MaintenanceTask::ALL
        .into_iter()
        .map(|task| match task {
            MaintenanceTask::CollectGarbage => (t!("repo.maintenance.gc"), t!("repo.maintenance.gc_hint")),
            MaintenanceTask::Repack => (t!("repo.maintenance.repack"), t!("repo.maintenance.repack_hint")),
            MaintenanceTask::CommitGraph => (t!("repo.maintenance.graph"), t!("repo.maintenance.graph_hint")),
            MaintenanceTask::PackRefs => (t!("repo.maintenance.refs"), t!("repo.maintenance.refs_hint")),
        })
        .collect();
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.maintenance.title"),
            parts: vec![
                Part::Note(t!("repo.maintenance.note")),
                Part::Choice {
                    label: t!("repo.maintenance.task"),
                    options,
                    selected: 0,
                },
            ],
            submit: t!("repo.maintenance.run"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let task = MaintenanceTask::ALL[entered.choice(1).min(MaintenanceTask::ALL.len() - 1)];
            start(&repo, task, cx);
        },
    );
}

fn start(repo: &Entity<RepoState>, task: MaintenanceTask, cx: &mut App) {
    if repo.read(cx).is_busy() {
        return;
    }
    let op = Op {
        // The report below says more than "done"
        quiet: true,
        ..Op::network(match task {
            MaintenanceTask::CollectGarbage => "maintenance.gc",
            MaintenanceTask::Repack => "maintenance.repack",
            MaintenanceTask::CommitGraph => "maintenance.commit_graph",
            MaintenanceTask::PackRefs => "maintenance.pack_refs",
        })
    };
    let work = repo.update(cx, |state, cx| {
        state.run(op, cx, move |repo, cancel, progress| {
            repo.maintain(task, cancel, progress)
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        if let Some(report) = work.await {
            cx.update(|cx| windows::tell(&repo, Notification::success(describe(&report)), cx));
        }
    })
    .detach();
}

fn describe(report: &MaintenanceReport) -> String {
    t!(
        "repo.maintenance.done",
        before = format::bytes(report.before.size()),
        after = format::bytes(report.after.size()),
        packs = report.after.packs,
        loose = report.after.loose
    )
}
