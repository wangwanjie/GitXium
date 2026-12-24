//! Commands that rearrange or combine commits. Each one first looks at the repository in the background, shows which
//! branch would change and how, and then carries out exactly that.

use gitxium_core::{
    model::Ongoing,
    rewrite::Rewritten,
    sequence::{ReplayAction, SequenceProgress, Stop},
};
use gpui_kit::component::WindowExt as _;

use super::*;
use crate::{
    actions::registry::is_selectable,
    settings::settings,
    views::{integration, rebase_plan, replay},
};

/// Reads in the background and hands the result to a dialog. Changes nothing, so it is not offered for undo.
pub(super) fn inspect<T: Send + 'static>(
    repo: &Entity<RepoState>,
    window: &mut Window,
    cx: &mut App,
    read: impl FnOnce(&Repository) -> Result<T> + Send + 'static,
    then: impl FnOnce(&Entity<RepoState>, T, &mut Window, &mut App) + 'static,
) {
    const NAME: &str = "app.rewrite.checking";
    let state = repo.read(cx);
    // A second click must not open the same dialog twice
    if state.running.iter().any(|running| running.op.name == NAME) || window.has_active_dialog(cx) {
        return;
    }
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet(NAME), cx, move |repo, _, _| read(repo))
    });
    let repo = repo.clone();
    window
        .spawn(cx, async move |cx| {
            let Some(value) = work.await else {
                return;
            };
            let _ = cx.update(|window, cx| {
                // Something else was opened in the meantime; it must not be covered by surprise
                if !window.has_active_dialog(cx) {
                    then(&repo, value, window, cx);
                }
            });
        })
        .detach();
}

/// Opens the dialog that rearranges the commits after `base`.
pub fn organize_history(repo: &Entity<RepoState>, base: String, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.rebase_plan(&base),
        rebase_plan::open,
    );
}

/// Previews copying commits to the current branch, or creating commits that take them back.
pub fn replay(
    repo: &Entity<RepoState>,
    action: ReplayAction,
    commits: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.replay_plan(action, &commits),
        replay::open,
    );
}

/// Previews the ways of bringing another branch into the current one.
pub fn integrate(repo: &Entity<RepoState>, source: String, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.integration_plan(&source),
        integration::open,
    );
}

/// Like `integrate`, for a commit of the history. The tip of a branch is named after it, in the preview as well as in
/// the merge message.
pub fn integrate_commit(repo: &Entity<RepoState>, id: String, window: &mut Window, cx: &mut App) {
    let name = repo.read(cx).refs.value.as_ref().and_then(|refs| {
        refs.at(&id)
            .filter(|info| info.kind != RefKind::Tag && !info.is_head && is_selectable(info))
            // The branch here comes before its copy of the remote one
            .min_by_key(|info| info.kind != RefKind::LocalBranch)
            .map(|info| info.full_name.clone())
    });
    inspect(
        repo,
        window,
        cx,
        move |repo| {
            if let Some(name) = name
                && repo.resolve(&name).is_ok_and(|now| now == id)
            {
                return repo.integration_plan(&name);
            }
            // The branch may have moved on since the history was read; the commit is what was picked
            repo.integration_plan(&id)
        },
        integration::open,
    );
}

// ---- Stopped operations ----

/// Continues, and once a rebase is through, shows what became of the commits.
pub fn continue_ongoing(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    finish(repo, "continue", Repository::continue_ongoing, window, cx);
}

/// Skipping leaves out a commit, so it first says which one.
pub fn skip_ongoing(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let progress = repo.read(cx).sequence.value.clone().flatten();
    let current = progress.as_ref().and_then(|progress| progress.current.clone());
    let (Some(progress), Some((title, stop))) = (progress, current) else {
        finish(repo, "skip", Repository::skip_ongoing, window, cx);
        return;
    };
    let repo = repo.clone();
    let expected = title.id.clone();
    confirm(
        Confirmation {
            title: t!("app.sequence.skip_title", name = title.subject),
            effect: match (stop, progress.kind) {
                (Stop::Empty, _) => t!("app.sequence.skip_empty"),
                (_, Ongoing::Revert) => t!("app.sequence.skip_revert"),
                _ => t!("app.sequence.skip_effect"),
            },
            scope: t!("app.sequence.skip_scope", count = progress.current_files),
            undo: t!("app.sequence.skip_undo"),
            confirm: t!("app.ongoing.skip"),
        },
        window,
        cx,
        move |window, cx| {
            let expected = expected.clone();
            let skip = move |repo: &Repository| {
                // The operation may have moved on to another commit while the question was open
                let now = repo.sequence_progress()?.and_then(|progress| progress.current);
                if now.is_none_or(|(title, _)| title.id != expected) {
                    return Err(gitxium_core::GitError::stale("the commit to skip"));
                }
                repo.skip_ongoing()
            };
            finish(&repo, "skip", skip, window, cx);
        },
    );
}

/// Runs the next part of a stopped operation. When that completes a rebase, old and new commits are shown.
fn finish(
    repo: &Entity<RepoState>,
    name: &'static str,
    work: impl FnOnce(&Repository) -> Result<()> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    // Everyday mode does not talk about commits getting new IDs
    let explain = !settings(cx).simple;
    let work = repo.update(cx, |state, cx| {
        state.run(Op::new(name), cx, move |repo, _, _| {
            let before = repo.sequence_progress().ok().flatten();
            work(repo)?;
            Ok(before.and_then(|before| outcome(repo, &before)))
        })
    });
    window
        .spawn(cx, async move |cx| {
            if let Some(Some(result)) = work.await
                && explain
            {
                let _ = cx.update(|window, cx| {
                    if !window.has_active_dialog(cx) {
                        rebase_plan::show_result(&result, window, cx);
                    }
                });
            }
        })
        .detach();
}

/// `None` unless `before` was a rebase that is finished now. The operation itself succeeded, so a failure to compare
/// is no error.
fn outcome(repo: &Repository, before: &SequenceProgress) -> Option<Rewritten> {
    let onto = before.onto.as_ref()?;
    if repo.sequence_progress().ok()?.is_some() {
        return None;
    }
    repo.rewritten(onto, &before.original).ok()
}

pub fn abort_ongoing(repo: &Entity<RepoState>, cx: &mut App) {
    run(repo, Op::new("abort"), cx, Repository::abort_ongoing);
}
