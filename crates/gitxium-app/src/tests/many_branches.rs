//! Pulling many local branches, and deleting those whose upstream is gone.

use super::*;
use crate::actions::registry;

fn branches(repo: &TestRepo) -> String {
    repo.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])
}

/// `side` is one commit behind. The remote has deleted `done` and `own`, which nobody has fetched yet, and `own` has a
/// commit that is nowhere else.
fn tracking() -> TestRepo {
    let repo = TestRepo::new();
    let old = repo.commit("a", "1\n", "one");
    let origin = repo.add_origin();
    repo.git(&["checkout", "-q", "-b", "own"]);
    repo.commit("own", "own\n", "Only here");
    repo.git(&["checkout", "-q", "-b", "side", "main"]);
    repo.commit("a", "2\n", "two");
    repo.git(&["branch", "done", "main"]);
    repo.git(&["push", "-q", "-u", "origin", "side", "done", "own"]);
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["update-ref", "refs/heads/side", &old]);
    for name in ["done", "own"] {
        repo.git(&["-C", &origin.to_string_lossy(), "branch", "-D", name]);
    }
    repo
}

#[gpui_kit::test]
async fn gone_branches_are_fetched_listed_and_asked_about_twice(cx: &mut TestAppContext) {
    let repo = tracking();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/own").await;
    ui.perform(cx, &registry::DELETE_GONE);
    // Nothing is known to be gone, so asking the remote is what is offered
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "sheet-check:done").await;
    let ticked = |cx: &mut TestAppContext, name: &str| {
        let name = id(format!("sheet-check:{name}"));
        ui.act(cx, |window, _| window.find(name).checked() == Some(true))
    };
    assert!(ticked(cx, "done") && !ticked(cx, "own"));
    assert!(ui.act(cx, |window, _| window.try_find("sheet-check:side").is_none()));
    ui.click(cx, "sheet-check:own");
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "ok").await;
    assert_eq!(
        branches(&repo),
        "done\nmain\nown\nside",
        "the first answer deletes nothing"
    );
    // The question slides in where the list was
    ui.wait_visible(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| branches(&repo) == "main\nside").await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait(cx, |_, _| branches(&repo) == "done\nmain\nown\nside")
        .await;
}

#[gpui_kit::test]
async fn giving_up_at_the_second_question_keeps_every_branch(cx: &mut TestAppContext) {
    let repo = tracking();
    repo.git(&["fetch", "-q", "--prune"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "section:Branches").await;
    ui.open_menu(cx, "section:Branches");
    ui.choose(cx, "Delete branches whose upstream is gone");
    ui.wait_for(cx, "sheet-check:done").await;
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "cancel").await;
    ui.settle(cx).await;
    assert_eq!(branches(&repo), "done\nmain\nown\nside");
}

#[gpui_kit::test]
async fn all_local_branches_are_pulled_and_the_result_is_told(cx: &mut TestAppContext) {
    let repo = tracking();
    let (old, new) = (
        repo.git(&["rev-parse", "side"]),
        repo.git(&["rev-parse", "origin/side"]),
    );
    let side = || repo.git(&["rev-parse", "side"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "section:Branches").await;
    ui.open_menu(cx, "section:Branches");
    ui.choose(cx, "Pull all local branches");
    ui.wait_for(cx, "sheet-row:done").await;
    assert_eq!(side(), new);
    for name in ["main", "own", "side"] {
        ui.wait_for(cx, &format!("sheet-row:{name}")).await;
    }
    // There is nothing to decide
    assert!(ui.act(cx, |window, _| window.try_find("sheet-cancel").is_none()));
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet-submit").await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait(cx, |_, _| side() == old).await;
}
