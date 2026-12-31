//! Submodules: adding and removing them, getting them, bringing them to the recorded or the latest commit, and seeing
//! what a new pointer brings. What would go away with one is shown first.

use std::rc::Rc;

use gitxium_core::{
    model::DiffSource,
    submodule::{
        NewSubmodule, PointerChange, Submodule, SubmoduleAddition, SubmoduleEdit, SubmoduleProblem,
        SubmoduleRemoval, SubmoduleState,
    },
};
use gpui_kit::component::{menu::PopupMenu, notification::Notification};

use super::*;
use crate::{
    actions::{
        items, registry,
        target::{FileSource, Files, Object, Target},
    },
    format,
    impact::listed,
    settings::update_settings,
    views::{
        listing,
        sheet::{self, Check, Entered, Part, Sheet},
    },
};

/// No paths means all of them. Those that are not downloaded yet are set up as well.
pub fn update_submodules(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run_network(repo, "submodule.update", cx, move |repo, cancel, progress| {
        repo.update_submodules(&paths, cancel, progress)
    });
}

/// Goes to the newest commit of the branches they follow, which then differs from what is recorded.
pub fn update_submodules_to_latest(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run_network(
        repo,
        "submodule.update_latest",
        cx,
        move |repo, cancel, progress| repo.update_submodules_to_latest(&paths, cancel, progress),
    );
}

pub fn fetch_submodules(repo: &Entity<RepoState>, cx: &mut App) {
    run_network(repo, "submodule.fetch", cx, |repo, cancel, progress| {
        repo.fetch_submodules(&[], cancel, progress)
    });
}

/// Sets up everything that is not downloaded, as the reminder offers it.
pub fn init_missing_submodules(repo: &Entity<RepoState>, cx: &mut App) {
    let missing = missing_submodules(repo, cx);
    if !missing.is_empty() {
        update_submodules(repo, missing, cx);
    }
}

/// Paths of the submodules that are not downloaded.
pub fn missing_submodules(repo: &Entity<RepoState>, cx: &App) -> Vec<String> {
    let modules = repo.read(cx).submodules.value.iter().flat_map(|all| all.iter());
    let missing = modules.filter(|module| module.state == SubmoduleState::NotInitialized);
    missing.map(|module| module.path.clone()).collect()
}

/// Whoever works without some of them does not want to hear about it each time.
pub fn silence_submodules(repo: &Entity<RepoState>, cx: &mut App) {
    let root = repo.read(cx).path();
    update_settings(cx, |settings| settings.silence_submodules(&root));
    repo.update(cx, |_, cx| cx.notify());
}

const URL: usize = 1;
const PATH: usize = 2;
const BRANCH: usize = 3;

fn explain(problem: SubmoduleProblem) -> String {
    match problem {
        SubmoduleProblem::Address => t!("repo.submodule.bad_url"),
        SubmoduleProblem::Password => t!("repo.submodule.has_password"),
        SubmoduleProblem::Folder => t!("repo.submodule.bad_path"),
        SubmoduleProblem::Branch => t!("repo.submodule.bad_branch"),
    }
}

/// Asks for an address, a folder and a branch, then asks the remote what that brings.
pub fn add_submodule(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    ask_submodule(repo, NewSubmodule::default(), window, cx);
}

fn entered_submodule(entered: &Entered) -> NewSubmodule {
    NewSubmodule {
        url: entered.text(URL).to_owned(),
        path: entered.given(PATH),
        branch: entered.given(BRANCH),
        commit: None,
    }
}

fn ask_submodule(repo: &Entity<RepoState>, known: NewSubmodule, window: &mut Window, cx: &mut App) {
    let modules = repo.read(cx).submodules.value.clone().unwrap_or_default();
    let judge = move |entered: &Entered| {
        if entered.text(URL).is_empty() {
            return Err(String::new());
        }
        let path = entered_submodule(entered).check().map_err(explain)?;
        if modules.iter().any(|module| module.path == path) {
            return Err(t!("repo.submodule.path_taken", path = path));
        }
        Ok(t!("repo.submodule.will_be", path = path))
    };
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.submodule.add"),
            parts: vec![
                Part::Note(t!("repo.submodule.add_note")),
                Part::text(
                    t!("app.remote.url"),
                    known.url,
                    "https://example.com/team/library.git",
                ),
                Part::optional_text(
                    t!("repo.submodule.path"),
                    known.path.unwrap_or_default(),
                    t!("repo.submodule.path_hint"),
                ),
                Part::optional_text(
                    t!("repo.submodule.branch"),
                    known.branch.unwrap_or_default(),
                    t!("repo.submodule.branch_hint"),
                ),
                Part::Verdict(Rc::new(judge)),
            ],
            submit: t!("repo.submodule.check"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| look_up_submodule(&repo, entered_submodule(&entered), cx),
    );
}

/// When this fails, the form comes back as it was, so that nothing has to be typed again.
fn look_up_submodule(repo: &Entity<RepoState>, new: NewSubmodule, cx: &mut App) {
    let wanted = new.clone();
    let op = Op {
        quiet: true,
        ..Op::network("repo.submodule.checking")
    };
    let work = repo.update(cx, |state, cx| {
        state.run(op, cx, move |repo, cancel, _| {
            repo.inspect_submodule(&wanted, cancel)
        })
    });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let plan = work.await;
        cx.update(|cx| {
            let shown = repo.clone();
            windows::present(&shown, cx, move |window, cx| match plan {
                Some(plan) => confirm_submodule(&repo, new, plan, window, cx),
                None => ask_submodule(&repo, new, window, cx),
            });
        });
    })
    .detach();
}

fn confirm_submodule(
    repo: &Entity<RepoState>,
    new: NewSubmodule,
    plan: SubmoduleAddition,
    window: &mut Window,
    cx: &mut App,
) {
    let branch = plan.from_branch.clone().unwrap_or_else(|| "HEAD".to_owned());
    let mut parts = vec![
        Part::Note(plan.url.clone()),
        Part::Note(t!(
            "repo.submodule.confirm_commit",
            branch = branch,
            id = format::short_id(&plan.commit)
        )),
        Part::Note(t!("repo.submodule.confirm_stage", path = plan.path)),
    ];
    if plan.reuses {
        parts.push(Part::Note(t!("repo.submodule.confirm_reuse")));
    }
    let new = NewSubmodule {
        commit: Some(plan.commit),
        ..new
    };
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("repo.submodule.confirm_title", name = plan.path),
            parts,
            submit: t!("app.common.add"),
            danger: false,
        },
        window,
        cx,
        move |_, _, cx| {
            let new = new.clone();
            let op = Op {
                undoable: true,
                ..Op::network("submodule.add")
            };
            run_repeatable(&repo, op, cx, move |repo, cancel, progress| {
                repo.add_submodule(&new, cancel, progress).map(drop)
            });
        },
    );
}

pub fn edit_submodule(repo: &Entity<RepoState>, module: &Submodule, window: &mut Window, cx: &mut App) {
    let (url, branch) = (module.url.clone(), module.branch.clone().unwrap_or_default());
    // Only what is different, so that saving one leaves the other alone
    let changes = {
        let (url, branch) = (url.clone(), branch.clone());
        move |entered: &Entered| SubmoduleEdit {
            url: Some(entered.text(URL).to_owned()).filter(|text| *text != url),
            branch: (entered.text(PATH) != branch).then(|| entered.given(PATH)),
        }
    };
    let judged = changes.clone();
    let judge = move |entered: &Entered| {
        let edit = judged(entered);
        edit.check().map_err(explain)?;
        if edit == SubmoduleEdit::default() {
            return Err(String::new());
        }
        Ok(String::new())
    };
    let (repo, path) = (repo.clone(), module.path.clone());
    sheet::open(
        Sheet {
            title: t!("repo.submodule.edit_title", name = path),
            parts: vec![
                Part::Note(t!("repo.submodule.edit_note")),
                Part::text(t!("app.remote.url"), url, ""),
                Part::optional_text(
                    t!("repo.submodule.branch"),
                    branch,
                    t!("repo.submodule.branch_hint"),
                ),
                Part::Verdict(Rc::new(judge)),
            ],
            submit: t!("app.common.save"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let (path, edit) = (path.clone(), changes(&entered));
            run(&repo, Op::new("submodule.edit"), cx, move |repo| {
                repo.edit_submodule(&path, &edit)
            });
        },
    );
}

/// Its tab would be left without a folder, and with it whatever is not saved there.
fn is_open_in_tab(repo: &Entity<RepoState>, path: &str, cx: &mut App) -> bool {
    let full = repo.read(cx).path().join(path);
    let shows = |tab: &windows::ShownTab| tab.path.starts_with(&full) || tab.key.starts_with(&full);
    let is_open = windows::all(cx)
        .iter()
        .any(|window| window.tabs.iter().any(shows));
    if is_open {
        let notice = Notification::warning(t!("repo.submodule.still_open", path = path));
        windows::tell(repo, notice, cx);
    }
    is_open
}

fn inspect_removal(
    repo: &Entity<RepoState>,
    module: &Submodule,
    cx: &mut App,
    show: impl FnOnce(&Entity<RepoState>, SubmoduleRemoval, &mut Window, &mut App) + 'static,
) {
    if is_open_in_tab(repo, &module.path, cx) {
        return;
    }
    let path = module.path.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("repo.submodule.checking"), cx, move |repo, _, _| {
            repo.inspect_submodule_removal(&path)
        })
    });
    present_when(repo.clone(), work, cx, show);
}

/// What is lost for good, and a tick for the changes nobody has committed. Returns where that tick is.
fn describe_loss(removal: &SubmoduleRemoval, parts: &mut Vec<Part>) {
    if !removal.ignored.is_empty() {
        let items = removal.ignored.iter().map(|name| Check {
            label: name.clone(),
            ..Check::default()
        });
        parts.push(Part::Rows {
            label: t!("repo.submodule.ignored"),
            items: items.collect(),
        });
    }
    if removal.changed > 0 {
        parts.push(Part::Checks {
            label: t!("repo.submodule.agree"),
            items: vec![Check {
                label: t!("repo.submodule.discard", count = removal.changed),
                warning: Some(t!("repo.submodule.discard_saved")),
                ..Check::default()
            }],
            required: true,
        });
    }
}

pub fn deinit_submodule(repo: &Entity<RepoState>, module: &Submodule, cx: &mut App) {
    inspect_removal(repo, module, cx, |repo, removal, window, cx| {
        let mut parts = vec![Part::Note(t!("repo.submodule.deinit_note", path = removal.path))];
        if !removal.is_final(false) {
            parts.push(Part::Note(t!("repo.submodule.can_undo")));
        }
        describe_loss(&removal, &mut parts);
        let repo = repo.clone();
        sheet::open(
            Sheet {
                title: t!("repo.submodule.deinit_title", name = removal.path),
                parts,
                submit: t!("repo.submodule.deinit"),
                danger: true,
            },
            window,
            cx,
            move |_, _, cx| {
                let (path, discard) = (removal.path.clone(), removal.changed > 0);
                run(&repo, Op::new("submodule.deinit"), cx, move |repo| {
                    repo.deinit_submodule(&path, discard)
                });
            },
        );
    });
}

pub fn remove_submodule(repo: &Entity<RepoState>, module: &Submodule, cx: &mut App) {
    inspect_removal(repo, module, cx, |repo, removal, window, cx| {
        let mut parts = vec![Part::Note(t!("repo.submodule.remove_note", path = removal.path))];
        let own = removal.unpushed + removal.stashes > 0;
        if own {
            parts.push(Part::Note(t!(
                "repo.submodule.own_kept",
                commits = removal.unpushed,
                stashes = removal.stashes
            )));
        } else if !removal.is_final(false) {
            parts.push(Part::Note(t!("repo.submodule.can_undo")));
        }
        describe_loss(&removal, &mut parts);
        let purge = parts.len();
        if removal.downloaded {
            let hint = if own {
                t!(
                    "repo.submodule.purge_own",
                    commits = removal.unpushed,
                    stashes = removal.stashes
                )
            } else {
                t!("repo.submodule.purge_hint")
            };
            parts.push(Part::toggle(t!("repo.submodule.purge"), hint, false));
        }
        let repo = repo.clone();
        sheet::open(
            Sheet {
                title: t!("repo.submodule.remove_title", name = removal.path),
                parts,
                submit: t!("app.common.remove"),
                danger: true,
            },
            window,
            cx,
            move |entered, _, cx| {
                let purge = entered.toggle(purge);
                // The form names what would be lost either way, and cannot be sent without a tick for the changes. What
                // came up since then is not agreed to.
                let removal = removal.clone();
                run(&repo, Op::new("submodule.remove"), cx, move |repo| {
                    repo.remove_inspected_submodule(&removal, purge)
                });
            },
        );
    });
}

pub fn sync_submodules(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    let op = Op {
        undoable: false,
        ..Op::new("submodule.sync")
    };
    run(repo, op, cx, move |repo| repo.sync_submodules(&paths));
}

/// What is checked out now compared with what is recorded.
pub fn show_submodule_commits(repo: &Entity<RepoState>, module: &Submodule, cx: &mut App) {
    show_pointers(repo, DiffSource::Unstaged, module.path.clone(), cx);
}

/// What the change of a submodule in a list of files means.
pub fn show_pointer_change(repo: &Entity<RepoState>, files: &Files, cx: &mut App) {
    let Some(file) = files.single() else {
        return;
    };
    let source = match &files.source {
        FileSource::Commit(id) | FileSource::Tree(id) => DiffSource::Commit { id: id.clone() },
        FileSource::Staged => DiffSource::Staged,
        FileSource::Unstaged | FileSource::Conflicts => DiffSource::Unstaged,
        FileSource::Worktree => DiffSource::Worktree,
    };
    show_pointers(repo, source, file.path.clone(), cx);
}

fn show_pointers(repo: &Entity<RepoState>, source: DiffSource, path: String, cx: &mut App) {
    let shown = path.clone();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("repo.submodule.checking"), cx, move |repo, _, _| {
            let ends = repo.submodule_pointers(&source, &path)?;
            let change = repo.submodule_commits(&path, ends[0].as_deref(), ends[1].as_deref())?;
            Ok((ends, change))
        })
    });
    present_when(repo.clone(), work, cx, move |repo, (ends, change), window, cx| {
        if change.missing {
            windows::tell(repo, Notification::warning(t!("repo.submodule.missing")), cx);
            return;
        }
        let ends = ends.map(|end| end.map_or_else(|| "–".to_owned(), |id| format::short_id(&id).to_owned()));
        listing::open(
            t!("repo.submodule.commits_title", name = shown),
            Some(ends.join(" → ")),
            sections(&change),
            window,
            cx,
        );
    });
}

fn sections(change: &PointerChange) -> Vec<(String, Vec<String>)> {
    let lines = |commits: &[gitxium_core::publish::PushCommit], count: usize| {
        listed(
            commits
                .iter()
                .map(|commit| format!("{} {}", format::short_id(&commit.id), commit.subject)),
            count,
        )
    };
    vec![
        (
            t!("repo.submodule.added", count = change.added_count),
            lines(&change.added, change.added_count),
        ),
        (
            t!("repo.submodule.removed", count = change.removed_count),
            lines(&change.removed, change.removed_count),
        ),
    ]
}

/// The entries about a submodule for the menu of a file that is one.
pub fn with_submodule_item(menu: PopupMenu, target: &Target, cx: &App) -> PopupMenu {
    let Object::Files(files) = &target.object else {
        return menu;
    };
    let Some(file) = files.single().filter(|file| file.is_submodule) else {
        return menu;
    };
    let repo = target.repo.as_ref().and_then(|repo| repo.upgrade());
    let menu = match repo.and_then(|repo| submodule_target(&repo, &file.path, cx)) {
        Some(module) => items(menu, &[&registry::OPEN_SUBMODULE], &module, cx),
        // An old version may have one that is gone now
        None => menu,
    };
    items(menu, &[&registry::POINTER_CHANGE], target, cx)
}

/// The submodule that is in this folder now.
pub fn submodule_target(repo: &Entity<RepoState>, path: &str, cx: &App) -> Option<Target> {
    let modules = repo.read(cx).submodules.value.as_ref()?;
    let module = modules.iter().find(|module| module.path == path)?;
    Some(Target::new(repo, Object::Submodule(module.clone())))
}
