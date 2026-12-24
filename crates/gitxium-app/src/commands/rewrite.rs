//! Commands that rearrange or combine commits. Each one first looks at the repository in the background, shows which
//! branch would change and how, and then carries out exactly that.

use gitxium_core::{
    integration::BranchRemoval,
    model::Ongoing,
    rewrite::Rewritten,
    sequence::{ReplayAction, SequenceProgress, Stop},
};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;
use crate::{
    format,
    settings::settings,
    views::{integration, rebase_plan, replay},
};

/// Commits a confirmation lists before it only counts the rest.
const MAX_LISTED: usize = 8;

/// Reads in the background and hands the result to a dialog. Changes nothing, so it is not offered for undo.
fn inspect<T: Send + 'static>(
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

/// Deletes a local branch at once when nothing depends on it, and asks when commits exist only there.
pub(super) fn delete_local_branch(repo: &Entity<RepoState>, name: String, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.branch_removal(&name),
        |repo, plan, window, cx| {
            if let Some(path) = &plan.worktree {
                let text = t!(
                    "app.branch.delete_worktree",
                    name = plan.name,
                    path = path.display()
                );
                window.push_notification(Notification::warning(text).autohide(false), cx);
                return;
            }
            if plan.own_count == 0 && plan.default_of.is_empty() {
                delete_planned(repo, plan, cx);
                return;
            }
            let repo = repo.clone();
            confirm(
                Confirmation {
                    title: t!("app.branch.delete_title", name = plan.name),
                    effect: describe_removal(&plan),
                    scope: list_own(&plan),
                    undo: t!("app.branch.delete_undo"),
                    confirm: t!("app.common.delete"),
                },
                window,
                cx,
                move |_, cx| delete_planned(&repo, plan.clone(), cx),
            );
        },
    );
}

fn delete_planned(repo: &Entity<RepoState>, plan: BranchRemoval, cx: &mut App) {
    run(repo, Op::new("branch.delete"), cx, move |repo| {
        repo.delete_branch_planned(&plan)
    });
}

fn describe_removal(plan: &BranchRemoval) -> String {
    let mut lines = vec![if plan.own_count > 0 {
        t!("app.branch.delete_own", count = plan.own_count)
    } else if plan.merged {
        t!("app.branch.delete_merged")
    } else {
        t!("app.branch.delete_elsewhere")
    }];
    if plan.upstream_gone && plan.own_count > 0 {
        lines.push(t!("app.branch.delete_gone"));
    }
    for remote in &plan.default_of {
        lines.push(t!("app.branch.delete_default", remote = remote));
    }
    lines.join("\n")
}

fn list_own(plan: &BranchRemoval) -> String {
    if plan.own_count == 0 {
        return t!("app.branch.delete_scope");
    }
    let mut lines: Vec<String> = plan
        .own
        .iter()
        .take(MAX_LISTED)
        .map(|title| format!("{} {}", format::short_id(&title.id), title.subject))
        .collect();
    if plan.own_count > lines.len() {
        lines.push(t!("app.publish.more", count = plan.own_count - lines.len()));
    }
    lines.join("\n")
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
