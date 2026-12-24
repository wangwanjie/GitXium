//! Removing worktrees, after showing what would go away with them.

use gitxium_core::{
    model::Worktree,
    worktree::{RemovalBlocker, WorktreeRemoval},
};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;

/// Ignored files and folders a confirmation names before it only counts the rest.
const MAX_NAMED: usize = 6;

/// Examines a worktree and asks before removing it. When something speaks against it, only the reason is shown.
pub fn remove_worktree(repo: &Entity<RepoState>, worktree: &Worktree, _: &mut Window, cx: &mut App) {
    let path = worktree.path.clone();
    let shown = windows::all(cx).iter().flat_map(|window| &window.tabs);
    if shown.into_iter().any(|tab| tab.path == path || tab.key == path) {
        // Its tab would be left without a folder, and with it whatever is not saved there
        let notice = Notification::warning(t!("app.worktree.still_open", path = path.display()));
        windows::tell(repo, notice, cx);
        return;
    }
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("app.worktree.checking"), cx, move |repo, _, _| {
            repo.inspect_worktree_removal(&path)
        })
    });
    present_when(repo.clone(), work, cx, confirm_removal);
}

fn confirm_removal(repo: &Entity<RepoState>, plan: WorktreeRemoval, window: &mut Window, cx: &mut App) {
    if let Some(blocker) = &plan.blocker {
        let title = t!("app.worktree.not_removed");
        window.push_notification(
            Notification::warning(explain(blocker))
                .title(title)
                .autohide(false),
            cx,
        );
        return;
    }
    let mut scope = vec![];
    if plan.folder {
        scope.push(t!("app.worktree.remove_scope"));
    }
    if !plan.ignored.is_empty() {
        let mut names = plan
            .ignored
            .iter()
            .take(MAX_NAMED)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        if plan.ignored.len() > MAX_NAMED {
            names.push_str(" …");
        }
        scope.push(t!("app.worktree.remove_ignored", names = names));
    }
    if plan.lonely_commits > 0 {
        scope.push(t!("app.worktree.remove_lonely", count = plan.lonely_commits));
    }
    if scope.is_empty() {
        scope.push(t!("app.worktree.remove_record"));
    }
    let repo = repo.clone();
    confirm(
        Confirmation {
            title: t!("app.worktree.remove_title"),
            effect: if plan.folder {
                t!("app.worktree.remove_effect", path = plan.path.display())
            } else {
                t!("app.worktree.remove_missing", path = plan.path.display())
            },
            scope: scope.join("\n"),
            undo: if plan.recoverable {
                t!("app.worktree.remove_undo")
            } else {
                t!("app.worktree.remove_final")
            },
            confirm: t!("app.common.remove"),
        },
        window,
        cx,
        move |_, cx| {
            let plan = plan.clone();
            run(
                &repo,
                Op {
                    undoable: plan.recoverable,
                    ..Op::new("worktree.remove")
                },
                cx,
                move |repo| repo.remove_worktree_planned(&plan),
            );
        },
    );
}

fn explain(blocker: &RemovalBlocker) -> String {
    match blocker {
        RemovalBlocker::Main => t!("app.worktree.blocked.main"),
        RemovalBlocker::Current => t!("app.worktree.blocked.current"),
        RemovalBlocker::Locked => t!("app.worktree.blocked.locked"),
        RemovalBlocker::Ongoing => t!("app.worktree.blocked.ongoing"),
        RemovalBlocker::GitRunning => t!("app.worktree.blocked.git_running"),
        RemovalBlocker::Changed { count } => t!("app.worktree.blocked.changed", count = count),
        RemovalBlocker::Unknown => t!("app.worktree.blocked.unknown"),
    }
}
