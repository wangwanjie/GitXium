//! Opening places inside the workspace from menus, which only know the repository. They change nothing.

use gitxium_core::{compare::CompareSide, line_history::LineHistoryQuery};

use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    actions::target::Object,
    state::{RepoEvent, filter::SavedFilter},
    views::preview::{Items, PreviewList},
};

/// Handled by the workspace that shows the repository.
#[derive(Clone)]
pub enum Navigate {
    Preview(PreviewList),
    Compare(CompareEnd, CompareEnd),
    /// The history, searched as saved.
    Search(SavedFilter),
    /// Full name of a ref, or `HEAD`.
    Reflog(String),
    Lines(LineHistoryQuery),
}

/// One side of a comparison and what to call it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompareEnd {
    pub side: CompareSide,
    pub label: String,
}

impl CompareEnd {
    pub fn of(object: &Object) -> Option<Self> {
        match object {
            Object::Commit(id) => Some(Self::commit(id)),
            Object::Ref { info, .. } => Some(Self::reference(info)),
            _ => None,
        }
    }

    pub fn commit(id: &str) -> Self {
        Self {
            side: CompareSide::Revision { name: id.to_owned() },
            label: crate::format::short_id(id).to_owned(),
        }
    }

    /// The full name is stored, because a branch and a tag may share the short one.
    pub fn reference(info: &RefInfo) -> Self {
        Self {
            side: CompareSide::Revision {
                name: info.full_name.clone(),
            },
            label: info.name.clone(),
        }
    }

    pub fn worktree() -> Self {
        Self {
            side: CompareSide::Worktree,
            label: t!("app.compare.worktree"),
        }
    }

    pub fn head() -> Self {
        Self {
            side: CompareSide::Head,
            label: t!("app.compare.last_commit"),
        }
    }

    pub fn index() -> Self {
        Self {
            side: CompareSide::Index,
            label: t!("app.compare.index"),
        }
    }
}

pub(super) fn navigate(repo: &Entity<RepoState>, target: Navigate, cx: &mut App) {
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

/// Shows `from → to`.
pub fn compare(repo: &Entity<RepoState>, from: CompareEnd, to: CompareEnd, cx: &mut App) {
    navigate(repo, Navigate::Compare(from, to), cx);
}

/// What the next commit will contain, as one comparison.
pub fn review_staged(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    compare(repo, CompareEnd::head(), CompareEnd::index(), cx);
}

/// What the next commit will leave behind.
pub fn review_rest(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    compare(repo, CompareEnd::index(), CompareEnd::worktree(), cx);
}

pub fn choose_compare_base(repo: &Entity<RepoState>, object: &Object, _: &mut Window, cx: &mut App) {
    set_compare_base(repo, CompareEnd::of(object), cx);
}

pub fn compare_with_base(repo: &Entity<RepoState>, object: &Object, _: &mut Window, cx: &mut App) {
    if let (Some(base), Some(end)) = (repo.read(cx).compare_base.clone(), CompareEnd::of(object)) {
        compare(repo, base, end, cx);
    }
}

pub fn compare_with_folder(repo: &Entity<RepoState>, object: &Object, _: &mut Window, cx: &mut App) {
    if let Some(end) = CompareEnd::of(object) {
        compare(repo, end, CompareEnd::worktree(), cx);
    }
}

pub fn set_compare_base(repo: &Entity<RepoState>, base: Option<CompareEnd>, cx: &mut App) {
    repo.update(cx, |repo, cx| {
        repo.compare_base = base;
        cx.notify();
    });
}
