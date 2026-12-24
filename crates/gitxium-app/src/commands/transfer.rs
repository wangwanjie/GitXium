//! Fetching and pulling with a say in the details, and completing a copy that was cloned in part.

use gitxium_core::remote::{FetchOptions, PullOptions, TagFetch};

use super::*;
use crate::views::sheet::{self, Part, Sheet};

pub fn fetch_with_options(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let names = remote_names(repo, cx).unwrap_or_default();
    if names.is_empty() {
        add_remote(repo, false, window, cx);
        return;
    }
    let mut remotes = vec![(t!("repo.fetch.all"), String::new())];
    remotes.extend(names.iter().map(|name| (name.clone(), String::new())));
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.fetch.title"),
            parts: vec![
                Part::Choice {
                    label: t!("app.remote.name"),
                    options: remotes,
                    selected: 0,
                },
                Part::toggle(t!("repo.fetch.prune"), t!("repo.fetch.prune_hint"), true),
                Part::Choice {
                    label: t!("app.sidebar.tags"),
                    options: vec![
                        (t!("repo.fetch.tags_auto"), String::new()),
                        (t!("repo.fetch.tags_all"), String::new()),
                        (t!("repo.fetch.tags_none"), String::new()),
                    ],
                    selected: 0,
                },
            ],
            submit: t!("app.command.fetch"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let options = FetchOptions {
                remote: entered
                    .choice(0)
                    .checked_sub(1)
                    .and_then(|ix| names.get(ix).cloned()),
                keep_deleted: !entered.toggle(1),
                tags: match entered.choice(2) {
                    1 => TagFetch::All,
                    2 => TagFetch::None,
                    _ => TagFetch::Auto,
                },
            };
            run_network(&repo, "fetch", cx, move |repo, cancel, progress| {
                repo.fetch_with(&options, cancel, progress)
            });
        },
    );
}

pub fn pull_with_options(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    const MODES: [PullMode; 4] = [
        PullMode::FastForward,
        PullMode::Merge,
        PullMode::NoFastForward,
        PullMode::Rebase,
    ];
    let state = repo.read(cx);
    let upstream = state
        .status()
        .and_then(|status| status.upstream.clone())
        .unwrap_or_default();
    let changed = state.change_count() > 0;
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.pull.title", name = upstream),
            parts: vec![
                Part::Choice {
                    label: t!("repo.pull.mode"),
                    options: vec![
                        (t!("app.pull.fast_forward"), t!("repo.pull.fast_forward_hint")),
                        (t!("repo.pull.merge"), t!("repo.pull.merge_hint")),
                        (t!("repo.pull.no_ff"), t!("repo.pull.no_ff_hint")),
                        (t!("app.pull.rebase"), t!("repo.pull.rebase_hint")),
                    ],
                    selected: 1,
                },
                Part::toggle(t!("repo.pull.autostash"), t!("repo.pull.autostash_hint"), changed),
            ],
            submit: t!("app.command.pull"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let options = PullOptions {
                mode: MODES[entered.choice(0).min(MODES.len() - 1)],
                autostash: entered.toggle(1),
            };
            run_network(&repo, "pull", cx, move |repo, cancel, progress| {
                repo.pull_with(options, cancel, progress)
            });
        },
    );
}

/// Downloads the history that was left out when cloning.
pub fn complete_history(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let mut names = remote_names(repo, cx).unwrap_or_default();
    let start = |repo: &Entity<RepoState>, remote: String, cx: &mut App| {
        run_network(repo, "fetch.unshallow", cx, move |repo, cancel, progress| {
            repo.unshallow(&remote, cancel, progress)
        });
    };
    match names.len() {
        0 => add_remote(repo, false, window, cx),
        1 => start(repo, names.remove(0), cx),
        _ => {
            let repo = repo.clone();
            choose(
                t!("app.remote.choose_title"),
                t!("repo.shallow.note"),
                names,
                window,
                cx,
                move |name, _, cx| start(&repo, name.to_owned(), cx),
            );
        }
    }
}

/// Chooses the folders that are checked out.
pub fn edit_sparse(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("repo.sparse.checking"), cx, |repo, _, _| {
            Ok((repo.sparse_checkout()?, repo.folders_in("")?))
        })
    });
    present_when(
        repo.clone(),
        work,
        cx,
        |repo, (current, mut folders), window, cx| {
            if current.by_folder {
                // Deeper ones that are chosen already can be taken out here as well
                for folder in &current.folders {
                    if !folders.contains(folder) {
                        folders.push(folder.clone());
                    }
                }
                folders.sort();
            }
            let items = folders
                .iter()
                .map(|folder| sheet::Check {
                    label: folder.clone(),
                    checked: current.by_folder && current.folders.contains(folder),
                    ..sheet::Check::default()
                })
                .collect();
            let mut parts = vec![Part::Note(t!("repo.sparse.note"))];
            if current.enabled && !current.by_folder {
                parts.push(Part::Note(t!(
                    "repo.sparse.patterns",
                    list = current.folders.join(", ")
                )));
            }
            let checks = parts.len();
            parts.push(Part::Checks {
                label: t!("repo.sparse.folders"),
                items,
                required: false,
            });
            parts.push(Part::optional_text(
                t!("repo.sparse.more"),
                "",
                "apps/web, libs/ui",
            ));
            let repo = repo.clone();
            sheet::open(
                Sheet {
                    title: t!("repo.sparse.title"),
                    parts,
                    submit: t!("app.common.save"),
                    danger: false,
                },
                window,
                cx,
                move |entered, _, cx| {
                    let mut chosen: Vec<String> = entered
                        .checks(checks)
                        .iter()
                        .filter_map(|ix| folders.get(*ix).cloned())
                        .collect();
                    chosen.extend(split_list(entered.text(checks + 1)));
                    let op = Op {
                        undoable: true,
                        ..Op::network("sparse.set")
                    };
                    repo.update(cx, |state, cx| {
                        state
                            .run(op, cx, move |repo, cancel, progress| {
                                repo.set_sparse_folders(&chosen, cancel, progress)
                            })
                            .detach();
                    });
                },
            );
        },
    );
}

/// Names separated by commas.
pub fn split_list(text: &str) -> Vec<String> {
    text.split([',', '，', '\n'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn disable_sparse(repo: &Entity<RepoState>, cx: &mut App) {
    let op = Op {
        undoable: true,
        ..Op::network("sparse.disable")
    };
    repo.update(cx, |state, cx| {
        state
            .run(op, cx, |repo, cancel, progress| {
                repo.disable_sparse(cancel, progress)
            })
            .detach();
    });
}
