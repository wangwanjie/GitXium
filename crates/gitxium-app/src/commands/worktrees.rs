//! Adding, moving and removing worktrees. What would go away with one is shown first.

use gitxium_core::{
    model::Worktree,
    worktree::{CarryChoice, NewWorktree, RemovalBlocker, WorktreeRemoval, WorktreeStart},
};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;
use crate::views::sheet::{self, Check, Part, Sheet};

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

/// Asks what to check out where, and which ignored folders to take along.
pub fn add_worktree(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("app.worktree.checking"), cx, |repo, _, _| {
            let parent = repo.root().parent().unwrap_or(repo.root()).to_owned();
            repo.carry_choice(&parent)
        })
    });
    present_when(repo.clone(), work, cx, ask_worktree);
}

fn ask_worktree(repo: &Entity<RepoState>, choice: CarryChoice, window: &mut Window, cx: &mut App) {
    let root = repo.read(cx).path();
    let repo = repo.clone();
    let mut parts = vec![
        Part::Note(t!("app.worktree.add_note")),
        Part::Choice {
            label: t!("repo.worktree.start"),
            options: vec![
                (t!("app.worktree.new_branch"), t!("repo.worktree.new_branch_hint")),
                (t!("repo.worktree.existing"), t!("repo.worktree.existing_hint")),
                (t!("repo.worktree.detached"), t!("repo.worktree.detached_hint")),
            ],
            selected: 0,
        },
        Part::text(t!("repo.worktree.what"), "", "feature/login"),
        Part::optional_text(t!("app.worktree.path"), "", t!("app.worktree.path_hint")),
    ];
    let carry = parts.len();
    if !choice.entries.is_empty() {
        let blocked = choice
            .unsupported
            .as_ref()
            .map(|reason| t!("repo.worktree.cannot_share", reason = reason));
        parts.push(Part::Checks {
            label: t!("repo.worktree.carry"),
            items: choice
                .entries
                .iter()
                .map(|entry| Check {
                    label: entry.clone(),
                    blocked: blocked.clone(),
                    ..Check::default()
                })
                .collect(),
            required: false,
        });
        parts.push(Part::Note(t!("repo.worktree.carry_note")));
    }
    sheet::open(
        Sheet {
            title: t!("app.worktree.add_title"),
            parts,
            submit: t!("app.common.create"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let what = entered.text(2).to_owned();
            let path = entered
                .given(3)
                .map_or_else(|| default_worktree_path(&root, &what), PathBuf::from);
            let new = NewWorktree {
                path,
                start: match entered.choice(1) {
                    0 => WorktreeStart::NewBranch {
                        name: what,
                        start: None,
                    },
                    1 => WorktreeStart::Branch(what),
                    _ => WorktreeStart::Detached(what),
                },
                carry: entered
                    .checks(carry)
                    .iter()
                    .filter_map(|ix| choice.entries.get(*ix).cloned())
                    .collect(),
            };
            create(&repo, new, cx);
        },
    );
}

fn create(repo: &Entity<RepoState>, new: NewWorktree, cx: &mut App) {
    let op = Op {
        long: !new.carry.is_empty(),
        ..Op::new("worktree.add")
    };
    let work = repo.update(cx, |state, cx| {
        state.run(op, cx, move |repo, cancel, progress| {
            repo.add_worktree_with(&new, cancel, progress)
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let failed = work.await.map(|carried| carried.failed).unwrap_or_default();
        if !failed.is_empty() {
            let names: Vec<_> = failed
                .iter()
                .map(|(name, reason)| format!("{name}: {reason}"))
                .collect();
            let notice = Notification::warning(t!("repo.worktree.not_carried", names = names.join("\n")));
            cx.update(|cx| windows::tell(&repo, notice.autohide(false), cx));
        }
    })
    .detach();
}

pub fn move_worktree(repo: &Entity<RepoState>, worktree: &Worktree, window: &mut Window, cx: &mut App) {
    let from = worktree.path.clone();
    let shown = windows::all(cx).iter().flat_map(|window| &window.tabs);
    if shown.into_iter().any(|tab| tab.path == from || tab.key == from) {
        let notice = Notification::warning(t!("repo.worktree.close_first", path = from.display()));
        windows::tell(repo, notice, cx);
        return;
    }
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.worktree.move"),
            parts: vec![
                Part::Note(t!("repo.worktree.move_note")),
                Part::text(t!("app.worktree.path"), from.display().to_string(), ""),
            ],
            submit: t!("repo.worktree.move"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let (from, to) = (from.clone(), PathBuf::from(entered.text(1)));
            run(&repo, Op::new("worktree.move"), cx, move |repo| {
                repo.move_worktree(&from, &to)
            });
        },
    );
}

/// For steps that change nothing undo could take back.
fn plain(name: &'static str) -> Op {
    Op {
        undoable: false,
        ..Op::new(name)
    }
}

pub fn lock_worktree(repo: &Entity<RepoState>, worktree: &Worktree, window: &mut Window, cx: &mut App) {
    let (repo, path) = (repo.clone(), worktree.path.clone());
    sheet::open(
        Sheet {
            title: t!("repo.worktree.lock"),
            parts: vec![
                Part::Note(t!("repo.worktree.lock_note")),
                Part::optional_text(t!("repo.worktree.reason"), "", ""),
            ],
            submit: t!("repo.worktree.lock"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let (path, reason) = (path.clone(), entered.given(1));
            run(&repo, plain("worktree.lock"), cx, move |repo| {
                repo.lock_worktree(&path, reason.as_deref())
            });
        },
    );
}

pub fn unlock_worktree(repo: &Entity<RepoState>, worktree: &Worktree, cx: &mut App) {
    let path = worktree.path.clone();
    run(repo, plain("worktree.unlock"), cx, move |repo| {
        repo.unlock_worktree(&path)
    });
}

pub fn detach_worktree(repo: &Entity<RepoState>, worktree: &Worktree, cx: &mut App) {
    let path = worktree.path.clone();
    // Recorded in the worktree it happens in, so only there it can be undone
    let op = Op {
        undoable: repo.read(cx).path() == path,
        ..Op::new("checkout.detached")
    };
    run(repo, op, cx, move |repo| repo.detach_worktree(&path));
}

/// Reconnects a worktree whose folder was moved by hand.
pub fn repair_worktrees(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.worktree.repair"),
            parts: vec![
                Part::Note(t!("repo.worktree.repair_note")),
                Part::optional_text(t!("repo.worktree.moved_to"), "", ""),
            ],
            submit: t!("repo.worktree.repair"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let moved: Vec<PathBuf> = entered.given(1).map(PathBuf::from).into_iter().collect();
            run(&repo, plain("worktree.repair"), cx, move |repo| {
                repo.repair_worktrees(&moved)
            });
        },
    );
}

/// Forgets worktrees whose folder is gone.
pub fn prune_worktrees(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("app.worktree.checking"), cx, |repo, _, _| {
            repo.stale_worktrees()
        })
    });
    present_when(repo.clone(), work, cx, |repo, stale, window, cx| {
        if stale.is_empty() {
            windows::tell(repo, Notification::info(t!("repo.worktree.nothing_stale")), cx);
            return;
        }
        let names: Vec<_> = stale.iter().map(|path| path.display().to_string()).collect();
        let repo = repo.clone();
        confirm(
            Confirmation {
                title: sheet::without_dots(t!("repo.worktree.prune")),
                effect: t!("repo.worktree.prune_effect"),
                scope: names.join("\n"),
                undo: t!("app.impact.undoable"),
                confirm: t!("app.common.remove"),
            },
            window,
            cx,
            move |_, cx| {
                let stale = stale.clone();
                run(&repo, Op::new("worktree.prune"), cx, move |repo| {
                    repo.prune_worktrees(&stale)
                });
            },
        );
    });
}
