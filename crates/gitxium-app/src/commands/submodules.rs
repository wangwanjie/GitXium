//! Submodules: getting them, bringing them to the recorded commit, and seeing what a new pointer brings.

use gitxium_core::{
    model::DiffSource,
    submodule::{PointerChange, Submodule},
};
use gpui_kit::component::{menu::PopupMenu, notification::Notification};

use super::*;
use crate::{
    actions::{
        items, registry,
        target::{FileSource, Files, Object, Target},
    },
    format,
    impact::listed,
    views::listing,
};

/// No paths means all of them.
pub fn update_submodules(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run_network(repo, "submodule.update", cx, move |repo, cancel, progress| {
        repo.update_submodules(&paths, cancel, progress)
    });
}

pub fn init_submodules(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run(repo, Op::new("submodule.init"), cx, move |repo| {
        repo.init_submodules(&paths)
    });
}

pub fn sync_submodules(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    let op = Op {
        undoable: false,
        ..Op::new("submodule.sync")
    };
    run(repo, op, cx, move |repo| repo.sync_submodules(&paths));
}

/// What is checked out now compared with what is recorded.
pub fn show_submodule_commits(repo: &Entity<RepoState>, module: &Submodule, cx: &mut App) {
    show_pointers(repo, DiffSource::Unstaged, module.path.clone(), cx);
}

/// What the change of a submodule in a list of files means.
pub fn show_pointer_change(repo: &Entity<RepoState>, files: &Files, cx: &mut App) {
    let Some(file) = files.single() else {
        return;
    };
    let source = match &files.source {
        FileSource::Commit(id) | FileSource::Tree(id) => DiffSource::Commit { id: id.clone() },
        FileSource::Staged => DiffSource::Staged,
        FileSource::Unstaged | FileSource::Conflicts => DiffSource::Unstaged,
        FileSource::Worktree => DiffSource::Worktree,
    };
    show_pointers(repo, source, file.path.clone(), cx);
}

fn show_pointers(repo: &Entity<RepoState>, source: DiffSource, path: String, cx: &mut App) {
    let shown = path.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("repo.submodule.checking"), cx, move |repo, _, _| {
            let ends = repo.submodule_pointers(&source, &path)?;
            let change = repo.submodule_commits(&path, ends[0].as_deref(), ends[1].as_deref())?;
            Ok((ends, change))
        })
    });
    present_when(repo.clone(), work, cx, move |repo, (ends, change), window, cx| {
        if change.missing {
            windows::tell(repo, Notification::warning(t!("repo.submodule.missing")), cx);
            return;
        }
        let ends = ends.map(|end| end.map_or_else(|| "–".to_owned(), |id| format::short_id(&id).to_owned()));
        listing::open(
            t!("repo.submodule.commits_title", name = shown),
            Some(ends.join(" → ")),
            sections(&change),
            window,
            cx,
        );
    });
}

fn sections(change: &PointerChange) -> Vec<(String, Vec<String>)> {
    let lines = |commits: &[gitxium_core::publish::PushCommit], count: usize| {
        listed(
            commits
                .iter()
                .map(|commit| format!("{} {}", format::short_id(&commit.id), commit.subject)),
            count,
        )
    };
    vec![
        (
            t!("repo.submodule.added", count = change.added_count),
            lines(&change.added, change.added_count),
        ),
        (
            t!("repo.submodule.removed", count = change.removed_count),
            lines(&change.removed, change.removed_count),
        ),
    ]
}

/// The entry about a submodule for the menu of a file that is one.
pub fn with_submodule_item(menu: PopupMenu, target: &Target, cx: &App) -> PopupMenu {
    match &target.object {
        Object::Files(files) if files.single().is_some_and(|file| file.is_submodule) => {
            items(menu, &[&registry::POINTER_CHANGE], target, cx)
        }
        _ => menu,
    }
}
