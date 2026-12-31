//! Putting changes aside and taking them back. Stashes are named by ID, because their positions shift.

use gitxium_core::stash::{StashOptions, StashedFile};
use gpui_kit::AppContext as _;

use super::*;
use crate::dialogs;

pub fn stash(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    ask(repo, Vec::new(), window, cx);
}

/// Stashes only these files, whatever else is staged.
pub fn stash_files(repo: &Entity<RepoState>, paths: Vec<String>, window: &mut Window, cx: &mut App) {
    if !paths.is_empty() {
        ask(repo, paths, window, cx);
    }
}

fn ask(repo: &Entity<RepoState>, paths: Vec<String>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let everything = paths.is_empty();
    let mut toggles = vec![(t!("app.stash.keep_index"), false)];
    if everything {
        toggles.push((t!("app.stash.untracked"), true));
    }
    prompt(
        Prompt {
            title: if everything {
                t!("app.stash.title")
            } else {
                t!("app.stash.files_title", count = paths.len())
            },
            note: Some(t!("app.stash.note")),
            fields: vec![Field::new(t!("app.stash.message")).optional()],
            toggles,
            submit: t!("app.stash.submit"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let options = StashOptions {
                message: answers.optional(0).map(str::to_owned),
                keep_index: answers.toggle(0),
                include_untracked: answers.toggle(1),
                paths: paths.clone(),
            };
            run(&repo, Op::new("stash.push"), cx, move |repo| {
                repo.stash_with(&options)
            });
        },
    );
}

pub fn apply_stash(repo: &Entity<RepoState>, stash: &Stash, pop: bool, cx: &mut App) {
    let id = stash.id.clone();
    let name = if pop { "stash.pop" } else { "stash.apply" };
    run(repo, Op::new(name), cx, move |repo| repo.stash_apply_id(&id, pop));
}

/// Drops these as one step, which one undo takes back.
pub fn drop_stashes(repo: &Entity<RepoState>, stashes: &[Stash], cx: &mut App) {
    let ids: Vec<String> = stashes.iter().map(|stash| stash.id.clone()).collect();
    run(repo, Op::new("stash.drop"), cx, move |repo| {
        repo.stash_drop_ids(&ids)
    });
}

/// Starts a branch where the stash was made, which works even when it no longer fits here.
pub fn branch_from_stash(repo: &Entity<RepoState>, stash: &Stash, window: &mut Window, cx: &mut App) {
    let (repo, id) = (repo.clone(), stash.id.clone());
    prompt(
        Prompt {
            title: t!("app.stash.branch_title"),
            note: Some(t!("app.stash.branch_note")),
            fields: vec![Field::new(t!("app.branch.name"))],
            toggles: Vec::new(),
            submit: t!("app.common.create"),
        },
        window,
        cx,
        move |answers, _, cx| {
            let (id, name) = (id.clone(), answers.text(0).to_owned());
            run(&repo, Op::new("stash.branch"), cx, move |repo| {
                repo.stash_branch(&id, &name)
            });
        },
    );
}

/// Lists the files of a stash and takes the chosen one, leaving the stash as it is.
pub fn take_from_stash(repo: &Entity<RepoState>, stash: &Stash, _: &mut Window, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let (repo, id) = (repo.clone(), stash.id.clone());
    let wanted = id.clone();
    let files = cx.background_spawn(async move { core.stash_files(&wanted) });
    present_when(
        repo,
        async move { Some(files.await) },
        cx,
        |repo, files, window, cx| match files {
            Ok(files) => offer(repo, id, files, window, cx),
            Err(error) => dialogs::show_error(error, window, cx),
        },
    );
}

fn offer(repo: &Entity<RepoState>, id: String, files: Vec<StashedFile>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    choose(
        t!("app.stash.take_title"),
        t!("app.stash.take_note"),
        files.into_iter().map(|file| file.change.path).collect(),
        window,
        cx,
        move |path, _, cx| {
            let (id, path) = (id.clone(), path.to_owned());
            run(&repo, Op::new("stash.restore_file"), cx, move |repo| {
                repo.stash_restore_file(&id, &path)
            });
        },
    );
}
