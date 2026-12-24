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
    ui.press(cx, primary!("3"));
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
