//! Traps of merging: the same conflict again and again, changes a revert keeps out, and commits that never came over.

use gitxium_core::{integration::Strategy, model::Oid, sequence::ReplayAction};
use gpui_kit::component::{
    Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    notification::Notification,
};

use super::*;
use crate::views::{integration, missing, replay};

/// Switches the memory of Git for resolutions. Answers whether it went through.
pub fn remember_conflicts(repo: &Entity<RepoState>, on: bool, cx: &mut App) -> gpui_kit::Task<Option<()>> {
    let name = if on {
        "conflict.remember"
    } else {
        "conflict.ignore"
    };
    repo.update(cx, |state, cx| {
        // Whoever has decided is not asked again
        state.memory_offered = true;
        state.run(Op::new(name), cx, move |repo, _, _| repo.remember_conflicts(on))
    })
}

/// Explains the switch and asks to turn it the other way.
pub fn toggle_memory(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    inspect(
        repo,
        window,
        cx,
        Repository::remembers_conflicts,
        |repo, on, window, cx| {
            let spec = Confirmation {
                title: if on {
                    t!("merge_traps.memory.off_title")
                } else {
                    t!("merge_traps.memory.on_title")
                },
                effect: if on {
                    t!("merge_traps.memory.off_effect")
                } else {
                    t!("merge_traps.memory.hint")
                },
                scope: t!("merge_traps.memory.scope"),
                undo: t!("merge_traps.memory.undo"),
                confirm: if on {
                    t!("merge_traps.memory.turn_off")
                } else {
                    t!("merge_traps.memory.turn_on")
                },
            };
            let repo = repo.clone();
            confirm(spec, window, cx, move |_, cx| {
                remember_conflicts(&repo, !on, cx).detach();
            });
        },
    );
}

/// After a conflict was resolved: offers to remember it. Once for each repository, until the application ends.
pub fn offer_memory(repo: &Entity<RepoState>, cx: &mut App) {
    if repo.read(cx).memory_offered {
        return;
    }
    let core = repo.read(cx).repo.clone();
    let asked = cx.background_spawn(async move { core.remembers_conflicts() });
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        if !matches!(asked.await, Ok(false)) {
            return;
        }
        cx.update(|cx| {
            // Another conflict may have been resolved in the meantime
            if repo.update(cx, |state, _| std::mem::replace(&mut state.memory_offered, true)) {
                return;
            }
            let state = repo.clone();
            let notice = Notification::info(t!("merge_traps.memory.offer")).action(move |_, _, cx| {
                let state = state.clone();
                Button::new("offer-remember")
                    .small()
                    .primary()
                    .label(t!("merge_traps.memory.turn_on"))
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        notice.dismiss(window, cx);
                        remember_conflicts(&state, true, cx).detach();
                    }))
            });
            windows::tell(&repo, notice, cx);
        });
    })
    .detach();
}

/// For somebody who misses code after a merge: looks whether a revert keeps it out, and offers to bring it back.
pub fn find_taken_back(repo: &Entity<RepoState>, info: &RefInfo, window: &mut Window, cx: &mut App) {
    let (source, name) = (info.full_name.clone(), info.name.clone());
    inspect(
        repo,
        window,
        cx,
        move |repo| {
            let plan = repo.integration_plan(&source)?;
            let search = repo.taken_back_for(&plan, Strategy::Merge, &Cancel::new())?;
            Ok((plan, search))
        },
        move |repo, (plan, search), window, cx| {
            if !search.found.is_empty() {
                integration::open(repo, plan, window, cx);
                return;
            }
            let mut text = t!("merge_traps.taken.none", name = name);
            if search.incomplete {
                text = format!("{text} {}", t!("merge_traps.taken.incomplete"));
            }
            window.push_notification(Notification::info(text), cx);
        },
    );
}

/// Lists what `source` has and the current branch lacks.
pub fn missing_commits(repo: &Entity<RepoState>, info: &RefInfo, window: &mut Window, cx: &mut App) {
    let refs = repo.read(cx).refs.value.as_ref();
    let head = refs.and_then(|refs| refs.head().map(|info| CompareEnd::reference(info)));
    missing::open(
        repo,
        CompareEnd::reference(info),
        head.unwrap_or_else(CompareEnd::head),
        window,
        cx,
    );
}

/// Previews copying commits that were picked one by one, so those count that only seem to be included.
pub fn copy_missing(repo: &Entity<RepoState>, commits: Vec<Oid>, window: &mut Window, cx: &mut App) {
    let wanted = commits.clone();
    inspect(
        repo,
        window,
        cx,
        move |repo| repo.replay_plan(ReplayAction::CherryPick, &commits),
        move |repo, plan, window, cx| replay::open_with(repo, plan, &wanted, window, cx),
    );
}
