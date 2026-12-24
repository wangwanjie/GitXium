//! Sending branches and tags to a remote. Whatever goes beyond the current branch is listed before it is sent.

use gitxium_core::publish::{PushEffect, PushPlan, PushUpdate};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;

/// Refs and commits a confirmation lists before it only counts the rest.
const MAX_LISTED: usize = 8;

/// The configured remotes; `None` while they are still loading.
pub(super) fn remote_names(repo: &Entity<RepoState>, cx: &App) -> Option<Vec<String>> {
    let remotes = repo.read(cx).remotes.value.as_ref()?;
    Some(remotes.iter().map(|remote| remote.name.clone()).collect())
}

/// Finds out where a push goes. Asks when the branch has no upstream and there is more than one candidate, because a
/// guess could publish private work in the wrong place. `None` leaves the decision to the upstream.
pub(super) fn with_push_remote(
    repo: &Entity<RepoState>,
    window: &mut Window,
    cx: &mut App,
    then: impl Fn(&Entity<RepoState>, Option<String>, &mut Window, &mut App) + 'static,
) {
    let tracked = repo
        .read(cx)
        .status()
        .is_some_and(|status| status.upstream.is_some());
    let mut names = remote_names(repo, cx).unwrap_or_default();
    if tracked || names.len() <= 1 {
        then(repo, names.pop().filter(|_| !tracked), window, cx);
        return;
    }
    let repo = repo.clone();
    choose(
        t!("app.remote.choose_title"),
        t!("app.remote.choose_note"),
        names,
        window,
        cx,
        move |name, window, cx| then(&repo, Some(name.to_owned()), window, cx),
    );
}

/// Pushes the current branch.
pub fn push(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    if remote_names(repo, cx).is_some_and(|names| names.is_empty()) {
        add_remote(repo, false, window, cx);
        return;
    }
    with_push_remote(repo, window, cx, |repo, remote, _, cx| {
        let options = PushOptions {
            remote,
            ..PushOptions::default()
        };
        run_network(repo, "push", cx, move |repo, cancel, progress| {
            repo.push(&options, cancel, progress)
        });
    });
}

/// Replaces the remote branch, after showing what is lost there.
pub fn force_push(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    with_push_remote(repo, window, cx, |repo, remote, window, cx| {
        let options = PushOptions {
            remote,
            force: true,
            ..PushOptions::default()
        };
        publish(repo, options, window, cx);
    });
}

/// Sends the tags alone: publishing the current branch as well could not be taken back.
pub fn push_tags(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    with_push_remote(repo, window, cx, |repo, remote, window, cx| {
        let options = PushOptions {
            remote,
            tags_only: true,
            ..PushOptions::default()
        };
        publish(repo, options, window, cx);
    });
}

/// Sends one tag. Without a remote it asks where to when there are several.
pub fn push_one_tag(
    repo: &Entity<RepoState>,
    tag: String,
    remote: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let mut names = remote_names(repo, cx).unwrap_or_default();
    let chosen = remote.or_else(|| if names.len() == 1 { names.pop() } else { None });
    if let Some(remote) = chosen {
        push_tag(repo, tag, remote, window, cx);
        return;
    }
    if names.is_empty() {
        add_remote(repo, false, window, cx);
        return;
    }
    let repo = repo.clone();
    choose(
        t!("app.remote.choose_title"),
        t!("app.remote.choose_tag_note", name = tag),
        names,
        window,
        cx,
        move |name, window, cx| push_tag(&repo, tag.clone(), name.to_owned(), window, cx),
    );
}

/// Sends one tag and nothing else.
pub fn push_tag(repo: &Entity<RepoState>, tag: String, remote: String, window: &mut Window, cx: &mut App) {
    let options = PushOptions {
        remote: Some(remote),
        tag: Some(tag),
        ..PushOptions::default()
    };
    publish(repo, options, window, cx);
}

/// Asks the remote what it has, shows exactly what would be sent and sends just that.
fn publish(repo: &Entity<RepoState>, options: PushOptions, window: &mut Window, cx: &mut App) {
    if remote_names(repo, cx).is_some_and(|names| names.is_empty()) {
        add_remote(repo, false, window, cx);
        return;
    }
    if repo.read(cx).is_busy() {
        return;
    }
    let op = Op {
        quiet: true,
        ..Op::network("app.publish.checking")
    };
    let asked = options.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(op, cx, move |repo, cancel, _| repo.inspect_push(&asked, cancel))
    });
    let repo = repo.clone();
    window
        .spawn(cx, async move |cx| {
            let Some(plan) = work.await else {
                return;
            };
            let _ = cx.update(|window, cx| confirm_plan(&repo, options, plan, window, cx));
        })
        .detach();
}

fn confirm_plan(
    repo: &Entity<RepoState>,
    options: PushOptions,
    plan: PushPlan,
    window: &mut Window,
    cx: &mut App,
) {
    if plan.is_up_to_date() {
        let text = t!("app.publish.nothing", name = plan.remote);
        window.push_notification(Notification::info(text), cx);
        return;
    }
    let sends = |update: &PushUpdate| matches!(update.effect, PushEffect::Create | PushEffect::Update);
    if !plan.updates.iter().any(sends) {
        let text = t!("app.publish.refused", name = plan.remote);
        window.push_notification(Notification::warning(text).autohide(false), cx);
        return;
    }
    let mut effect = t!("app.publish.effect", url = plan.urls.join(", "));
    if plan.force {
        effect = format!("{} {effect}", t!("app.force_push.effect"));
    }
    let repo = repo.clone();
    confirm(
        Confirmation {
            title: if plan.force {
                t!("app.force_push.title")
            } else {
                t!("app.publish.title", name = plan.remote)
            },
            effect,
            scope: describe(&plan, repo.read(cx).status().map_or(0, |status| status.behind)),
            undo: t!("app.confirm.remote_not_undoable"),
            confirm: if plan.force {
                t!("app.force_push.confirm")
            } else {
                t!("app.publish.confirm")
            },
        },
        window,
        cx,
        move |_, cx| {
            let (options, plan) = (options.clone(), plan.clone());
            run_network(&repo, "push", cx, move |repo, cancel, progress| {
                repo.push_planned(&options, &plan, cancel, progress)
            });
        },
    );
}

fn describe(plan: &PushPlan, behind: u32) -> String {
    let mut lines = vec![];
    // What needs attention comes first, so that it is never among the ones that are only counted
    let mut updates: Vec<_> = plan.updates.iter().collect();
    updates.sort_by_key(|update| match update.effect {
        PushEffect::Occupied => 0,
        PushEffect::Create | PushEffect::Update | PushEffect::Unknown => 1,
        PushEffect::UpToDate => 2,
    });
    for update in updates.iter().take(MAX_LISTED) {
        let name = &update.destination;
        lines.push(match update.effect {
            PushEffect::Create => t!("app.publish.create", name = name),
            PushEffect::Update => t!("app.publish.update", name = name),
            PushEffect::UpToDate => t!("app.publish.up_to_date", name = name),
            PushEffect::Occupied => t!("app.publish.occupied", name = name),
            PushEffect::Unknown => name.clone(),
        });
    }
    if updates.len() > MAX_LISTED {
        lines.push(t!("app.publish.more", count = updates.len() - MAX_LISTED));
    }
    if plan.force {
        lines.push(t!("app.force_push.scope", count = behind));
    }
    lines.push(t!("app.publish.commits", count = plan.commit_count));
    for commit in plan.commits.iter().take(MAX_LISTED) {
        lines.push(format!("  {}", commit.subject));
    }
    if plan.commit_count > MAX_LISTED && !plan.commits.is_empty() {
        lines.push(t!("app.publish.more", count = plan.commit_count - MAX_LISTED));
    }
    lines.join("\n")
}
