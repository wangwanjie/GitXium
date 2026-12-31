//! Synchronizing step by step: ask the remote, say what is where, integrate, and upload only what was confirmed.
//! Every step is an operation of its own, so whatever already happened stays visible when a later one fails.

use gitxium_core::{
    publish::PushEffect,
    refs::UpstreamChoice,
    sync::{Commits, PushOutcome, SyncPlan, SyncState},
};
use gpui_kit::{AsyncApp, component::notification::Notification};

use super::*;
use crate::{
    impact::{Question, ask, listed},
    settings::settings,
};

/// Also tells whether a run is already starting, so a double click starts only one.
pub(super) const PLANNING: &str = "app.sync.planning";

/// Checks the remote, integrates what is new there and offers to upload what is new here.
pub fn sync(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    start(repo, None, false, cx);
}

/// Offers to upload the current branch, and leaves new commits of others alone.
pub fn push(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    start(repo, None, true, cx);
}

/// Uploads a commit that was just made. Pressing the button was the consent for that commit, so there is no further
/// question when nothing else would go along; everything else is asked as usual.
pub fn push_saved(repo: &Entity<RepoState>, commit: String, cx: &mut App) {
    begin(repo, None, true, Some(commit), cx);
}

/// `remote` is the choice for a branch that tracks nothing yet.
pub(super) fn start(repo: &Entity<RepoState>, remote: Option<String>, upload_only: bool, cx: &mut App) {
    begin(repo, remote, upload_only, None, cx);
}

fn begin(
    repo: &Entity<RepoState>,
    remote: Option<String>,
    upload_only: bool,
    agreed: Option<String>,
    cx: &mut App,
) {
    let state = repo.read(cx);
    if state.is_busy() || state.running.iter().any(|running| running.op.name == PLANNING) {
        return;
    }
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        follow(&repo, remote, upload_only, agreed, cx).await;
    })
    .detach();
}

/// Runs one operation; `None` when it failed, which has been reported then.
pub(super) async fn step<T: Send + 'static>(
    repo: &Entity<RepoState>,
    op: Op,
    cx: &mut AsyncApp,
    work: impl FnOnce(&Repository, &Cancel, &mut (dyn FnMut(Progress) + Send)) -> Result<T> + Send + 'static,
) -> Option<T> {
    let task = cx.update(|cx| repo.update(cx, |state, cx| state.run(op, cx, work)));
    task.await
}

fn asking(name: &'static str) -> Op {
    Op {
        quiet: true,
        ..Op::network(name)
    }
}

/// Makes `branch` track what was typed. When the remote has no such branch yet, offers to create it with an upload
/// that also moves the upstream, so nothing changes if that is declined.
pub(super) fn track(repo: &Entity<RepoState>, branch: String, upstream: String, cx: &mut App) {
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let name = branch.clone();
        let choice = step(&repo, Op::quiet(PLANNING), cx, move |repo, _, _| {
            repo.upstream_choice(&name, &upstream)
        })
        .await?;
        let (remote, destination) = match choice {
            UpstreamChoice::Known(full) => {
                return step(&repo, Op::new("branch.set_upstream"), cx, move |repo, _, _| {
                    repo.set_upstream(&branch, Some(&full))
                })
                .await;
            }
            UpstreamChoice::Unknown { remote, branch } => (remote, branch),
        };
        let options = PushOptions {
            remote: Some(remote.clone()),
            branch: Some(branch.clone()),
            destination: Some(destination.clone()),
            ..PushOptions::default()
        };
        let asked = options.clone();
        let plan = step(
            &repo,
            asking("app.publish.checking"),
            cx,
            move |repo, cancel, _| repo.inspect_push(&asked, cancel),
        )
        .await?;
        if plan
            .updates
            .iter()
            .all(|update| update.effect == PushEffect::Create)
        {
            cx.update(|cx| confirm_plan(&repo, options, plan, cx));
            return Some(());
        }
        // Someone created it since the last fetch, so it can be tracked as it was asked for
        let op = Op {
            long: true,
            ..Op::new("branch.set_upstream")
        };
        step(&repo, op, cx, move |repo, cancel, progress| {
            repo.fetch(Some(&remote), cancel, progress)?;
            repo.set_upstream(&branch, Some(&format!("refs/remotes/{remote}/{destination}")))
        })
        .await
    })
    .detach();
}

/// Asks the remotes what became of uploads whose connection broke. Sends nothing.
pub fn verify_pushes(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    if repo.read(cx).is_busy() {
        return;
    }
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        verify(&repo, None, cx).await;
    })
    .detach();
}

async fn verify(repo: &Entity<RepoState>, remote: Option<String>, cx: &mut AsyncApp) -> Option<()> {
    let ask = move |repo: &Repository, cancel: &Cancel, progress: &mut (dyn FnMut(Progress) + Send)| {
        repo.verify_pushes(remote.as_deref(), cancel, progress)
    };
    let outcome = step(repo, asking("app.sync.verifying"), cx, ask).await?;
    let notice = match outcome? {
        PushOutcome::NotArrived => Notification::warning(t!("app.sync.not_arrived")),
        PushOutcome::Arrived => Notification::success(t!("app.sync.arrived")),
    };
    cx.update(|cx| windows::tell(repo, notice.autohide(false), cx));
    Some(())
}

async fn follow(
    repo: &Entity<RepoState>,
    remote: Option<String>,
    upload_only: bool,
    agreed: Option<String>,
    cx: &mut AsyncApp,
) -> Option<()> {
    let chosen = remote.clone();
    let plan = step(repo, Op::quiet(PLANNING), cx, move |repo, _, _| {
        repo.sync_plan(chosen.as_deref())
    })
    .await?;
    if plan.has_pending() {
        // Nothing else may be sent there before this is known
        return verify(repo, plan.remote, cx).await;
    }
    let open = matches!(
        plan.state,
        SyncState::Unborn | SyncState::Detached | SyncState::NoRemote | SyncState::ChooseRemote
    );
    let plan = if open {
        plan
    } else {
        step(
            repo,
            asking("app.sync.checking"),
            cx,
            move |repo, cancel, progress| repo.sync_check(remote.as_deref(), cancel, progress),
        )
        .await?
    };
    let only_agreed = plan.state == SyncState::Ahead
        && plan.rewritten.is_none()
        && plan.outgoing.count == 1
        && plan.outgoing.commits.first().map(|commit| &commit.id) == agreed.as_ref();
    cx.update(|cx| {
        if only_agreed {
            run_network(repo, "push", cx, move |repo, cancel, progress| {
                repo.sync_push(&plan, cancel, progress)
            });
        } else {
            decide(repo, plan, upload_only, cx);
        }
    });
    Some(())
}

/// Continues with what the plan leaves to do; asks whenever something is published or there is a choice.
/// The user may have switched to another tab since the check began, so every question goes to the repository's own.
fn decide(repo: &Entity<RepoState>, plan: SyncPlan, upload_only: bool, cx: &mut App) {
    let target = plan.target.clone().unwrap_or_default();
    let info = |text: String, cx: &mut App| windows::tell(repo, Notification::info(text), cx);
    let asked = repo.clone();
    match plan.state {
        SyncState::Unborn => info(t!("app.sync.save_first"), cx),
        SyncState::Detached => {
            info(t!("app.sync.branch_first"), cx);
            windows::present(repo, cx, move |window, cx| {
                create_branch(&asked, None, window, cx)
            });
        }
        SyncState::NoRemote => {
            windows::present(repo, cx, move |window, cx| add_remote(&asked, true, window, cx));
        }
        SyncState::ChooseRemote => windows::present(repo, cx, move |window, cx| {
            choose(
                t!("app.remote.choose_title"),
                t!("app.remote.choose_note"),
                plan.remotes,
                window,
                cx,
                move |name, _, cx| start(&asked, Some(name.to_owned()), upload_only, cx),
            );
        }),
        SyncState::Ahead | SyncState::Diverged if plan.rewritten.is_some() => {
            windows::present(repo, cx, move |window, cx| {
                rewritten::ask_about_rewritten(&asked, plan, window, cx);
            });
        }
        SyncState::UpToDate => info(t!("app.sync.nothing", name = target), cx),
        SyncState::Behind if upload_only => {
            let count = plan.incoming.count;
            info(t!("app.sync.only_incoming", name = target, count = count), cx);
        }
        // Moving forward replaces nothing, so there is nothing to ask
        SyncState::Behind => integrate(repo, plan, PullMode::FastForward, cx),
        SyncState::Ahead | SyncState::Unpublished => present_upload(repo, plan, cx),
        SyncState::UpstreamGone => present_upload(repo, plan, cx),
        SyncState::SameName => windows::present(repo, cx, move |window, cx| {
            confirm_link(&asked, plan, upload_only, window, cx);
        }),
        SyncState::Diverged => {
            windows::present(repo, cx, move |window, cx| ask_how(&asked, plan, window, cx));
        }
    }
}

fn integrate(repo: &Entity<RepoState>, plan: SyncPlan, mode: PullMode, cx: &mut App) {
    let again = plan.clone();
    let retry = retry(repo, move |repo, cx| integrate(repo, again.clone(), mode, cx));
    let done = repo.update(cx, |state, cx| {
        let op = Op::new("app.sync.integrate");
        state.run_or_retry(op, Some(retry), cx, move |repo, _, _| {
            repo.sync_integrate(&plan, mode)
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        done.await?;
        let plan = step(&repo, Op::quiet(PLANNING), cx, |repo, _, _| repo.sync_plan(None)).await?;
        if plan.state == SyncState::Ahead {
            cx.update(|cx| present_upload(&repo, plan, cx));
        }
        Some(())
    })
    .detach();
}

pub(super) fn present_upload(repo: &Entity<RepoState>, plan: SyncPlan, cx: &mut App) {
    let asked = repo.clone();
    windows::present(repo, cx, move |window, cx| {
        confirm_upload(&asked, plan, window, cx)
    });
}

pub(super) fn subjects(commits: &Commits) -> Vec<String> {
    listed(
        commits.commits.iter().map(|commit| commit.subject.clone()),
        commits.count,
    )
}

/// Merging or uploading what the remote branch no longer has undoes what someone did there on purpose.
fn warn_of_return(plan: &SyncPlan) -> Option<String> {
    let rewritten = plan.rewritten.as_ref()?;
    Some(t!("branch_sync.rewritten.old_return", count = rewritten.replaced))
}

/// Says what goes where before anything is published.
fn confirm_upload(repo: &Entity<RepoState>, plan: SyncPlan, window: &mut Window, cx: &mut App) {
    let Some(push) = &plan.push else {
        return;
    };
    let (target, count) = (plan.target.clone().unwrap_or_default(), plan.outgoing.count);
    let gone = plan.state == SyncState::UpstreamGone;
    let title = if plan.state == SyncState::Ahead {
        t!("app.sync.upload_title", count = count, name = target)
    } else {
        t!("app.sync.publish_title", name = target)
    };
    let effect = if gone {
        t!("app.sync.recreate_effect", name = target)
    } else if plan.state == SyncState::Unpublished {
        t!("app.sync.publish_effect", name = target)
    } else {
        t!("app.sync.upload_effect")
    };
    let mut effect = vec![effect];
    effect.extend(warn_of_return(&plan));
    let mut versions = vec![t!("app.publish.commits", count = count)];
    versions.extend(subjects(&plan.outgoing));
    let mut facts = vec![
        (t!("app.confirm.effect"), effect),
        (t!("app.sync.label_target"), push.urls.clone()),
        (t!("app.impact.label_versions"), versions),
    ];
    // Closing the question is not failing: the integrated versions stay, and the button keeps offering the upload
    facts.push((
        t!("app.confirm.undo"),
        vec![t!("app.confirm.remote_not_undoable")],
    ));
    let head = repo
        .read(cx)
        .refs
        .value
        .as_ref()
        .and_then(|refs| refs.head())
        .filter(|_| gone)
        .cloned();
    let relink = head.map(|info| {
        let repo = repo.clone();
        let link: crate::impact::Run =
            std::rc::Rc::new(move |window, cx| set_upstream(&repo, &info, window, cx));
        (t!("app.sync.relink"), link)
    });
    let repo = repo.clone();
    ask(
        Question {
            title,
            facts,
            confirm: t!("app.sync.upload"),
            danger: false,
            blocked: false,
            other: relink,
        },
        window,
        cx,
        move |_, cx| {
            let plan = plan.clone();
            run_network(&repo, "push", cx, move |repo, cancel, progress| {
                repo.sync_push(&plan, cancel, progress)
            });
        },
    );
}

/// A branch with the same name may be someone else's, so linking the two is a decision.
fn confirm_link(
    repo: &Entity<RepoState>,
    plan: SyncPlan,
    upload_only: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (Some(branch), Some(target)) = (plan.branch.clone(), plan.target.clone()) else {
        return;
    };
    let facts = vec![
        (
            t!("app.confirm.effect"),
            vec![t!("app.sync.link_effect", name = branch, target = target)],
        ),
        (t!("app.sync.label_there"), sided(&plan.incoming)),
        (t!("app.sync.label_here"), sided(&plan.outgoing)),
        (t!("app.confirm.undo"), vec![t!("app.impact.undoable")]),
    ];
    let repo = repo.clone();
    ask(
        Question {
            title: t!("app.sync.link_title", target = target),
            facts,
            confirm: t!("app.sync.link"),
            danger: false,
            blocked: false,
            other: None,
        },
        window,
        cx,
        move |_, cx| {
            let (repo, branch, target) = (repo.clone(), branch.clone(), target.clone());
            cx.spawn(async move |cx| {
                step(&repo, Op::new("branch.set_upstream"), cx, move |repo, _, _| {
                    repo.set_upstream(&branch, Some(&target))
                })
                .await?;
                let plan = step(&repo, Op::quiet(PLANNING), cx, |repo, _, _| repo.sync_plan(None)).await?;
                cx.update(|cx| decide(&repo, plan, upload_only, cx));
                Some(())
            })
            .detach();
        },
    );
}

fn sided(commits: &Commits) -> Vec<String> {
    let mut lines = vec![t!("app.sync.count", count = commits.count)];
    lines.extend(subjects(commits));
    lines
}

/// Both sides have commits the other lacks. Shows them, then lets the user choose; nothing rewrites history unasked.
pub(super) fn ask_how(repo: &Entity<RepoState>, plan: SyncPlan, window: &mut Window, cx: &mut App) {
    let simple = settings(cx).simple;
    let target = plan.target.clone().unwrap_or_default();
    let mut effect = vec![t!("app.sync.merge_effect")];
    if !simple {
        effect.push(t!("app.sync.rebase_effect"));
    }
    effect.push(t!("app.sync.no_fast_forward"));
    effect.extend(warn_of_return(&plan));
    let facts = vec![
        (t!("app.sync.label_there"), sided(&plan.incoming)),
        (t!("app.sync.label_here"), sided(&plan.outgoing)),
        (t!("app.confirm.effect"), effect),
        (t!("app.sync.label_after"), vec![t!("app.sync.after")]),
        (t!("app.confirm.undo"), vec![t!("app.impact.undoable")]),
    ];
    let rebase = (!simple).then(|| {
        let (repo, plan) = (repo.clone(), plan.clone());
        let run: crate::impact::Run = std::rc::Rc::new(move |_, cx| {
            integrate(&repo, plan.clone(), PullMode::Rebase, cx);
        });
        (t!("app.sync.rebase"), run)
    });
    let repo = repo.clone();
    ask(
        Question {
            title: t!("app.sync.diverged_title", name = target),
            facts,
            confirm: t!("app.sync.merge"),
            danger: false,
            blocked: false,
            other: rebase,
        },
        window,
        cx,
        move |_, cx| integrate(&repo, plan.clone(), PullMode::Merge, cx),
    );
}
