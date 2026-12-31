//! Switching with uncommitted changes, branches merged by content, and a remote branch that was replaced.

use gitxium_core::runner::Git;

use super::*;
use crate::{
    actions::{perform, registry},
    commands,
};

/// `main` and `other` with different versions of `a.txt`, and an uncommitted change to it.
fn in_the_way(text: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n2\n3\n4\n5\n", "First");
    repo.git(&["switch", "-qc", "other"]);
    repo.commit("a.txt", "1\n2\n3\n4\nfive\n", "Other");
    repo.git(&["switch", "-q", "main"]);
    repo.write("a.txt", text);
    repo.write("new.txt", "new\n");
    repo
}

fn switch(ui: &Ui, cx: &mut TestAppContext, name: &str) {
    let state = ui.state(cx);
    let info = ui.act(cx, |_, cx| {
        let refs = state.read(cx).refs.value.clone().unwrap();
        refs.find(&format!("refs/heads/{name}")).unwrap().clone()
    });
    ui.act(cx, |window, cx| commands::switch_to(&state, &info, window, cx));
}

async fn ready(ui: &Ui, cx: &mut TestAppContext) {
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| {
        let state = state.read(cx);
        state.refs.value.is_some() && state.status().is_some_and(|status| !status.is_clean())
    })
    .await;
}

fn branch(repo: &TestRepo) -> String {
    repo.git(&["branch", "--show-current"])
}

#[gpui_kit::test]
async fn changes_come_along_to_another_branch(cx: &mut TestAppContext) {
    let repo = in_the_way("one\n2\n3\n4\n5\n");
    let ui = Ui::repo(cx, &repo, true).await;
    ready(&ui, cx).await;
    switch(&ui, cx, "other");
    ui.wait_for(cx, "sheet-submit").await;
    assert_eq!(branch(&repo), "main");
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| branch(&repo) == "other").await;
    ui.settle(cx).await;
    assert_eq!(repo.read("a.txt"), "one\n2\n3\n4\nfive\n");
    assert_eq!(repo.git(&["stash", "list"]), "");
    // Nothing failed on the way there
    assert!(repo.repo.journal(20).unwrap().iter().all(|entry| entry.success));
}

#[gpui_kit::test]
async fn changes_left_behind_are_offered_on_return(cx: &mut TestAppContext) {
    let repo = in_the_way("one\n2\n3\n4\n5\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ready(&ui, cx).await;
    assert!(!ui.enabled(cx, &registry::PUT_BACK));
    switch(&ui, cx, "other");
    ui.wait_for(cx, "sheet-submit").await;
    ui.click(cx, "sheet-choice:1:1");
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| branch(&repo) == "other").await;
    ui.settle(cx).await;
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
    // Not offered here, but visible at the branch
    assert!(ui.act(cx, |window, _| window.try_find("changes-waiting").is_none()));
    ui.wait(cx, |window, _| {
        window
            .try_find(id("refs/heads/main".to_owned()))
            .is_some_and(|row| {
                row.label()
                    .is_some_and(|label| label.contains("changes are waiting"))
            })
    })
    .await;
    switch(&ui, cx, "main");
    ui.wait_for(cx, "changes-waiting").await;
    ui.click(cx, "waiting-put-back");
    ui.wait_gone(cx, "changes-waiting").await;
    assert_eq!(repo.read("a.txt"), "one\n2\n3\n4\n5\n");
    assert_eq!(repo.read("new.txt"), "new\n");
}

#[gpui_kit::test]
async fn conflicts_lead_to_the_changes_page(cx: &mut TestAppContext) {
    let repo = in_the_way("1\n2\n3\n4\nfunf\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ready(&ui, cx).await;
    ui.act(cx, |window, cx| {
        perform(&registry::SHOW_HISTORY, None, window, cx)
    });
    switch(&ui, cx, "other");
    ui.wait_for(cx, "sheet-submit").await;
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| branch(&repo) == "other").await;
    ui.wait_for(cx, "conflict:a.txt").await;
    assert_eq!(ui.page(cx), Page::Changes);
    assert!(repo.read("a.txt").contains("<<<<<<<"));
    assert_eq!(repo.repo.stashes().unwrap().len(), 1);
}

#[gpui_kit::test]
async fn squashed_branches_are_ticked_beforehand(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "First");
    for (name, merged) in [("done", true), ("open", false)] {
        repo.git(&["switch", "-qc", name, "main"]);
        repo.commit(&format!("{name}.txt"), "1\n", "One");
        repo.commit(&format!("{name}.txt"), "2\n", "Two");
        repo.git(&["switch", "-q", "main"]);
        if merged {
            repo.git(&["merge", "-q", "--squash", name]);
            repo.git(&["commit", "-qm", "Done (#7)"]);
        }
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::TIDY_BRANCHES);
    ui.wait_for(cx, "sheet-submit").await;
    ui.click(cx, "sheet-submit");
    let branches = || repo.git(&["branch", "--format=%(refname:short)"]);
    ui.wait(cx, |_, _| branches() == "main\nopen").await;
    repo.repo.undo().unwrap();
    assert_eq!(branches(), "done\nmain\nopen");
}

/// `origin/main` was rewritten by someone else; `own` tells whether there is a commit of the user on top.
fn replaced(own: bool) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    repo.commit("one.txt", "2\n", "Old second");
    let origin = repo.add_origin();
    if own {
        repo.commit("mine.txt", "1\n", "Mine");
    }
    let clone = repo.sibling("colleague");
    repo.git(&["clone", "-q", &origin.to_string_lossy(), &clone.to_string_lossy()]);
    let run = |args: &[&str]| {
        let who = ["-c", "user.name=x", "-c", "user.email=x@example.com"];
        Git::at(&clone).writes().args(who).args(args).run().unwrap()
    };
    run(&["commit", "-q", "--amend", "-m", "New second"]);
    run(&["push", "-qf"]);
    repo
}

#[gpui_kit::test]
async fn a_replaced_remote_branch_is_explained_and_followed(cx: &mut TestAppContext) {
    let repo = replaced(true);
    let ui = Ui::repo(cx, &repo, true).await;
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| state.read(cx).sync.value.is_some()).await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    // Not confirmed by a key that was meant for something else
    assert!(ui.is_focused(cx, "cancel"));
    ui.act(cx, |window, _| {
        assert_eq!(window.find("ok").label(), Some("Take it, add my 1 commits"));
    });
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| {
        repo.git(&["log", "--format=%s"]) == "Mine\nNew second\nFirst"
    })
    .await;
    // What is left is an ordinary upload, asked about on its own
    ui.wait(cx, |window, _| {
        let buttons = window.find_all("ok");
        buttons.len() == 1 && buttons[0].label() == Some("Upload")
    })
    .await;
}

#[gpui_kit::test]
async fn declining_changes_nothing_and_stays_visible(cx: &mut TestAppContext) {
    let repo = replaced(false);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| state.read(cx).sync.value.is_some()).await;
    assert!(!ui.enabled(cx, &registry::TAKE_NEW));
    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    ui.settle(cx).await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    ui.wait(cx, |window, _| {
        window
            .find("sync")
            .label()
            .is_some_and(|label| label.contains("origin/main was replaced"))
    })
    .await;
    assert!(ui.enabled(cx, &registry::TAKE_NEW));
    // The other ways are still there, and say what they bring back
    ui.click(cx, "sync");
    ui.wait_for(cx, "other").await;
    ui.click(cx, "other");
    ui.wait(cx, |window, _| {
        let buttons = window.find_all("ok");
        buttons.len() == 1 && buttons[0].label() != Some("Take the new version")
    })
    .await;
}
