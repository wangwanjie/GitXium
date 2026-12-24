//! Opening places inside the workspace from menus, which only know the repository. They change nothing.

use super::*;
use crate::{
    state::RepoEvent,
    views::preview::{Items, PreviewList},
};

/// Handled by the workspace that shows the repository.
#[derive(Clone)]
pub enum Navigate {
    Preview(PreviewList),
}

fn navigate(repo: &Entity<RepoState>, target: Navigate, cx: &mut App) {
    repo.update(cx, |_, cx| cx.emit(RepoEvent::Navigate(target)));
}

pub fn preview(repo: &Entity<RepoState>, list: PreviewList, cx: &mut App) {
    navigate(repo, Navigate::Preview(list), cx);
}

/// `id` is a commit, branch or tag.
pub fn preview_commit(repo: &Entity<RepoState>, id: String, cx: &mut App) {
    preview(repo, PreviewList::Commits(Items::one(id)), cx);
}

pub fn preview_stash(repo: &Entity<RepoState>, stash: &Stash, cx: &mut App) {
    preview(repo, PreviewList::Stash(stash.id.clone()), cx);
}
