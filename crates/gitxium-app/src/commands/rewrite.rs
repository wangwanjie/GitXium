//! Commands that rearrange or combine commits. Each one first looks at the repository in the background, shows which
//! branch would change and how, and then carries out exactly that.

use std::sync::Arc;

use gitxium_core::{
    integration::IntegrationPlan,
    model::Ongoing,
    rewrite::Rewritten,
    sequence::{ReplayAction, SequenceProgress, Stop},
};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;
use crate::{
    actions::registry::is_selectable,
    settings::settings,
    views::{
        integration, rebase_plan, replay,
        rework::{self, Wish},
    },
};

/// Reads in the background and hands the result to a dialog. Changes nothing, so it is not offered for undo.
pub(crate) fn inspect<T: Send + 'static>(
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
    present_when(repo.clone(), work, cx, |repo, value, window, cx| {
        // Something else was opened in the meantime; it must not be covered by surprise
        if !window.has_active_dialog(cx) {
            then(repo, value, window, cx);
        }
    });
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

/// Looks at what changing these commits would mean, then opens the form for it.
pub fn rework(repo: &Entity<RepoState>, wish: Wish, commits: Vec<String>, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.rework_plan(wish.kind(), &commits),
        move |repo, plan, window, cx| rework::open(repo, wish, plan, window, cx),
    );
}

/// Offers the files whose conflicts were resolved, to decide about one of them again.
pub fn reopen_conflict(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        Repository::resolved_conflicts,
        |repo, files, window, cx| {
            if files.is_empty() {
                window.push_notification(Notification::info(t!("merge.nothing_resolved")), cx);
                return;
            }
            let repo = repo.clone();
            choose(
                t!("merge.reopen_title"),
                t!("merge.reopen_note"),
                files,
                window,
                cx,
                move |file, _, cx| {
                    let file = file.to_owned();
                    run(&repo, Op::new("conflict.reopen"), cx, move |repo| {
                        repo.reopen_conflict(&file)
                    });
                },
            );
        },
    );
}

/// Like `run`, for operations that may put changes aside. When those cannot be brought back, Git keeps them as a stash
/// and reports success all the same, so this says it.
pub fn run_keeping_stash(
    repo: &Entity<RepoState>,
    op: Op,
    cx: &mut App,
    work: impl Fn(&Repository) -> Result<()> + Send + Sync + 'static,
) {
    keep_stash(repo, op, Arc::new(work), cx);
}

fn keep_stash(repo: &Entity<RepoState>, op: Op, work: Arc<Resumed>, cx: &mut App) {
    let (again, same) = (op.clone(), work.clone());
    let retry = retry(repo, move |repo, cx| {
        keep_stash(repo, again.clone(), same.clone(), cx)
    });
    let work = repo.update(cx, |state, cx| {
        state.run_or_retry(op, Some(retry), cx, move |repo, _, _| {
            let before = repo.latest_stash()?;
            work(repo)?;
            Ok(repo.latest_stash()? != before)
        })
    });
    tell_about_stash(repo.clone(), work, cx);
}

fn tell_about_stash(repo: Entity<RepoState>, work: gpui_kit::Task<Option<bool>>, cx: &mut App) {
    cx.spawn(async move |cx| {
        if work.await == Some(true) {
            cx.update(|cx| {
                let notice = Notification::warning(t!("merge.stash_kept")).autohide(false);
                windows::tell(&repo, notice, cx);
            });
        }
    })
    .detach();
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

/// Previews putting the commits of the current branch on top of another one.
pub fn rebase_onto(repo: &Entity<RepoState>, source: String, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.integration_plan(&source),
        integration::open_rebase,
    );
}

/// Previews checking out another branch and putting its commits on top of the current one.
pub fn switch_and_rebase(repo: &Entity<RepoState>, branch: String, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.switch_rebase_plan(&branch),
        integration::open_switch_rebase,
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
    let plan = plan_for(repo, id, cx);
    inspect(repo, window, cx, plan, integration::open);
}

pub fn rebase_onto_commit(repo: &Entity<RepoState>, id: String, window: &mut Window, cx: &mut App) {
    let plan = plan_for(repo, id, cx);
    inspect(repo, window, cx, plan, integration::open_rebase);
}

fn plan_for(
    repo: &Entity<RepoState>,
    id: String,
    cx: &App,
) -> impl FnOnce(&Repository) -> Result<IntegrationPlan> + Send + 'static {
    let name = repo.read(cx).refs.value.as_ref().and_then(|refs| {
        refs.at(&id)
            .filter(|info| info.kind != RefKind::Tag && !info.is_head && is_selectable(info))
            // The branch here comes before its copy of the remote one
            .min_by_key(|info| info.kind != RefKind::LocalBranch)
            .map(|info| info.full_name.clone())
    });
    move |repo| {
        if let Some(name) = name
            && repo.resolve(&name).is_ok_and(|now| now == id)
        {
            return repo.integration_plan(&name);
        }
        // The branch may have moved on since the history was read; the commit is what was picked
        repo.integration_plan(&id)
    }
}

// ---- Stopped operations ----

/// Continues, and once a rebase is through, shows what became of the commits.
pub fn continue_ongoing(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    finish(repo, "continue", Repository::continue_ongoing, cx);
}

/// Skipping leaves out a commit, so it first says which one.
pub fn skip_ongoing(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let progress = repo.read(cx).sequence.value.clone().flatten();
    let current = progress.as_ref().and_then(|progress| progress.current.clone());
    let (Some(progress), Some((title, stop))) = (progress, current) else {
        finish(repo, "skip", Repository::skip_ongoing, cx);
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
        move |_, cx| {
            let expected = expected.clone();
            let skip = move |repo: &Repository| {
                // The operation may have moved on to another commit while the question was open
                let now = repo.sequence_progress()?.and_then(|progress| progress.current);
                if now.is_none_or(|(title, _)| title.id != expected) {
                    return Err(gitxium_core::GitError::stale("the commit to skip"));
                }
                repo.skip_ongoing()
            };
            finish(&repo, "skip", skip, cx);
        },
    );
}

/// Runs the next part of a stopped operation. When that completes a rebase, old and new commits are shown.
fn finish(
    repo: &Entity<RepoState>,
    name: &'static str,
    work: impl Fn(&Repository) -> Result<()> + Send + Sync + 'static,
    cx: &mut App,
) {
    resume(repo, name, Arc::new(work), cx);
}

type Resumed = dyn Fn(&Repository) -> Result<()> + Send + Sync;

fn resume(repo: &Entity<RepoState>, name: &'static str, work: Arc<Resumed>, cx: &mut App) {
    let same = work.clone();
    let retry = retry(repo, move |repo, cx| resume(repo, name, same.clone(), cx));
    // Everyday mode does not talk about commits getting new IDs
    let explain = !settings(cx).simple;
    let work = repo.update(cx, |state, cx| {
        state.run_or_retry(Op::new(name), Some(retry), cx, move |repo, _, _| {
            let before = repo.sequence_progress().ok().flatten();
            let stash = repo.latest_stash()?;
            work(repo)?;
            let kept = repo.latest_stash()? != stash;
            Ok((before.and_then(|before| outcome(repo, &before)), kept))
        })
    });
    present_when(repo.clone(), work, cx, move |_, (result, kept), window, cx| {
        if kept {
            let notice = Notification::warning(t!("merge.stash_kept")).autohide(false);
            window.push_notification(notice, cx);
        }
        if let Some(result) = result.filter(|_| explain)
            && !window.has_active_dialog(cx)
        {
            rebase_plan::show_result(&result, window, cx);
        }
    });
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
