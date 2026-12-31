//! Large files kept by Git LFS.

use super::*;
use crate::views::{
    lfs,
    sheet::{self, Part, Sheet},
};

pub fn show_lfs(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    lfs::open(repo, window, cx);
}

pub fn track_lfs(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.lfs.track"),
            parts: vec![
                Part::Note(t!("repo.lfs.track_note")),
                Part::text(t!("repo.lfs.pattern"), "", "*.psd, assets/**"),
                Part::toggle(t!("repo.lfs.lockable"), t!("repo.lfs.lockable_hint"), false),
            ],
            submit: t!("app.common.add"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let (patterns, lockable) = (split_list(entered.text(1)), entered.toggle(2));
            run(&repo, Op::new("lfs.track"), cx, move |repo| {
                repo.lfs_track(&patterns, lockable)
            });
        },
    );
}

pub fn untrack_lfs(repo: &Entity<RepoState>, pattern: String, cx: &mut App) {
    run(repo, Op::new("lfs.untrack"), cx, move |repo| {
        repo.lfs_untrack(std::slice::from_ref(&pattern))
    });
}

/// Downloads everything that is missing for the current version.
pub fn pull_lfs(repo: &Entity<RepoState>, cx: &mut App) {
    run_network(repo, "lfs.pull", cx, |repo, cancel, progress| {
        repo.lfs_pull(&[], cancel, progress)
    });
}

pub fn lock_lfs(repo: &Entity<RepoState>, path: String, cx: &mut App) {
    run_network(repo, "lfs.lock", cx, move |repo, cancel, _| {
        repo.lfs_lock(&path, cancel)
    });
}

/// Gives back a lock. That of somebody else is only broken after a question.
pub fn unlock_lfs(
    repo: &Entity<RepoState>,
    lock: &gitxium_core::lfs::LfsLock,
    window: &mut Window,
    cx: &mut App,
) {
    let (repo, id, force) = (repo.clone(), lock.id.clone(), lock.ours != Some(true));
    let unlock = move |cx: &mut App| {
        let id = id.clone();
        run_network(&repo, "lfs.unlock", cx, move |repo, cancel, _| {
            repo.lfs_unlock(&id, force, cancel)
        });
    };
    if !force {
        unlock(cx);
        return;
    }
    confirm(
        Confirmation {
            title: t!("repo.lfs.break_title", name = lock.path),
            effect: t!("repo.lfs.break_effect", name = lock.owner),
            scope: lock.path.clone(),
            undo: t!("app.confirm.remote_not_undoable"),
            confirm: t!("repo.lfs.unlock"),
        },
        window,
        cx,
        move |_, cx| unlock(cx),
    );
}
