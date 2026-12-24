//! Organizing history, copying and reverting several commits, and integrating branches.

use gitxium_core::{conflict::Resolution, sequence::ReplayAction};
use gpui_kit::Modifiers;

use super::*;
use crate::{
    actions::{
        registry,
        scene::Scene,
        target::{Kind, Object},
    },
    commands,
    settings::SpaceKey,
    state::RepoState,
};

fn state(ui: &Ui, cx: &App) -> Entity<RepoState> {
    ui.shell.read(cx).workspace().unwrap().read(cx).state.clone()
}

fn subjects(repo: &TestRepo) -> String {
    repo.git(&["log", "--reverse", "--format=%s"]).replace('\n', ",")
}

/// `base`, then five attempts at two things.
fn attempts() -> TestRepo {
    let repo = TestRepo::new();
    for (path, text, message) in [
        ("base", "0", "base"),
        ("login", "1", "login"),
        ("docs", "1", "docs"),
        ("login", "2", "fix login"),
        ("docs", "2", "fix docs"),
        ("login", "3", "fix login again"),
    ] {
        repo.commit(path, text, message);
    }
    repo
}

async fn organize(ui: &Ui, cx: &mut TestAppContext, base: &str) {
    ui.wait_for(cx, "sync").await;
    ui.act(cx, |window, cx| {
        let state = state(ui, cx);
        commands::organize_history(&state, base.into(), window, cx);
    });
}

#[gpui_kit::test]
async fn five_attempts_are_organized_into_two_from_the_keyboard(cx: &mut TestAppContext) {
    let repo = attempts();
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let ui = Ui::repo(cx, &repo, false).await;
    organize(&ui, cx, "HEAD~5").await;
    ui.wait_for(cx, "draft:4").await;
    // login, docs, fix login, fix docs, fix login again: move docs down behind both login fixes
    for key in ["down", "alt-down", "alt-down", "alt-down"] {
        ui.press(cx, key);
    }
    // login, fix login, fix docs, again, docs: move "fix docs" last
    for key in [
        "up", "up", "alt-down", "alt-down", "f", "up", "up", "f", "up", "s",
    ] {
        ui.press(cx, key);
    }
    ui.press(cx, "enter");
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("Log in", cx));
    assert_eq!(
        subjects(&repo),
        "base,login,docs,fix login,fix docs,fix login again"
    );
    ui.click(cx, "draft-apply");
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    ui.click(cx, "ok");
    ui.wait_for(cx, "rewrite-result").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD^{tree}"]), tree);
    assert_eq!(subjects(&repo), "base,Log in,docs");
    ui.click(cx, "close-result");
    ui.wait_gone(cx, "rewrite-view").await;
    repo.repo.undo().unwrap();
    assert_eq!(
        subjects(&repo),
        "base,login,docs,fix login,fix docs,fix login again"
    );
}

#[gpui_kit::test]
async fn dragging_reorders_and_cancelling_writes_nothing(cx: &mut TestAppContext) {
    let repo = attempts();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let objects = repo.git(&["count-objects"]);
    let ui = Ui::repo(cx, &repo, false).await;
    organize(&ui, cx, "HEAD~3").await;
    ui.wait_for(cx, "draft:2").await;
    let label = |ui: &Ui, cx: &mut TestAppContext, row: &str| {
        let row = id(row.to_owned());
        ui.act(cx, |window, _| {
            window.find(row).label().unwrap_or_default().to_string()
        })
    };
    assert!(label(&ui, cx, "draft:0").contains("fix login"));
    ui.act(cx, |window, cx| window.drag_to("draft:0", "draft:2", cx));
    assert!(label(&ui, cx, "draft:2").ends_with("fix login"));
    ui.press(cx, primary!("z"));
    assert!(label(&ui, cx, "draft:0").ends_with("fix login"));
    ui.press(cx, primary!("shift-z"));
    assert!(label(&ui, cx, "draft:2").ends_with("fix login"));
    ui.click(cx, "draft-reset");
    assert!(label(&ui, cx, "draft:0").ends_with("fix login"));
    ui.click(cx, "draft-undo");

    // Escape asks before the arrangement is lost, and keeping it is possible
    ui.press(cx, "escape");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    assert!(label(&ui, cx, "draft:2").ends_with("fix login"));
    ui.click(cx, "draft-cancel");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_gone(cx, "rewrite-view").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["count-objects"]), objects);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

/// In lists of files P previews while Space stages, but here it picks.
#[gpui_kit::test]
async fn the_plan_keeps_its_own_keys_in_both_schemes(cx: &mut TestAppContext) {
    let repo = attempts();
    let ui = Ui::repo(cx, &repo, false).await;
    for space in [SpaceKey::Classic, SpaceKey::Preview] {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.space = space);
        });
        organize(&ui, cx, "HEAD~3").await;
        ui.wait_for(cx, "draft:2").await;
        let label = |cx: &mut TestAppContext| {
            ui.act(cx, |window, _| {
                window.find("draft:1").label().unwrap_or_default().to_string()
            })
        };
        let picked = label(cx);
        ui.press(cx, "down");
        ui.press(cx, "d");
        assert_ne!(label(cx), picked);
        ui.press(cx, "space");
        assert_ne!(label(cx), picked);
        ui.press(cx, "p");
        assert_eq!(label(cx), picked);
        assert!(ui.act(cx, |window, _| window.try_find("quick-preview").is_none()));
        ui.press(cx, "escape");
        ui.wait_gone(cx, "rewrite-view").await;
    }
}

#[gpui_kit::test]
async fn a_change_during_editing_is_not_overwritten(cx: &mut TestAppContext) {
    let repo = attempts();
    let ui = Ui::repo(cx, &repo, false).await;
    organize(&ui, cx, "HEAD~3").await;
    ui.wait_for(cx, "draft:2").await;
    ui.press(cx, "down");
    ui.press(cx, "d");
    ui.click(cx, "draft-apply");
    ui.wait_for(cx, "ok").await;
    let newer = repo.commit("elsewhere", "x", "by an agent");
    ui.click(cx, "ok");
    ui.wait_for(cx, "draft-reload").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), newer);
    ui.click(cx, "draft-reload");
    ui.wait_for(cx, "draft:3").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "rewrite-view").await;
}

#[gpui_kit::test]
async fn a_new_branch_for_pushed_commits_does_not_throw_the_draft_away(cx: &mut TestAppContext) {
    let repo = attempts();
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD~1"]);
    let ui = Ui::repo(cx, &repo, false).await;
    organize(&ui, cx, "HEAD~3").await;
    ui.wait_for(cx, "draft:2").await;
    ui.press(cx, "down");
    ui.press(cx, "d");
    ui.click(cx, "draft-branch");
    // The question about the draft comes first
    ui.wait_for(cx, "ok").await;
    assert!(ui.act(cx, |window, _| window.try_find("rewrite-view").is_some()));
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

#[gpui_kit::test]
async fn merges_are_explained_instead_of_flattened(cx: &mut TestAppContext) {
    let repo = attempts();
    repo.git(&["switch", "-qc", "side", "HEAD~1"]);
    repo.commit("side", "x", "side");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "side"]);
    let ui = Ui::repo(cx, &repo, false).await;
    organize(&ui, cx, "HEAD~3").await;
    ui.wait_for(cx, "rewrite-blocked").await;
    assert!(ui.act(cx, |window, _| window.try_find("draft-apply").is_none()));
}

/// A rebase that stopped before the window was opened, as after a restart.
fn stopped_rebase() -> (TestRepo, String) {
    let repo = attempts();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let plan = repo.repo.rebase_plan("HEAD~3").unwrap();
    use gitxium_core::integrate::{RebaseAction, RebaseStep};
    let step = |ix: usize, action| RebaseStep {
        action,
        commit: plan.commits[ix].id.clone(),
        message: None,
    };
    let steps = [
        step(1, RebaseAction::Pick),
        step(0, RebaseAction::Drop),
        step(2, RebaseAction::Pick),
    ];
    assert!(repo.repo.rebase_planned(&plan, &steps).is_err());
    (repo, head)
}

#[gpui_kit::test]
async fn a_stopped_rebase_goes_on_after_a_restart(cx: &mut TestAppContext) {
    let (repo, _) = stopped_rebase();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "ongoing").await;
    ui.wait_for(cx, "sequence").await;
    ui.click(cx, "sequence-details");
    ui.wait_for(cx, "sequence-list").await;
    ui.click(cx, "sequence-close");
    ui.wait_gone(cx, "sequence-list").await;
    repo.repo.resolve_conflict("login", &Resolution::Theirs).unwrap();
    ui.press(cx, primary!("r"));
    ui.wait(cx, |_, cx| {
        state(&ui, cx)
            .read(cx)
            .status()
            .is_some_and(|status| status.conflicts.is_empty())
    })
    .await;
    ui.click(cx, "ongoing-continue");
    ui.wait_for(cx, "rewrite-result").await;
    assert_eq!(subjects(&repo), "base,login,docs,fix docs,fix login again");
    ui.wait_gone(cx, "sequence").await;
}

#[gpui_kit::test]
async fn a_stopped_rebase_is_aborted_after_a_restart(cx: &mut TestAppContext) {
    let (repo, head) = stopped_rebase();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "ongoing").await;
    ui.click(cx, "ongoing-abort");
    ui.wait_gone(cx, "ongoing").await;
    assert_eq!(repo.git(&["rev-parse", "main"]), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

/// `main` for maintenance; three fixes on `dev`, the second of which conflicts.
fn fixes() -> (TestRepo, [String; 3]) {
    let repo = TestRepo::new();
    repo.commit("app", "1\n", "release");
    repo.git(&["switch", "-qc", "dev"]);
    let ids = [
        repo.commit("one", "x", "fix one"),
        repo.commit("app", "2\n", "fix two"),
        repo.commit("three", "x", "fix three"),
    ];
    repo.git(&["switch", "-q", "main"]);
    repo.commit("app", "maintenance\n", "maintenance");
    (repo, ids)
}

#[gpui_kit::test]
async fn selected_fixes_are_copied_and_a_skip_is_explained(cx: &mut TestAppContext) {
    let (repo, [one, two, three]) = fixes();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &one).await;
    let secondary = Modifiers::secondary_key;
    ui.click(cx, &one);
    for commit in [&three, &two] {
        let commit = id(commit.clone());
        ui.act(cx, |window, cx| {
            let modifiers = secondary(cx);
            window.click_with_modifiers(commit, modifiers, cx);
        });
    }
    ui.wait_for(cx, "history-selection").await;
    ui.click(cx, "selection-cherry-pick");
    ui.wait_for(cx, "replay:2").await;
    assert_eq!(subjects(&repo), "release,maintenance");
    ui.click(cx, "replay-apply");
    ui.wait_for(cx, "sequence").await;
    assert_eq!(subjects(&repo), "release,maintenance,fix one");
    ui.click(cx, "ongoing-skip");
    ui.wait_for(cx, "ok").await;
    assert_eq!(subjects(&repo), "release,maintenance,fix one");
    ui.click(cx, "ok");
    ui.wait_gone(cx, "ongoing").await;
    assert_eq!(subjects(&repo), "release,maintenance,fix one,fix three");
}

#[gpui_kit::test]
async fn a_range_is_selected_from_the_keyboard_and_reverted(cx: &mut TestAppContext) {
    let repo = attempts();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &head).await;
    ui.click(cx, &head);
    ui.press(cx, "shift-down");
    ui.press(cx, "shift-down");
    ui.press(cx, "shift-up");
    ui.wait_for(cx, "history-selection").await;
    // Escape gives up the selection only
    ui.press(cx, "escape");
    ui.wait_gone(cx, "history-selection").await;
    ui.click(cx, &head);
    ui.press(cx, "shift-down");
    ui.click(cx, "selection-revert");
    ui.wait_for(cx, "replay:1").await;
    ui.click(cx, "replay-cancel");
    ui.wait_gone(cx, "replay-view").await;
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    ui.click(cx, "selection-revert");
    ui.wait_for(cx, "replay:1").await;
    ui.click(cx, "replay-apply");
    ui.wait(cx, |_, _| repo.git(&["rev-list", "--count", "HEAD"]) == "8")
        .await;
    assert_eq!((repo.read("login"), repo.read("docs")), ("2".into(), "1".into()));
}

#[gpui_kit::test]
async fn commits_that_are_there_already_start_unselected(cx: &mut TestAppContext) {
    let (repo, [one, _, three]) = fixes();
    repo.git(&["cherry-pick", &one]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    ui.act(cx, |window, cx| {
        let state = state(&ui, cx);
        commands::replay(&state, ReplayAction::CherryPick, vec![three, one], window, cx);
    });
    ui.wait_for(cx, "replay:1").await;
    ui.act(cx, |window, _| {
        assert_eq!(window.within("replay:0").find("include").checked(), Some(false));
        assert_eq!(window.within("replay:1").find("include").checked(), Some(true));
    });
    ui.click(cx, "replay-apply");
    ui.wait_subject(cx, &repo, "fix three").await;
    assert_eq!(subjects(&repo), "release,maintenance,fix one,fix three");
}

#[gpui_kit::test]
async fn a_strategy_is_chosen_before_branches_are_combined(cx: &mut TestAppContext) {
    let (repo, _) = fixes();
    repo.git(&["switch", "-qc", "topic", "main~"]);
    repo.commit("topic", "x", "topic");
    repo.git(&["switch", "-q", "main"]);
    let topic = repo.git(&["rev-parse", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let open = |cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            let state = state(&ui, cx);
            commands::integrate(&state, "topic".into(), window, cx);
        });
    };
    open(cx);
    ui.wait_for(cx, "integration-view").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "integration-view").await;
    assert_eq!(subjects(&repo), "release,maintenance");
    open(cx);
    ui.wait_for(cx, "integration-view").await;
    ui.act(cx, |window, cx| window.click(("strategy", 4usize), cx));
    ui.click(cx, "integrate-apply");
    ui.wait(cx, |_, _| subjects(&repo) == "release,topic,maintenance")
        .await;
    assert_eq!(repo.git(&["rev-parse", "topic"]), topic);
}

#[gpui_kit::test]
async fn deleting_a_branch_asks_only_when_commits_would_be_lost(cx: &mut TestAppContext) {
    let (repo, _) = fixes();
    repo.git(&["branch", "merged"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let delete = |cx: &mut TestAppContext, name: &'static str| {
        ui.act(cx, |window, cx| {
            let state = state(&ui, cx);
            let refs = state.read(cx).refs.value.clone().unwrap();
            let info = refs.refs.iter().find(|info| info.name == name).unwrap();
            commands::delete_ref(&state, info, window, cx);
        });
    };
    ui.wait(cx, |_, cx| state(&ui, cx).read(cx).refs.value.is_some())
        .await;
    delete(cx, "merged");
    ui.wait(cx, |_, _| repo.git(&["branch", "--list", "merged"]).is_empty())
        .await;
    // Nothing would be lost, but a remote calls it the default
    repo.git(&["update-ref", "refs/remotes/origin/old", "main"]);
    repo.git(&[
        "symbolic-ref",
        "refs/remotes/origin/HEAD",
        "refs/remotes/origin/old",
    ]);
    repo.git(&["branch", "old"]);
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, "refs/heads/old").await;
    delete(cx, "old");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    delete(cx, "dev");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    assert!(!repo.git(&["branch", "--list", "dev"]).is_empty());
    delete(cx, "dev");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| repo.git(&["branch", "--list", "dev"]).is_empty())
        .await;
}

#[gpui_kit::test]
async fn organizing_starts_from_the_palette_with_the_selected_commit(cx: &mut TestAppContext) {
    let repo = attempts();
    let (head, base) = (
        repo.git(&["rev-parse", "HEAD"]),
        repo.git(&["rev-parse", "HEAD~2"]),
    );
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &head).await;
    ui.click(cx, &head);
    ui.perform(cx, &registry::ORGANIZE);
    assert!(ui.refusal(cx).starts_with("No commits come after this one"));
    ui.click(cx, &base);
    ui.palette(cx, "squash fixup");
    ui.press(cx, "enter");
    ui.wait_for(cx, "draft:1").await;
    assert!(ui.act(cx, |window, _| window.try_find("draft:2").is_none()));
}

#[gpui_kit::test]
async fn commands_from_anywhere_mean_all_selected_commits(cx: &mut TestAppContext) {
    let repo = attempts();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &head).await;
    ui.click(cx, &head);
    ui.press(cx, "shift-down");
    ui.wait_for(cx, "history-selection").await;
    // A command for one commit must not quietly take the focused one
    ui.perform(cx, &registry::RESET_HARD);
    assert_eq!(ui.refusal(cx), "Works on one commit at a time");
    ui.perform(cx, &registry::COPY_COMMIT);
    let copied = ui.act(cx, |_, cx| cx.read_from_clipboard()?.text()).unwrap();
    assert_eq!(copied, repo.git(&["log", "-2", "--format=%H"]));
    ui.open_menu(cx, &head);
    ui.menu_entry(cx, "Copy commit IDs");
    ui.choose(cx, "Revert");
    ui.wait_for(cx, "replay:1").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "replay-view").await;
    ui.perform(cx, &registry::REVERT);
    ui.wait_for(cx, "replay:1").await;
}

#[gpui_kit::test]
async fn unfinished_operations_rule_out_new_ones_with_a_reason(cx: &mut TestAppContext) {
    let (repo, _) = stopped_rebase();
    repo.repo.resolve_conflict("login", &Resolution::Theirs).unwrap();
    let base = repo.git(&["rev-parse", "HEAD~"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "ongoing").await;
    ui.act(cx, |_, cx| {
        let state = state(&ui, cx);
        let scene = Scene::of(Some(state.read(cx)), cx);
        let several = Object::Commits(vec![base.clone(), "0".repeat(40)]);
        let one = Object::Commit(base.clone());
        assert_eq!(registry::ORGANIZE.wants, Some(Kind::Commit));
        for (command, object) in [
            (&registry::ORGANIZE, &one),
            (&registry::INTEGRATE_COMMIT, &one),
            (&registry::CHERRY_PICK, &several),
            (&registry::REVERT, &several),
        ] {
            let reason = command.check(&scene, Some(object)).unwrap_err();
            assert_eq!(
                reason, "Finish or cancel the current operation first",
                "{command:?}"
            );
        }
        for command in [&registry::CONTINUE, &registry::SKIP, &registry::ABORT] {
            assert_eq!(command.check(&scene, None), Ok(()), "{command:?}");
        }
    });
}

#[gpui_kit::test]
async fn the_tip_of_a_branch_is_integrated_by_its_name(cx: &mut TestAppContext) {
    let (repo, [one, _, three]) = fixes();
    repo.git(&["switch", "-qc", "topic", "main~"]);
    let topic = repo.commit("topic", "x", "topic work");
    repo.git(&["switch", "-q", "main"]);
    // A tag of the same name on another commit must not be taken for the branch
    repo.git(&["tag", "topic", &three]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &topic).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    ui.open_menu(cx, &topic);
    ui.choose(cx, "Bring into the current branch");
    ui.wait_for(cx, "integration-view").await;
    let label = ui.act(cx, |window, _| {
        window
            .find("integrate-apply")
            .label()
            .unwrap_or_default()
            .to_owned()
    });
    assert!(label.contains("topic"), "{label}");
    ui.click(cx, "integrate-apply");
    ui.wait(cx, |_, _| {
        repo.git(&["log", "-1", "--format=%P"]).ends_with(&topic)
    })
    .await;
    let message = repo.git(&["log", "-1", "--format=%s"]);
    assert!(
        message.starts_with("Merge branch '") && message.contains("topic"),
        "{message}"
    );

    // A commit inside a branch has no name of its own
    ui.wait_gone(cx, "integration-view").await;
    ui.open_menu(cx, &one);
    ui.choose(cx, "Bring into the current branch");
    ui.wait_for(cx, "integration-view").await;
    let label = ui.act(cx, |window, _| {
        window
            .find("integrate-apply")
            .label()
            .unwrap_or_default()
            .to_owned()
    });
    assert!(label.contains(&one[..8]), "{label}");
}

#[gpui_kit::test]
async fn simple_mode_offers_the_plain_merge_only(cx: &mut TestAppContext) {
    let (repo, _) = fixes();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "sync").await;
    ui.act(cx, |window, cx| {
        let state = state(&ui, cx);
        commands::integrate(&state, "refs/heads/dev".into(), window, cx);
    });
    ui.wait_for(cx, "integration-view").await;
    ui.act(cx, |window, _| {
        assert!(window.try_find(("strategy", 0usize)).is_some());
        assert!(window.try_find(("strategy", 1usize)).is_none());
    });
}
