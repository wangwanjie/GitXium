//! Several branches and tags at once, and what happens to them on a remote.

use std::{collections::BTreeMap, rc::Rc};

use gitxium_core::{
    branches::{
        Absorbed, BranchPull, BranchPullOptions, Deletion, Picked, Protection, RemoteRef, TidyBranch,
        TidyPlan,
    },
    projects::Advance,
};
use gpui_kit::component::notification::Notification;

use super::*;
use crate::{
    format,
    impact::{Question, ask, listed},
    views::sheet::{self, Check, Part, Sheet},
};

fn checking(name: &'static str) -> Op {
    Op {
        quiet: true,
        ..Op::network(name)
    }
}

/// Why a branch stays, in the user's words.
pub fn explain_protection(protection: &Protection) -> String {
    match protection {
        Protection::Current => t!("repo.tidy.current"),
        Protection::Main => t!("repo.tidy.main"),
        Protection::Worktree { path } => t!("app.reason.other_worktree", path = path.display()),
        Protection::InUse { path } => t!("repo.tidy.in_use", path = path.display()),
    }
}

/// Which branches a list offers to delete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Offer {
    /// Merged ones, and those whose upstream is gone.
    Done,
    Gone,
}

/// Lists branches that are done with and deletes the ticked ones, as one step.
pub fn tidy_branches(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    offer_deletion(repo, Offer::Done, cx);
}

/// Lists branches whose upstream was deleted. What is ticked is asked about once more before it goes.
pub fn delete_gone_branches(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    offer_deletion(repo, Offer::Gone, cx);
}

fn offer_deletion(repo: &Entity<RepoState>, offer: Offer, cx: &mut App) {
    let work = repo.update(cx, |state, cx| {
        state.run(
            checking("repo.tidy.checking"),
            cx,
            move |repo, cancel, _| match offer {
                Offer::Done => repo.tidy_plan_with(cancel),
                Offer::Gone => repo.gone_plan_with(cancel),
            },
        )
    });
    present_when(repo.clone(), work, cx, move |repo, plan, window, cx| {
        if plan.branches.iter().any(|branch| branch.protection.is_none()) {
            choose_branches(repo, offer, plan, window, cx);
        } else if offer == Offer::Gone && !plan.remotes.is_empty() {
            offer_fetch(repo, &plan, window, cx);
        } else {
            windows::tell(repo, Notification::info(t!("repo.tidy.nothing")), cx);
        }
    });
}

/// Only a fetch tells which branches are gone, so the list is made again afterwards. That also happens when it
/// failed or was stopped: the list says how old it is.
fn fetch_and_offer(repo: &Entity<RepoState>, cx: &mut App) {
    if repo.read(cx).is_busy() {
        return;
    }
    let fetched = repo.update(cx, |state, cx| {
        // Quiet, because the list that follows says how it went
        state.run(checking("fetch"), cx, |repo, cancel, progress| {
            repo.fetch(None, cancel, progress)
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        fetched.await;
        cx.update(|cx| offer_deletion(&repo, Offer::Gone, cx));
    })
    .detach();
}

/// How fresh the knowledge about each remote is.
fn checked(plan: &TidyPlan) -> Vec<String> {
    let told = plan.remotes.iter().map(|remote| match remote.checked {
        Some(time) => t!(
            "app.sync.checked",
            name = remote.remote,
            time = format::relative(time)
        ),
        None => t!("app.sync.never_checked", name = remote.remote),
    });
    told.collect()
}

/// Nothing can be deleted as far as is known, which may only mean that nobody asked the remote lately.
fn offer_fetch(repo: &Entity<RepoState>, plan: &TidyPlan, window: &mut Window, cx: &mut App) {
    let kept = plan.branches.iter().filter_map(|branch| {
        let protection = branch.protection.as_ref()?;
        Some(format!("{}: {}", branch.name, explain_protection(protection)))
    });
    let repo = repo.clone();
    ask(
        Question {
            title: t!("repo.gone.none"),
            facts: vec![
                (t!("repo.gone.last_fetch"), checked(plan)),
                (t!("repo.refs.blocked"), listed(kept, plan.branches.len())),
            ],
            confirm: t!("repo.gone.fetch"),
            danger: false,
            blocked: false,
            other: None,
        },
        window,
        cx,
        move |_, cx| fetch_and_offer(&repo, cx),
    );
}

fn choose_branches(
    repo: &Entity<RepoState>,
    offer: Offer,
    plan: TidyPlan,
    window: &mut Window,
    cx: &mut App,
) {
    let items = plan
        .branches
        .iter()
        .map(|branch| Check {
            label: branch.name.clone(),
            detail: describe(branch, &plan, offer),
            warning: warn(branch),
            // Only what loses nothing is ticked beforehand
            checked: branch.is_safe() && branch.protection.is_none(),
            blocked: branch.protection.as_ref().map(explain_protection),
        })
        .collect();
    let (title, mut parts, submit) = match offer {
        Offer::Done => {
            let main = plan.main.clone().unwrap_or_default();
            let mut notes = vec![Part::Note(t!("repo.tidy.note", name = main))];
            if plan.branches.iter().any(|branch| branch.absorbed.is_some()) {
                notes.push(Part::Note(t!("branch_sync.tidy.note", name = main)));
            }
            (t!("repo.tidy.title"), notes, t!("app.common.delete"))
        }
        Offer::Gone => {
            let again = repo.clone();
            let fetch = Part::Offer {
                text: checked(&plan).join(" · "),
                action: t!("repo.gone.fetch"),
                run: Rc::new(move |_, cx| fetch_and_offer(&again, cx)),
            };
            (
                t!("repo.gone.command"),
                vec![Part::Note(t!("repo.gone.note")), fetch],
                t!("repo.gone.next"),
            )
        }
    };
    let list = parts.len();
    parts.push(Part::Checks {
        label: t!("app.sidebar.branches"),
        items,
        required: true,
    });
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title,
            parts,
            submit,
            danger: true,
        },
        window,
        cx,
        move |entered, _, cx| {
            let picked: Vec<Picked> = entered
                .checks(list)
                .iter()
                .filter_map(|ix| plan.branches.get(*ix))
                .map(Picked::from)
                .collect();
            match offer {
                Offer::Done => run(&repo, Op::new("branch.delete"), cx, move |repo| {
                    repo.delete_refs(&picked)
                }),
                Offer::Gone => ask_deletion(&repo, picked, cx),
            }
        },
    );
}

fn describe(branch: &TidyBranch, plan: &TidyPlan, offer: Offer) -> String {
    let mut facts = vec![format::relative(branch.time)];
    if branch.merged {
        facts.push(t!("repo.tidy.merged"));
    } else if let Some(absorbed) = &branch.absorbed {
        // Its own commits go all the same. Said first, because the end of a long line is cut off
        if branch.lonely_commits > 0 {
            facts.push(t!("branch_sync.tidy.only_here", count = branch.lonely_commits));
        }
        let main = plan.main.as_deref().unwrap_or_default();
        facts.push(explain_absorbed(absorbed, main));
    } else if offer == Offer::Gone {
        facts.push(t!("repo.tidy.not_merged"));
    }
    // Said by the title otherwise
    if branch.upstream_gone && offer == Offer::Done {
        facts.push(t!("app.branch.gone"));
    }
    facts.push(branch.subject.clone());
    facts.join(" · ")
}

/// How the changes of a branch got into the main branch without its commits.
fn explain_absorbed(absorbed: &Absorbed, main: &str) -> String {
    let commit = format::short_id(absorbed.commit());
    match absorbed {
        Absorbed::Squashed { subject, .. } => t!(
            "branch_sync.tidy.squashed",
            name = main,
            commit = commit,
            subject = subject
        ),
        Absorbed::Rebased { commits, .. } => t!(
            "branch_sync.tidy.rebased",
            name = main,
            commit = commit,
            count = commits
        ),
    }
}

/// What deleting the branch would lose.
fn warn(branch: &TidyBranch) -> Option<String> {
    if branch.absorbed.is_some() {
        return None;
    }
    if branch.lonely_commits > 0 {
        return Some(t!("repo.refs.lonely", count = branch.lonely_commits));
    }
    (!branch.kept).then(|| t!("repo.tidy.shared"))
}

/// Brings the selected local branches forward.
pub fn pull_refs(repo: &Entity<RepoState>, refs: &[RefInfo], cx: &mut App) {
    let local = refs.iter().filter(|info| info.kind == RefKind::LocalBranch);
    let names: Vec<String> = local.map(|info| info.name.clone()).collect();
    // Without names it would be about all of them
    if !names.is_empty() {
        pull_branches(repo, names, cx);
    }
}

pub fn pull_all_branches(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    pull_branches(repo, vec![], cx);
}

fn pull_branches(repo: &Entity<RepoState>, names: Vec<String>, cx: &mut App) {
    if repo.read(cx).is_busy() {
        return;
    }
    let op = Op {
        undoable: true,
        ..Op::network("branch.pull")
    };
    let options = BranchPullOptions {
        names,
        this_worktree_only: false,
    };
    let work = repo.update(cx, |state, cx| {
        state.run(op, cx, move |repo, cancel, progress| {
            repo.pull_branches(&options, cancel, progress)
        })
    });
    present_when(repo.clone(), work, cx, |repo, branches, window, cx| {
        show_pulled(repo, branches, window, cx);
    });
}

/// Says for each branch what happened, those that need attention first. Those with nothing new are only counted.
fn show_pulled(repo: &Entity<RepoState>, branches: Vec<BranchPull>, window: &mut Window, cx: &mut App) {
    let count = |rank: u8| branches.iter().filter(|branch| urgency(branch) == rank).count();
    let summary = t!(
        "desktop.update.summary",
        updated = count(2),
        current = count(3),
        skipped = count(1),
        failed = count(0)
    );
    if count(3) == branches.len() {
        windows::tell(repo, Notification::info(summary), cx);
        return;
    }
    let mut sorted: Vec<&BranchPull> = branches.iter().filter(|branch| urgency(branch) < 3).collect();
    sorted.sort_by_key(|branch| urgency(branch));
    let items = sorted
        .into_iter()
        .map(|branch| {
            let text = format::advance(branch.result.as_ref());
            let path = branch.worktree.as_ref().map(|path| path.display());
            let (warning, detail) = match (urgency(branch), path) {
                (0 | 1, path) => {
                    let place = path.map(|path| t!("app.reason.other_worktree", path = path));
                    (Some(text), place.unwrap_or_default())
                }
                (2, Some(path)) => (
                    None,
                    format!("{text} · {}", t!("repo.pull.elsewhere", path = path)),
                ),
                _ => (None, text),
            };
            Check {
                label: branch.branch.clone(),
                detail,
                warning,
                ..Check::default()
            }
        })
        .collect();
    let label = t!("app.sidebar.branches");
    sheet::tell(
        t!("action.branch.pull"),
        vec![Part::Note(summary), Part::Rows { label, items }],
        window,
        cx,
    );
}

/// Failed, skipped, updated, already current.
fn urgency(branch: &BranchPull) -> u8 {
    match &branch.result {
        Err(_) => 0,
        Ok(Advance::Skipped { .. }) => 1,
        Ok(Advance::Updated { .. }) => 2,
        Ok(Advance::UpToDate) => 3,
    }
}

/// Sends the selected branches and tags, after showing what that publishes.
pub fn push_refs(repo: &Entity<RepoState>, refs: &[RefInfo], window: &mut Window, cx: &mut App) {
    let names: Vec<String> = refs.iter().map(|info| info.full_name.clone()).collect();
    let mut remotes = remote_names(repo, cx).unwrap_or_default();
    let tracked = by_remote(repo, refs, cx);
    let is_tracked = |info: &RefInfo| info.upstream.is_some() && !info.upstream_gone;
    if tracked.len() == 1 && refs.iter().all(is_tracked) {
        // They have said where they belong, so there is nothing to ask
        remotes = tracked.into_keys().collect();
    }
    let send = move |repo: &Entity<RepoState>, remote: String, window: &mut Window, cx: &mut App| {
        let options = PushOptions {
            remote: Some(remote),
            refs: names.clone(),
            ..PushOptions::default()
        };
        publish(repo, options, window, cx);
    };
    match remotes.len() {
        0 => add_remote(repo, false, window, cx),
        1 => send(repo, remotes.remove(0), window, cx),
        _ => {
            let repo = repo.clone();
            choose(
                t!("app.remote.choose_title"),
                t!("app.remote.choose_note"),
                remotes,
                window,
                cx,
                move |name, window, cx| send(&repo, name.to_owned(), window, cx),
            );
        }
    }
}

/// Groups the branches on remotes that a selection stands for: itself, or what a local branch tracks.
fn by_remote(repo: &Entity<RepoState>, refs: &[RefInfo], cx: &App) -> BTreeMap<String, Vec<String>> {
    let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for info in refs {
        let name = match info.kind {
            RefKind::RemoteBranch => Some(&info.name),
            RefKind::LocalBranch if !info.upstream_gone => info.upstream.as_ref(),
            _ => None,
        };
        if let Some((remote, branch)) = name.and_then(|name| split_remote_branch(repo, name, cx)) {
            let branches = groups.entry(remote).or_default();
            if !branches.contains(&branch) {
                branches.push(branch);
            }
        }
    }
    groups
}

/// Updates just these branches from their remotes.
pub fn fetch_refs(repo: &Entity<RepoState>, refs: &[RefInfo], cx: &mut App) {
    let groups = by_remote(repo, refs, cx);
    run_network(repo, "fetch", cx, move |repo, cancel, progress| {
        groups
            .iter()
            .try_for_each(|(remote, branches)| repo.fetch_branches(remote, branches, cancel, progress))
    });
}

/// Deletes a selection. Here that is one step to undo; on a remote it is for everyone and final.
pub fn delete_refs(repo: &Entity<RepoState>, refs: &[RefInfo], cx: &mut App) {
    if refs.iter().any(|info| info.kind == RefKind::RemoteBranch) {
        let groups = by_remote(repo, refs, cx)
            .into_iter()
            .map(|(remote, branches)| {
                let names = branches
                    .iter()
                    .map(|branch| format!("refs/heads/{branch}"))
                    .collect();
                (remote, names)
            })
            .collect();
        ask_remote(repo, groups, cx);
        return;
    }
    ask_deletion(repo, refs.iter().map(Picked::from).collect(), cx);
}

/// Works out what the deletion takes away, then asks.
fn ask_deletion(repo: &Entity<RepoState>, picked: Vec<Picked>, cx: &mut App) {
    let looked_at = picked.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(checking("repo.tidy.checking"), cx, move |repo, _, _| {
            repo.inspect_deletion(&looked_at)
        })
    });
    present_when(repo.clone(), work, cx, move |repo, deletion, window, cx| {
        confirm_deletion(repo, picked, deletion, window, cx);
    });
}

fn short(name: &str) -> String {
    name.splitn(3, '/').nth(2).unwrap_or(name).to_owned()
}

fn confirm_deletion(
    repo: &Entity<RepoState>,
    picked: Vec<Picked>,
    deletion: Deletion,
    window: &mut Window,
    cx: &mut App,
) {
    let names = listed(picked.iter().map(|item| short(&item.full_name)), picked.len());
    let loss = match deletion.lonely_commits {
        0 => t!("repo.refs.nothing_lost"),
        count => t!("repo.refs.lonely", count = count),
    };
    let effect = vec![t!("app.impact.delete_effect"), loss];
    let count = picked.len();
    let only_branches = picked
        .iter()
        .all(|item| item.full_name.starts_with("refs/heads/"));
    let (title, confirm) = if only_branches {
        (
            t!("repo.refs.delete_branches_title", count = count),
            t!("repo.refs.delete_branches", count = count),
        )
    } else {
        (
            t!("repo.refs.delete_title", count = count),
            t!("app.common.delete"),
        )
    };
    let blocked: Vec<String> = deletion
        .blocked
        .iter()
        .map(|(name, protection)| format!("{name}: {}", explain_protection(protection)))
        .collect();
    let repo = repo.clone();
    ask(
        Question {
            title,
            blocked: !blocked.is_empty(),
            facts: vec![
                (t!("repo.refs.blocked"), blocked),
                (t!("app.confirm.effect"), effect),
                (t!("app.confirm.scope"), names),
                (t!("app.confirm.undo"), vec![t!("app.impact.undoable")]),
            ],
            confirm,
            danger: true,
            other: None,
        },
        window,
        cx,
        move |_, cx| {
            let (picked, deletion) = (picked.clone(), deletion.clone());
            let name = if only_branches {
                "branch.delete"
            } else {
                "refs.delete"
            };
            run(&repo, Op::new(name), cx, move |repo| {
                repo.delete_refs_planned(&picked, &deletion)
            });
        },
    );
}

/// Deletes a tag on a remote. The local one stays.
pub fn delete_remote_tag(
    repo: &Entity<RepoState>,
    tag: String,
    remote: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let mut names = remote_names(repo, cx).unwrap_or_default();
    let full = format!("refs/tags/{tag}");
    let chosen = remote.or_else(|| if names.len() == 1 { names.pop() } else { None });
    if let Some(remote) = chosen {
        ask_remote(repo, BTreeMap::from([(remote, vec![full])]), cx);
        return;
    }
    if names.is_empty() {
        add_remote(repo, false, window, cx);
        return;
    }
    let repo = repo.clone();
    choose(
        t!("app.remote.choose_title"),
        t!("repo.tag.delete_remote_note", name = tag),
        names,
        window,
        cx,
        move |name, _, cx| {
            ask_remote(&repo, BTreeMap::from([(name.to_owned(), vec![full.clone()])]), cx);
        },
    );
}

/// Looks at what is really there before asking, because the local record may be old.
fn ask_remote(repo: &Entity<RepoState>, groups: BTreeMap<String, Vec<String>>, cx: &mut App) {
    if repo.read(cx).is_busy() {
        return;
    }
    let work = repo.update(cx, |state, cx| {
        state.run(checking("app.publish.checking"), cx, move |repo, cancel, _| {
            let mut found = vec![];
            for (remote, names) in groups {
                let wanted: Vec<&str> = names.iter().map(String::as_str).collect();
                let there = repo.remote_refs(&remote, &wanted, cancel)?;
                let main = repo.default_branch_of(&remote)?;
                let refs: Vec<RemoteRef> = names
                    .into_iter()
                    .filter_map(|name| {
                        let object = there.get(&name)?.clone();
                        Some(RemoteRef { name, object })
                    })
                    .collect();
                if !refs.is_empty() {
                    found.push((remote, refs, main));
                }
            }
            Ok(found)
        })
    });
    present_when(repo.clone(), work, cx, confirm_remote_deletion);
}

type Found = Vec<(String, Vec<RemoteRef>, Option<String>)>;

fn confirm_remote_deletion(repo: &Entity<RepoState>, found: Found, window: &mut Window, cx: &mut App) {
    if found.is_empty() {
        windows::tell(repo, Notification::info(t!("repo.refs.not_there")), cx);
        return;
    }
    let all: Vec<String> = found
        .iter()
        .flat_map(|(remote, refs, _)| {
            refs.iter()
                .map(move |item| format!("{remote}: {}", short(&item.name)))
        })
        .collect();
    let main: Vec<String> = found
        .iter()
        .filter(|(_, refs, main)| {
            main.as_ref()
                .is_some_and(|main| refs.iter().any(|item| item.name == format!("refs/heads/{main}")))
        })
        .map(|(remote, ..)| t!("app.branch.delete_default", remote = remote))
        .collect();
    let mut effect = vec![t!("repo.refs.delete_remote_effect")];
    effect.extend(main);
    let count = all.len();
    let tags = found
        .iter()
        .all(|(_, refs, _)| refs.iter().all(|item| item.name.starts_with("refs/tags/")));
    let repo = repo.clone();
    ask(
        Question {
            title: t!("repo.refs.delete_remote_title", count = count),
            facts: vec![
                (t!("app.confirm.effect"), effect),
                (t!("app.confirm.scope"), listed(all, count)),
                (
                    t!("app.confirm.undo"),
                    vec![t!("app.confirm.remote_not_undoable")],
                ),
            ],
            confirm: t!("app.common.delete"),
            danger: true,
            blocked: false,
            other: None,
        },
        window,
        cx,
        move |_, cx| {
            let found = found.clone();
            let name = if tags {
                "remote.tag.delete"
            } else {
                "remote.branch.delete"
            };
            run_network(&repo, name, cx, move |repo, cancel, progress| {
                found
                    .iter()
                    .try_for_each(|(remote, refs, _)| repo.delete_remote_refs(remote, refs, cancel, progress))
            });
        },
    );
}
