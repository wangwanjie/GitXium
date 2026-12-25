//! Getting back lost work, through the window.

use gitxium_core::rescue::RescueSource;

use super::*;

/// `topic` was deleted together with the only commit on it.
fn repo_with_a_lost_commit() -> (TestRepo, String) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    repo.repo.create_branch("topic", None, true).unwrap();
    let lost = repo.commit("two.txt", "2\n", "Lost work");
    repo.repo.switch("main").unwrap();
    repo.repo.delete_branch("topic", true).unwrap();
    repo.write("one.txt", "unsaved\n");
    (repo, lost)
}

/// The identifier of a row, which also contains the time.
fn row(repo: &TestRepo, source: RescueSource, id: &str) -> String {
    let list = repo.repo.rescue_candidates().unwrap();
    let found = list
        .candidates
        .iter()
        .find(|candidate| candidate.source == source && candidate.id == id)
        .unwrap();
    format!("rescue:{source:?}:{id}:{}:{}", found.time, found.name)
}

#[gpui_kit::test]
async fn a_lost_commit_gets_a_branch_from_the_operations_page(cx: &mut TestAppContext) {
    let (repo, lost) = repo_with_a_lost_commit();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "open-rescue").await;
    ui.click(cx, "open-rescue");
    ui.wait_for(cx, "rescue-view").await;
    let row = row(&repo, RescueSource::Journal, &lost);
    ui.wait_for(cx, &row).await;

    // Cancelling leaves no trace
    let operations = repo.repo.journal(100).unwrap().len();
    ui.click_in(cx, &row, "rescue-branch");
    ui.wait_for(cx, "prompt-cancel").await;
    ui.click(cx, "prompt-cancel");
    ui.wait_gone(cx, "prompt-submit").await;
    assert_eq!(repo.repo.journal(100).unwrap().len(), operations);

    ui.click_in(cx, &row, "rescue-branch");
    ui.wait_for(cx, "prompt-submit").await;
    ui.click(cx, "prompt-submit");
    let branch = format!("rescue/{}", &lost[..8]);
    ui.wait(cx, |_, _| !repo.git(&["branch", "--list", &branch]).is_empty())
        .await;
    assert_eq!(repo.git(&["rev-parse", &branch]), lost);
    assert_eq!(repo.git(&["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.read("one.txt"), "unsaved\n");
    // Now that a branch leads to it, it is no longer lost
    ui.wait_gone(cx, &row).await;
    ui.press(cx, "escape");
    ui.wait_for(cx, "journal-view").await;
    assert_eq!(ui.page(cx), Page::Journal);
}

#[gpui_kit::test]
async fn simple_mode_offers_lost_versions_once(cx: &mut TestAppContext) {
    let (repo, _) = repo_with_a_lost_commit();
    repo.repo.checkpoint("Named").unwrap();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.press(cx, primary!("k"));
    ui.act(cx, |window, cx| window.input("reflog", cx));
    ui.wait(cx, |window, cx| {
        window.press("enter", cx);
        window.try_find("rescue-view").is_some()
    })
    .await;
    ui.wait_for(cx, "rescue-branch").await;
    ui.act(cx, |window, _| {
        assert!(window.try_find("rescue-lost-only").is_none());
    });
    // The reflog and the journal both know the commit, which would only confuse here
    ui.act(cx, |window, cx| window.click("rescue-branch", cx));
    ui.wait_for(cx, "prompt-submit").await;
}

#[gpui_kit::test]
async fn the_commit_that_broke_something_is_found_step_by_step(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let commits: Vec<String> = (1..=6)
        .map(|number| {
            let state = if number >= 4 { "broken" } else { "works" };
            repo.commit(
                "app",
                &format!("{state} {number}\n"),
                &format!("Version {number}"),
            )
        })
        .collect();
    repo.write("app", "unsaved\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |window, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        crate::commands::start_bisect(&state, Some(commits[0].clone()), window, cx);
    });
    ui.wait_for(cx, "prompt-submit").await;
    ui.click(cx, "prompt-submit");
    // The plan comes first; nothing exists before it is confirmed
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
    ui.click(cx, "ok");
    ui.wait_for(cx, "bisect-good").await;
    assert_eq!(ui.page(cx), Page::Rescue);
    for _ in 0..5 {
        let session = repo.repo.bisects().unwrap().remove(0);
        if session.outcome.is_some() {
            break;
        }
        let current = session.current.unwrap().id;
        let broken = std::fs::read_to_string(session.path.join("app"))
            .unwrap()
            .starts_with("broken");
        ui.click(cx, if broken { "bisect-bad" } else { "bisect-good" });
        ui.wait(cx, |window, cx| {
            let session = repo.repo.bisects().unwrap().remove(0);
            let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            let idle = !crate::commands::is_bisecting(state.read(cx));
            let answered = session.outcome.is_some() || session.current.unwrap().id != current;
            let shown = window.try_find("bisect-outcome").is_some() == session.outcome.is_some();
            idle && answered && shown
        })
        .await;
    }
    ui.wait_for(cx, &format!("bisect-result:{}", commits[3])).await;
    assert_eq!(repo.read("app"), "unsaved\n");
    ui.click(cx, "bisect-end");
    ui.wait_gone(cx, "bisect-end").await;
    assert_eq!(repo.repo.worktrees().unwrap().len(), 1);
    assert_eq!(repo.git(&["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), commits[5]);
}

#[gpui_kit::test]
async fn worktrees_are_listed_and_removed_only_when_clean(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    let path = repo.sibling("side");
    repo.repo.add_worktree(&path, "side", true).unwrap();
    std::fs::write(path.join("new.txt"), "not committed").unwrap();
    let listed = repo.repo.worktrees().unwrap()[1].path.clone();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("k"));
    ui.act(cx, |window, cx| window.input("overview", cx));
    let row = format!("overview:{}", listed.display());
    ui.wait(cx, |window, cx| {
        window.press("enter", cx);
        window.try_find(id(row.clone())).is_some()
    })
    .await;
    let idle = |ui: &Ui, cx: &mut App| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state.read(cx).running.is_empty()
    };
    ui.click_in(cx, &row, "worktree-remove");
    ui.wait(cx, |_, cx| idle(&ui, cx)).await;
    // Only the reason is shown, without anything to confirm
    ui.act(cx, |window, _| assert!(window.try_find("ok").is_none()));
    assert!(path.join("new.txt").exists());

    std::fs::remove_file(path.join("new.txt")).unwrap();
    ui.click_in(cx, &row, "worktree-remove");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_gone(cx, &row).await;
    assert!(!path.exists());
    assert!(!repo.git(&["branch", "--list", "side"]).is_empty());
}

#[gpui_kit::test]
async fn old_snapshots_are_cleaned_after_a_preview(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    let checkpoint = repo.repo.checkpoint("Keep me").unwrap();
    for number in 0..12 {
        repo.repo
            .create_branch(&format!("b{number}"), None, false)
            .unwrap();
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |window, cx| {
        window.dispatch_action(Box::new(crate::actions::ShowStorage), cx);
    });
    ui.wait_for(cx, "clean-snapshots").await;
    ui.click(cx, "clean-snapshots");
    ui.wait(cx, |window, _| window.try_find(("choice", 0usize)).is_some())
        .await;
    // Fewer operations than the larger numbers offer to keep, so 10 is the only choice
    ui.act(cx, |window, cx| {
        assert!(window.try_find(("choice", 1usize)).is_none());
        window.click(("choice", 0usize), cx);
    });
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    assert_eq!(repo.repo.journal(100).unwrap().len(), 13);

    ui.click(cx, "clean-snapshots");
    ui.wait(cx, |window, _| window.try_find(("choice", 0usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("choice", 0usize), cx));
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    // Ten operations, the checkpoint and the cleaning itself
    ui.wait(cx, |_, _| repo.repo.journal(100).unwrap().len() == 12)
        .await;
    let left = repo.repo.journal(100).unwrap();
    assert!(left.iter().any(|entry| entry.id == checkpoint.id));
    assert!(!repo.git(&["branch", "--list", "b0"]).is_empty());
}
