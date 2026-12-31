//! "Something went wrong?": finding a way out by what happened, and what the repository shows signs of.

use std::fs;

use super::*;
use crate::actions::registry;

fn shows(ui: &Ui, cx: &mut TestAppContext, name: &'static str) -> bool {
    ui.act(cx, move |window, _| window.try_find(id(name)).is_some())
}

#[gpui_kit::test]
async fn a_healthy_repository_shows_no_signs_and_the_search_finds_the_way(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "One");
    let ui = Ui::repo(cx, &repo, false).await;
    // It is always in sight, not only in a menu
    ui.wait_for(cx, "trouble-open").await;
    ui.click(cx, "trouble-open");
    ui.wait_for(cx, "trouble:wrong_branch").await;
    ui.settle(cx).await;
    assert!(!shows(&ui, cx, "trouble-signs"));
    // What cannot be done now stays listed and says why
    assert!(shows(&ui, cx, "trouble-reason:abort"));

    ui.type_text(cx, "password");
    ui.wait_gone(cx, "trouble:wrong_branch").await;
    assert!(shows(&ui, cx, "trouble:secret"));
    ui.type_text(cx, " nonsense");
    ui.wait_for(cx, "trouble-nothing").await;
    ui.click(cx, "trouble-palette");
    ui.wait_gone(cx, "trouble").await;
}

#[gpui_kit::test]
async fn signs_lead_to_the_command_that_helps(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "One");
    repo.git(&["checkout", "-q", "--detach"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let lock = repo.path().join(".git/index.lock");
    fs::write(&lock, "").unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    fs::File::options()
        .write(true)
        .open(&lock)
        .unwrap()
        .set_modified(old)
        .unwrap();
    ui.perform(cx, &registry::TROUBLE);
    ui.wait_for(cx, "sign:detached").await;
    ui.wait_for(cx, "sign:locked").await;
    fs::remove_file(&lock).unwrap();
    ui.click(cx, "sign-go:detached");
    ui.wait_gone(cx, "trouble").await;
}

#[gpui_kit::test]
async fn conflicts_come_with_the_way_to_them_and_the_way_out(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "One");
    repo.git(&["checkout", "-qb", "side"]);
    repo.commit("a", "2\n", "Two");
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("a", "3\n", "Three");
    assert!(
        repo.repo
            .merge("side", gitxium_core::integrate::MergeMode::Auto)
            .is_err()
    );
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::TROUBLE);
    ui.wait_for(cx, "sign:conflicts").await;
    assert!(!shows(&ui, cx, "trouble-reason:abort"));
    // What helps now is in sight without scrolling
    ui.wait_visible(cx, "sign-go:abort").await;
    ui.click(cx, "sign-go:abort");
    ui.wait_gone(cx, "trouble").await;
}

#[gpui_kit::test]
async fn simple_mode_leaves_out_what_only_professional_mode_has(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "One");
    let ui = Ui::repo(cx, &repo, true).await;
    ui.perform(cx, &registry::TROUBLE);
    ui.wait_for(cx, "trouble:wrong_branch").await;
    assert!(!shows(&ui, cx, "trouble:too_many"));
}
