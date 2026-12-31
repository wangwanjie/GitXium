//! Opening places inside the workspace from menus, which only know the repository. They change nothing.

use gitxium_core::{compare::CompareSide, containing::ContainingRef, line_history::LineHistoryQuery};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use serde::{Deserialize, Serialize};

use super::*;
use crate::{
    actions::{
        perform, registry,
        target::{Object, Target},
    },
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

/// Compares with the commit that is checked out, by the name of its branch if there is one.
pub fn compare_with_head(repo: &Entity<RepoState>, object: &Object, _: &mut Window, cx: &mut App) {
    let Some(status) = repo.read(cx).status() else {
        return;
    };
    let head = match (&status.branch, &status.head) {
        (Some(branch), _) => CompareEnd {
            side: CompareSide::Revision {
                name: format!("refs/heads/{branch}"),
            },
            label: branch.clone(),
        },
        (None, Some(id)) => CompareEnd::commit(id),
        (None, None) => return,
    };
    if let Some(end) = CompareEnd::of(object) {
        compare(repo, end, head, cx);
    }
}

/// Refs that a list of those containing a commit names before it only counts the rest.
const MAX_CONTAINING: usize = 100;

/// Lists the branches and tags that contain a commit. Choosing one goes to it in the history.
pub fn show_containing(repo: &Entity<RepoState>, id: String, _: &mut Window, cx: &mut App) {
    let commit = id.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("app.containing.looking"), cx, move |repo, cancel, _| {
            repo.refs_containing(&commit, cancel)
        })
    });
    present_when(repo.clone(), work, cx, move |repo, found, window, cx| {
        if found.is_empty() {
            window.push_notification(Notification::info(t!("app.containing.none")), cx);
            return;
        }
        let more = found.len().saturating_sub(MAX_CONTAINING);
        let mut note = t!("app.containing.title", count = found.len());
        if more > 0 {
            note = format!("{note} · {}", t!("app.containing.more", count = more));
        }
        // A tag may be called like a branch
        let name = |found: &ContainingRef| match found.kind {
            RefKind::Tag => t!("app.containing.tag", name = found.name),
            _ => found.name.clone(),
        };
        let listed: Vec<(String, String)> = found
            .iter()
            .take(MAX_CONTAINING)
            .map(|found| (name(found), found.full_name.clone()))
            .collect();
        let repo = repo.clone();
        choose(
            t!("app.containing.of", name = crate::format::short_id(&id)),
            note,
            listed.iter().map(|(name, _)| name.clone()).collect(),
            window,
            cx,
            move |chosen, window, cx| {
                let full_name = listed.iter().find(|(name, _)| name == chosen);
                let refs = repo.read(cx).refs.value.clone().unwrap_or_default();
                if let Some(info) = full_name.and_then(|(_, full_name)| refs.find(full_name)) {
                    let target = Target::new(&repo, Object::of_ref(info));
                    perform(&registry::SHOW_REF, Some(target), window, cx);
                }
            },
        );
    });
}

pub fn set_compare_base(repo: &Entity<RepoState>, base: Option<CompareEnd>, cx: &mut App) {
    repo.update(cx, |repo, cx| {
        repo.compare_base = base;
        cx.notify();
    });
}
