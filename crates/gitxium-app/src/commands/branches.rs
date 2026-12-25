//! Several branches and tags at once, and what happens to them on a remote.

use std::collections::BTreeMap;

use gitxium_core::branches::{Deletion, Picked, Protection, RemoteRef, TidyBranch, TidyPlan};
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

/// Lists branches that are done with and deletes the ticked ones, as one step.
pub fn tidy_branches(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    let work = repo.update(cx, |state, cx| {
        state.run(checking("repo.tidy.checking"), cx, |repo, _, _| repo.tidy_plan())
    });
    present_when(repo.clone(), work, cx, offer_tidying);
}

fn offer_tidying(repo: &Entity<RepoState>, plan: TidyPlan, window: &mut Window, cx: &mut App) {
    if plan.branches.iter().all(|branch| branch.protection.is_some()) {
        windows::tell(repo, Notification::info(t!("repo.tidy.nothing")), cx);
        return;
    }
    let items = plan
        .branches
        .iter()
        .map(|branch| Check {
            label: branch.name.clone(),
            detail: describe(branch),
            // Only what loses nothing is ticked beforehand
            checked: branch.merged && branch.protection.is_none(),
            blocked: branch.protection.as_ref().map(explain_protection),
        })
        .collect();
    let main = plan.main.clone().unwrap_or_default();
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.tidy.title"),
            parts: vec![
                Part::Note(t!("repo.tidy.note", name = main)),
                Part::Checks {
                    label: t!("app.sidebar.branches"),
                    items,
                    required: true,
                },
            ],
            submit: t!("app.common.delete"),
            danger: true,
        },
        window,
        cx,
        move |entered, _, cx| {
            let picked: Vec<Picked> = entered
                .checks(1)
                .iter()
                .filter_map(|ix| plan.branches.get(*ix))
                .map(|branch| Picked {
                    full_name: format!("refs/heads/{}", branch.name),
                    target: branch.target.clone(),
                })
                .collect();
            run(&repo, Op::new("branch.delete"), cx, move |repo| {
                repo.delete_refs(&picked)
            });
        },
    );
}

fn describe(branch: &TidyBranch) -> String {
    let mut facts = vec![format::relative(branch.time)];
    if branch.merged {
        facts.push(t!("repo.tidy.merged"));
    }
    if branch.upstream_gone {
        facts.push(t!("app.branch.gone"));
    }
    if branch.lonely_commits > 0 {
        facts.push(t!("repo.refs.lonely", count = branch.lonely_commits));
    }
    facts.join(" · ")
}

/// Sends the selected branches and tags, after showing what that publishes.
pub fn push_refs(repo: &Entity<RepoState>, refs: &[RefInfo], window: &mut Window, cx: &mut App) {
    let names: Vec<String> = refs.iter().map(|info| info.full_name.clone()).collect();
    let mut remotes = remote_names(repo, cx).unwrap_or_default();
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
    let picked: Vec<Picked> = refs.iter().map(Picked::from).collect();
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
    let mut effect = vec![t!("app.impact.delete_effect")];
    if deletion.lonely_commits > 0 {
        effect.push(t!("repo.refs.lonely", count = deletion.lonely_commits));
    }
    let blocked: Vec<String> = deletion
        .blocked
        .iter()
        .map(|(name, protection)| format!("{name}: {}", explain_protection(protection)))
        .collect();
    let repo = repo.clone();
    ask(
        Question {
            title: t!("repo.refs.delete_title", count = picked.len()),
            blocked: !blocked.is_empty(),
            facts: vec![
                (t!("repo.refs.blocked"), blocked),
                (t!("app.confirm.effect"), effect),
                (t!("app.confirm.scope"), names),
                (t!("app.confirm.undo"), vec![t!("app.impact.undoable")]),
            ],
            confirm: t!("app.common.delete"),
            danger: true,
            other: None,
        },
        window,
        cx,
        move |_, cx| {
            let picked = picked.clone();
            run(&repo, Op::new("refs.delete"), cx, move |repo| {
                repo.delete_refs(&picked)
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
