//! Repository commands shared by the toolbar, sidebar, menus, palette and both modes.
//! Undoable commands run at once and offer "undo"; only the rest ask first.

mod publish;
mod refs;

use std::path::PathBuf;

use gitxium_core::{
    ErrorCode, Repository, Result,
    commit::ResetMode,
    integrate::MergeMode,
    model::{Actor, RefInfo, RefKind, Stash, Worktree},
    remote::{Progress, PullMode, PushOptions},
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{App, Entity, PathPromptOptions, Window};

use crate::{
    dialogs::{Confirmation, Field, Prompt, choose, confirm, prompt},
    state::{Op, RepoState},
    views::journal,
};

pub use publish::*;
pub use refs::*;

/// Entries read to find the operation to undo; it is almost always among the first few.
const UNDO_LOOKUP: usize = 100;

/// Runs work whose result only matters as success or failure.
pub fn run(
    repo: &Entity<RepoState>,
    op: Op,
    cx: &mut App,
    work: impl FnOnce(&Repository) -> Result<()> + Send + 'static,
) {
    repo.update(cx, |state, cx| {
        state.run(op, cx, |repo, _, _| work(repo)).detach()
    });
}

fn run_network(
    repo: &Entity<RepoState>,
    name: &'static str,
    cx: &mut App,
    work: impl FnOnce(&Repository, &Cancel, &mut (dyn FnMut(Progress) + Send)) -> Result<()> + Send + 'static,
) {
    repo.update(cx, |state, cx| {
        // A second click while syncing must not queue another round trip
        if !state.is_busy() {
            state.run(Op::network(name), cx, work).detach();
        }
    });
}

// ---- Synchronization ----

/// Fetches, integrates remote commits and pushes local ones, in that order.
pub fn sync(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    if remote_names(repo, cx).is_some_and(|names| names.is_empty()) {
        add_remote(repo, true, window, cx);
        return;
    }
    with_push_remote(repo, window, cx, |repo, remote, _, cx| {
        run_network(repo, "app.command.sync", cx, move |repo, cancel, progress| {
            sync_now(repo, remote, cancel, progress)
        });
    });
}

/// `remote` is where a branch without an upstream is published.
fn sync_now(
    repo: &Repository,
    remote: Option<String>,
    cancel: &Cancel,
    progress: &mut (dyn FnMut(Progress) + Send),
) -> Result<()> {
    repo.fetch(None, cancel, progress)?;
    let status = repo.status()?;
    if status.behind > 0 {
        // Diverged branches are merged: unlike rebasing, that never rewrites what the user already saved
        let mode = if status.ahead > 0 {
            PullMode::Merge
        } else {
            PullMode::FastForward
        };
        repo.pull(mode, cancel, progress)?;
    }
    let status = repo.status()?;
    let publish = status.upstream.is_none() && status.branch.is_some() && status.head.is_some();
    if status.ahead > 0 || publish {
        let options = PushOptions {
            remote,
            ..PushOptions::default()
        };
        repo.push(&options, cancel, progress)?;
    }
    Ok(())
}

/// Fetches one remote, or all of them. A name that no longer exists is an error, never "all".
pub fn fetch(repo: &Entity<RepoState>, remote: Option<String>, window: &mut Window, cx: &mut App) {
    if remote_names(repo, cx).is_some_and(|names| names.is_empty()) {
        add_remote(repo, false, window, cx);
        return;
    }
    run_network(repo, "fetch", cx, move |repo, cancel, progress| {
        repo.fetch(remote.as_deref(), cancel, progress)
    });
}

pub fn pull(repo: &Entity<RepoState>, mode: PullMode, cx: &mut App) {
    run_network(repo, "pull", cx, move |repo, cancel, progress| {
        repo.pull(mode, cancel, progress)
    });
}

/// Asks for a remote. With `then_sync`, the first synchronization follows immediately.
pub fn add_remote(repo: &Entity<RepoState>, then_sync: bool, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let first = repo
        .read(cx)
        .remotes
        .value
        .as_ref()
        .is_none_or(|remotes| remotes.is_empty());
    prompt(
        Prompt {
            title: t!("app.remote.add_title"),
            note: then_sync.then(|| t!("app.remote.add_note")),
            fields: vec![
                Field::new(t!("app.remote.url")).placeholder("https://example.com/team/project.git"),
                Field::new(t!("app.remote.name")).value(if first { "origin" } else { "" }),
            ],
            toggles: Vec::new(),
            submit: if then_sync {
                t!("app.remote.add_and_sync")
            } else {
                t!("app.common.add")
            },
        },
        window,
        cx,
        move |answers, _, cx| {
            let (url, name) = (answers.text(0).to_owned(), answers.text(1).to_owned());
            if then_sync {
                run_network(&repo, "app.command.sync", cx, move |repo, cancel, progress| {
                    repo.add_remote(&name, &url)?;
                    sync_now(repo, Some(name), cancel, progress)
                });
            } else {
                run(&repo, Op::new("remote.add"), cx, move |repo| {
                    repo.add_remote(&name, &url)
                });
            }
        },
    );
}

pub fn edit_remote(repo: &Entity<RepoState>, name: String, url: String, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.remote.edit_title", name = name),
            note: None,
            fields: vec![Field::new(t!("app.remote.url")).value(url)],
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (name, url) = (name.clone(), answers.text(0).to_owned());
            run(&repo, Op::new("remote.set_url"), cx, move |repo| {
                repo.set_remote_url(&name, &url)
            });
        },
    );
}

pub fn remove_remote(repo: &Entity<RepoState>, name: String, window: &mut Window, cx: &mut App) {
    let count = repo.read(cx).refs.value.as_ref().map_or(0, |refs| {
        let prefix = format!("{name}/");
        refs.of_kind(RefKind::RemoteBranch)
            .filter(|info| info.name.starts_with(&prefix))
            .count()
    });
    let repo = repo.clone();
    confirm(
        Confirmation {
            title: t!("app.remote.remove_title", name = name),
            effect: t!("app.remote.remove_effect"),
            scope: t!("app.remote.remove_scope", count = count),
            undo: t!("app.remote.remove_undo"),
            confirm: t!("app.common.remove"),
        },
        window,
        cx,
        move |_, cx| {
            let name = name.clone();
            run(&repo, Op::new("remote.remove"), cx, move |repo| {
                repo.remove_remote(&name)
            });
        },
    );
}

// ---- Integrating commits ----

pub fn merge(repo: &Entity<RepoState>, revision: String, mode: MergeMode, cx: &mut App) {
    run(repo, Op::new("merge"), cx, move |repo| {
        repo.merge(&revision, mode)
    });
}

pub fn rebase(repo: &Entity<RepoState>, onto: String, cx: &mut App) {
    run(repo, Op::new("rebase"), cx, move |repo| repo.rebase(&onto));
}

pub fn cherry_pick(repo: &Entity<RepoState>, commits: Vec<String>, cx: &mut App) {
    run(repo, Op::new("cherry_pick"), cx, move |repo| {
        repo.cherry_pick(&commits)
    });
}

pub fn revert(repo: &Entity<RepoState>, commits: Vec<String>, cx: &mut App) {
    run(repo, Op::new("revert"), cx, move |repo| repo.revert(&commits));
}

pub fn reset(repo: &Entity<RepoState>, id: String, mode: ResetMode, cx: &mut App) {
    run(repo, Op::new("reset"), cx, move |repo| repo.reset(&id, mode));
}

/// Undoable, but it throws away work in progress, so it says first how much.
pub fn confirm_hard_reset(repo: &Entity<RepoState>, id: String, window: &mut Window, cx: &mut App) {
    let state = repo.read(cx);
    let changes = state.change_count();
    let branch = state
        .status()
        .and_then(|status| status.branch.clone())
        .unwrap_or_else(|| "HEAD".into());
    let short = crate::format::short_id(&id).to_owned();
    let repo = repo.clone();
    confirm(
        Confirmation {
            title: t!("app.reset.title", name = short),
            effect: t!("app.reset.effect", branch = branch, name = short),
            scope: t!("app.reset.scope", count = changes),
            undo: t!("app.reset.undo"),
            confirm: t!("app.reset.confirm"),
        },
        window,
        cx,
        move |_, cx| reset(&repo, id.clone(), ResetMode::Hard, cx),
    );
}

pub fn restore_version(repo: &Entity<RepoState>, id: String, cx: &mut App) {
    run(repo, Op::new("restore_version"), cx, move |repo| {
        repo.restore_version(&id)
    });
}

pub fn continue_ongoing(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("continue"), cx, Repository::continue_ongoing);
}

pub fn skip_ongoing(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("skip"), cx, Repository::skip_ongoing);
}

pub fn abort_ongoing(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("abort"), cx, Repository::abort_ongoing);
}

// ---- Files ----

pub fn stage(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run(repo, Op::quiet("stage"), cx, move |repo| repo.stage(&paths));
}

pub fn unstage(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run(repo, Op::quiet("unstage"), cx, move |repo| repo.unstage(&paths));
}

/// Discarding is recoverable from the snapshot, so it runs at once and the notification offers undo.
pub fn discard(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    run(repo, Op::new("discard"), cx, move |repo| repo.discard(&paths));
}

/// Simple mode has no index, so "discard" also covers files someone else staged.
pub fn discard_everything(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    run(repo, Op::new("discard"), cx, move |repo| {
        let status = repo.status()?;
        let staged: Vec<String> = status
            .staged
            .iter()
            .flat_map(|file| file.old_path.iter().chain([&file.path]))
            .filter(|path| paths.contains(path))
            .cloned()
            .collect();
        if !staged.is_empty() {
            repo.unstage(&staged)?;
        }
        repo.discard(&paths)
    });
}

pub fn stash(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.stash.title"),
            note: Some(t!("app.stash.note")),
            fields: vec![Field::new(t!("app.stash.message")).optional()],
            toggles: vec![(t!("app.stash.untracked"), true)],
            submit: t!("app.stash.submit"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (message, untracked) = (answers.optional(0).map(str::to_owned), answers.toggle(0));
            run(&repo, Op::new("stash.push"), cx, move |repo| {
                repo.stash_push(message.as_deref(), untracked)
            });
        },
    );
}

pub fn apply_stash(repo: &Entity<RepoState>, stash: &Stash, pop: bool, cx: &mut App) {
    let id = stash.id.clone();
    let name = if pop { "stash.pop" } else { "stash.apply" };
    run(repo, Op::new(name), cx, move |repo| {
        repo.stash_apply(stash_index(repo, &id)?, pop)
    });
}

pub fn drop_stash(repo: &Entity<RepoState>, stash: &Stash, cx: &mut App) {
    let id = stash.id.clone();
    run(repo, Op::new("stash.drop"), cx, move |repo| {
        repo.stash_drop(stash_index(repo, &id)?)
    });
}

/// Stash indices shift whenever another program adds one, so the entry is looked up again by ID.
fn stash_index(repo: &Repository, id: &str) -> Result<usize> {
    repo.stashes()?
        .iter()
        .find(|stash| stash.id == id)
        .map(|stash| stash.index)
        .ok_or_else(|| gitxium_core::GitError::new(ErrorCode::NotFound, "the stash no longer exists"))
}

// ---- Journal ----

pub fn undo(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("undo"), cx, |repo| repo.undo().map(drop));
}

/// Undoes at once what the user did here. Work of an agent or of the command line may come as a surprise,
/// so that names what would be taken back first.
pub fn ask_undo(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let state = repo.read(cx);
    let entries = state.journal.value.clone().unwrap_or_default();
    let Some(entry) = journal::next_undo(&entries).filter(|entry| entry.actor != Actor::User) else {
        undo(repo, cx);
        return;
    };
    let name = crate::format::action(&entry.action, cx);
    let path = state.path();
    let folder = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let (repo, expected) = (repo.clone(), entry.id.clone());
    confirm(
        Confirmation {
            title: t!("app.undo.foreign_title", name = name),
            effect: t!(
                "app.undo.foreign_effect",
                actor = journal::actor_name(entry.actor),
                time = crate::format::relative(entry.time)
            ),
            scope: format!("{folder} · {}", entry.target),
            undo: t!("app.undo.foreign_undo"),
            confirm: t!("app.common.undo"),
        },
        window,
        cx,
        move |_, cx| {
            let expected = expected.clone();
            run(&repo, Op::new("undo"), cx, move |repo| {
                // Something newer would be undone instead of what was agreed to
                let entries = repo.journal(UNDO_LOOKUP)?;
                if journal::next_undo(&entries).map(|entry| &entry.id) != Some(&expected) {
                    return Err(gitxium_core::GitError::stale("the operation to undo"));
                }
                repo.undo().map(drop)
            });
        },
    );
}

pub fn redo(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("redo"), cx, |repo| repo.redo().map(drop));
}

pub fn restore_snapshot(repo: &Entity<RepoState>, id: String, cx: &mut App) {
    run(repo, Op::new("restore"), cx, move |repo| {
        repo.restore_snapshot(&id).map(drop)
    });
}

pub fn create_checkpoint(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.checkpoint.title"),
            note: Some(t!("app.checkpoint.note")),
            fields: vec![Field::new(t!("app.checkpoint.name")).value(t!("app.checkpoint.default_name"))],
            toggles: Vec::new(),
            submit: t!("app.common.save"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let name = answers.text(0).to_owned();
            run(&repo, Op::new("checkpoint"), cx, move |repo| {
                repo.checkpoint(&name).map(drop)
            });
        },
    );
}

// ---- Worktrees ----

pub fn add_worktree(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let state = repo.read(cx);
    let root = state.path();
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.worktree.add_title"),
            note: Some(t!("app.worktree.add_note")),
            fields: vec![
                Field::new(t!("app.branch.name")).placeholder("feature/login"),
                Field::new(t!("app.worktree.path"))
                    .placeholder(t!("app.worktree.path_hint"))
                    .optional(),
            ],
            toggles: vec![(t!("app.worktree.new_branch"), true)],
            submit: t!("app.common.create"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (branch, create) = (answers.text(0).to_owned(), answers.toggle(0));
            let path = answers
                .optional(1)
                .map_or_else(|| default_worktree_path(&root, &branch), PathBuf::from);
            run(&repo, Op::new("worktree.add"), cx, move |repo| {
                repo.add_worktree(&path, &branch, create)
            });
        },
    );
}

/// A sibling folder such as `project-feature-login`, outside the repository so it never shows as untracked.
fn default_worktree_path(root: &std::path::Path, branch: &str) -> PathBuf {
    let name = root
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    root.with_file_name(format!("{name}-{}", branch.replace(['/', '\\', ':'], "-")))
}

pub fn remove_worktree(repo: &Entity<RepoState>, worktree: &Worktree, window: &mut Window, cx: &mut App) {
    let (repo, path) = (repo.clone(), worktree.path.clone());
    confirm(
        Confirmation {
            title: t!("app.worktree.remove_title"),
            effect: t!("app.worktree.remove_effect", path = path.display()),
            scope: t!("app.worktree.remove_scope"),
            undo: t!("app.worktree.remove_undo"),
            confirm: t!("app.common.remove"),
        },
        window,
        cx,
        move |_, cx| {
            let path = path.clone();
            // Without force, Git itself refuses when the worktree has unsaved changes
            run(&repo, Op::new("worktree.remove"), cx, move |repo| {
                repo.remove_worktree(&path, false)
            });
        },
    );
}

/// Asks the system for one folder; `None` when cancelled or the picker is unavailable.
pub async fn pick_folder(title: String, cx: &mut gpui_kit::AsyncApp) -> Option<PathBuf> {
    let picked = cx.update(|cx| {
        cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(title.into()),
        })
    });
    picked.await.ok()?.ok()??.into_iter().next()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn worktrees_default_to_a_sibling_folder() {
        assert_eq!(
            super::default_worktree_path(Path::new("/work/app"), "feature/login"),
            Path::new("/work/app-feature-login")
        );
    }
}
