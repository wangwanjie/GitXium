//! Sorting mixed changes: stashes of single files, patches, and starting points for a message.

use super::*;
use crate::commands;

fn message(ui: &Ui, cx: &mut TestAppContext) -> String {
    ui.act(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
        workspace.commit_message(cx)
    })
}

async fn choose(ui: &Ui, cx: &mut TestAppContext, ix: usize) {
    ui.wait(cx, |window, _| window.try_find(("choice", ix)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("choice", ix), cx));
}

#[gpui_kit::test]
async fn one_file_is_stashed_and_taken_back(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["add", "two.txt"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::stash_files(&state, vec!["one.txt".into()], window, cx);
    });
    ui.wait_for(cx, "prompt-submit").await;
    ui.click(cx, "prompt-submit");
    ui.wait_gone(cx, "unstaged:one.txt").await;
    assert_eq!(repo.git(&["status", "--porcelain"]), "M  two.txt\n?? new.txt");

    let stash = repo.repo.stashes().unwrap().remove(0);
    ui.act(cx, |window, cx| {
        commands::take_from_stash(&state, &stash, window, cx);
    });
    choose(&ui, cx, 0).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
    assert_eq!(repo.repo.stashes().unwrap().len(), 1);
}

#[gpui_kit::test]
async fn a_patch_is_applied_only_when_all_of_it_fits(cx: &mut TestAppContext) {
    use gitxium_core::patch::PatchSource;
    let repo = changed_repo();
    let all = PatchSource::Unstaged { paths: Vec::new() };
    let file = repo.sibling("change.patch");
    std::fs::write(&file, repo.repo.export_patch(&all).unwrap()).unwrap();
    repo.git(&["checkout", "-q", "--", "one.txt"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:two.txt").await;
    let state = ui.state(cx);
    // two.txt has the change already
    ui.act(cx, |window, cx| {
        commands::check_patch(&state, file.clone(), window, cx)
    });
    ui.wait_for(cx, "ok").await;
    assert!(ui.act(cx, |window, _| window.try_find("cancel").is_none()));
    ui.click(cx, "ok");
    ui.wait_gone(cx, "ok").await;
    assert_eq!(repo.read("one.txt"), "1\n2\n3\n");

    repo.git(&["checkout", "-q", "--", "two.txt"]);
    ui.wait_gone(cx, "unstaged:two.txt").await;
    ui.act(cx, |window, cx| commands::check_patch(&state, file, window, cx));
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "unstaged:two.txt").await;
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
}

#[gpui_kit::test]
async fn a_message_starts_from_a_fix_and_never_replaces_text(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["add", "one.txt"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:one.txt").await;
    ui.click(cx, "message-menu");
    ui.choose(cx, "Add a Signed-off-by line (not a signature)");
    let latest = repo.git(&["rev-parse", "HEAD"])[..7].to_owned();
    ui.click(cx, "message-menu");
    ui.choose(cx, &latest);
    assert_eq!(message(&ui, cx), "fixup! Second");
    ui.click(cx, "message-menu");
    ui.choose(cx, "First");
    ui.wait_for(cx, "drop-draft").await;
    assert_eq!(message(&ui, cx), "fixup! Second");
    ui.click(cx, "drop-draft");
    ui.click(cx, "commit");
    ui.wait_subject(cx, &repo, "fixup! Second").await;
    let body = repo.git(&["log", "-1", "--format=%b"]);
    assert!(
        body.contains("Signed-off-by: 测试者 <test@example.com>"),
        "{body}"
    );
}
