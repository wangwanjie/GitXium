//! Synchronizing step by step: nothing is published unasked, and what is not finished stays visible.

use gitxium_core::runner::Git;

use super::*;

/// One version ahead of `origin`.
fn ahead() -> (TestRepo, PathBuf, String) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    let origin = repo.add_origin();
    let latest = repo.commit("one.txt", "2\n", "Second");
    (repo, origin, latest)
}

/// Publishes one version from another folder, without this repository noticing.
fn others_publish(repo: &TestRepo, origin: &std::path::Path) -> String {
    others_change(repo, origin, "theirs.txt")
}

fn others_change(repo: &TestRepo, origin: &std::path::Path, path: &str) -> String {
    let clone = repo.sibling("colleague");
    repo.git(&["clone", "-q", &origin.to_string_lossy(), &clone.to_string_lossy()]);
    std::fs::write(clone.join(path), "theirs\n").unwrap();
    let run = |args: &[&str]| Git::at(&clone).writes().args(args).run().unwrap().line();
    run(&["add", "-A"]);
    run(&[
        "-c",
        "user.name=x",
        "-c",
        "user.email=x@example.com",
        "commit",
        "-q",
        "-m",
        "Theirs",
    ]);
    run(&["push", "-q"]);
    run(&["rev-parse", "HEAD"])
}

fn published(origin: &std::path::Path) -> String {
    Git::at(origin).args(["rev-parse", "main"]).run().unwrap().line()
}

impl Ui {
    async fn wait_label(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| {
            window
                .try_find(name.clone())
                .is_some_and(|element| element.label().is_some_and(|label| label.contains(text)))
        })
        .await;
    }
}

#[gpui_kit::test]
async fn an_upload_is_named_and_confirmed(cx: &mut TestAppContext) {
    let (repo, origin, latest) = ahead();
    let old = published(&origin);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_label(cx, "sync", "Upload 1 to origin/main").await;
    ui.wait_label(cx, "sync-state", "origin not checked yet").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    // It appears after a while, so a key meant for something else must not publish anything
    assert!(ui.is_focused(cx, "cancel"));
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    ui.settle(cx).await;
    assert_eq!(published(&origin), old);
    // Declining does not hide that something is left to do
    ui.wait_label(cx, "sync-state", "Not uploaded: 1").await;
    ui.wait_label(cx, "sync-state", "origin checked").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| published(&origin) == latest).await;
    ui.wait_label(cx, "sync", "Up to date").await;
}

#[gpui_kit::test]
async fn both_sides_are_shown_before_merging(cx: &mut TestAppContext) {
    let (repo, origin, latest) = ahead();
    let theirs = others_publish(&repo, &origin);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_label(cx, "sync", "Upload").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    assert!(ui.is_focused(cx, "cancel"));
    // Rebasing is not offered in simple mode
    assert!(ui.act(cx, |window, _| window.try_find("other").is_none()));
    ui.press(cx, "enter");
    ui.wait_gone(cx, "ok").await;
    ui.settle(cx).await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), latest);
    ui.wait_label(cx, "sync-state", "Downloaded, not integrated: 1")
        .await;

    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    // Merging and uploading are two decisions
    ui.wait(cx, |_, _| repo.git(&["log", "-1", "--format=%P"]).contains(' '))
        .await;
    ui.wait(cx, |window, _| {
        // The first dialog may still be fading out
        let buttons = window.find_all("ok");
        buttons.len() == 1 && buttons[0].label() == Some("Upload")
    })
    .await;
    assert_eq!(published(&origin), theirs);
    ui.click(cx, "ok");
    let merged = repo.git(&["rev-parse", "HEAD"]);
    ui.wait(cx, |_, _| published(&origin) == merged).await;
}

#[gpui_kit::test]
async fn professional_mode_can_rebase(cx: &mut TestAppContext) {
    let (repo, origin, _) = ahead();
    others_publish(&repo, &origin);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_label(cx, "sync", "Upload").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "other").await;
    ui.click(cx, "other");
    ui.wait(cx, |_, _| {
        repo.git(&["log", "--format=%s"]) == "Second\nTheirs\nFirst"
    })
    .await;
}

#[gpui_kit::test]
async fn new_versions_alone_are_integrated_without_a_question(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    let origin = repo.add_origin();
    let theirs = others_publish(&repo, &origin);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_label(cx, "sync", "Up to date").await;
    ui.click(cx, "sync");
    ui.wait(cx, |_, _| repo.git(&["rev-parse", "HEAD"]) == theirs)
        .await;
}

#[gpui_kit::test]
async fn a_remote_that_moves_during_the_question_gets_nothing(cx: &mut TestAppContext) {
    let (repo, origin, _) = ahead();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_label(cx, "sync", "Upload").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    let theirs = others_publish(&repo, &origin);
    ui.click(cx, "ok");
    ui.wait_for(cx, "error-details").await;
    assert_eq!(published(&origin), theirs);
}

#[gpui_kit::test]
async fn connecting_a_remote_does_not_upload_by_itself(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let latest = repo.commit("one.txt", "1\n", "First");
    let origin = repo.sibling("origin.git");
    repo.git(&["init", "-q", "--bare", "-b", "main", &origin.to_string_lossy()]);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_label(cx, "sync", "Connect online").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.input(&origin.to_string_lossy(), cx));
    ui.press(cx, "enter");
    ui.wait_for(cx, "ok").await;
    let refs = || Git::at(&origin).args(["for-each-ref"]).run().unwrap().line();
    assert_eq!(refs(), "");
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| refs().contains(&latest)).await;
}

/// T09, seen from the window: the upload arrived, the answer did not.
#[cfg(unix)]
#[gpui_kit::test]
async fn an_upload_without_an_answer_is_checked_and_not_repeated(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt;
    let (repo, origin, latest) = ahead();
    let hooks = origin.join("test-hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let hook = hooks.join("post-receive");
    std::fs::write(
        &hook,
        "#!/bin/sh\necho x >> \"$GIT_DIR/received\"\nkill -9 $PPID\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let hooks = hooks.to_string_lossy();
    Git::at(&origin)
        .writes()
        .args(["config", "core.hooksPath", &hooks])
        .run()
        .unwrap();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_label(cx, "sync", "Upload").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "push-unknown").await;
    assert_eq!(published(&origin), latest);
    ui.wait_label(cx, "sync", "Check last upload").await;
    ui.click(cx, "push-verify");
    ui.wait_gone(cx, "push-unknown").await;
    ui.wait_label(cx, "sync", "Up to date").await;
    assert_eq!(std::fs::read_to_string(origin.join("received")).unwrap(), "x\n");
}

async fn continue_resolved(ui: &Ui, cx: &mut TestAppContext) {
    ui.press(cx, primary!("r"));
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let status = state.read(cx).status().cloned();
        status.is_some_and(|status| status.conflicts.is_empty())
    })
    .await;
    ui.click(cx, "ongoing-continue");
}

/// Synchronizing stops in a conflict, which is resolved and continued; the upload stays a decision of its own.
async fn stop_and_continue(ui: &Ui, cx: &mut TestAppContext, repo: &TestRepo, button: &str) {
    ui.wait_label(cx, "sync", "Upload").await;
    ui.click(cx, "sync");
    ui.wait_for(cx, button).await;
    ui.click(cx, button);
    ui.wait_for(cx, "ongoing").await;
    ui.wait_gone(cx, "cancel").await;
    ui.settle(cx).await;
    // It stopped, so nothing is offered for upload
    assert!(ui.act(cx, |window, _| window.try_find("ok").is_none()));
    repo.repo
        .resolve_conflict("one.txt", &gitxium_core::conflict::Resolution::Ours)
        .unwrap();
    continue_resolved(ui, cx).await;
    ui.wait_gone(cx, "ongoing").await;
}

#[gpui_kit::test]
async fn a_merge_stopped_by_a_conflict_is_continued_and_undone(cx: &mut TestAppContext) {
    let (repo, origin, latest) = ahead();
    let theirs = others_change(&repo, &origin, "one.txt");
    let ui = Ui::repo(cx, &repo, true).await;
    stop_and_continue(&ui, cx, &repo, "ok").await;
    assert_eq!(
        repo.git(&["log", "-1", "--format=%P"]),
        format!("{latest} {theirs}")
    );
    ui.wait_label(cx, "sync", "Upload 2 to origin/main").await;
    assert_eq!(published(&origin), theirs);
    // Undo takes back only the last step: the merge is unfinished again and can be given up
    ui.perform(cx, &crate::actions::registry::UNDO);
    ui.wait_for(cx, "ongoing").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), latest);
    ui.click(cx, "ongoing-abort");
    ui.wait_gone(cx, "ongoing").await;
    assert_eq!(repo.read("one.txt"), "2\n");
}

#[gpui_kit::test]
async fn a_rebase_stopped_by_a_conflict_shows_its_progress_and_is_continued(cx: &mut TestAppContext) {
    let (repo, origin, _) = ahead();
    repo.commit("two.txt", "2\n", "Third");
    let theirs = others_change(&repo, &origin, "one.txt");
    let ui = Ui::repo(cx, &repo, false).await;
    let progress = |cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            state.read(cx).sequence.value.clone().flatten()
        })
    };
    ui.wait_label(cx, "sync", "Upload").await;
    assert!(progress(cx).is_none());
    ui.click(cx, "sync");
    ui.wait_for(cx, "other").await;
    ui.click(cx, "other");
    ui.wait_for(cx, "sequence").await;
    let now = progress(cx).unwrap();
    assert_eq!(now.current.as_ref().unwrap().0.subject, "Second");
    assert_eq!(now.remaining.len(), 1);
    assert_eq!(now.onto.as_deref(), Some(&*theirs));
    // Resolved by hand, as in a terminal
    repo.write("one.txt", "both\n");
    repo.git(&["add", "one.txt"]);
    continue_resolved(&ui, cx).await;
    ui.wait_for(cx, "rewrite-result").await;
    ui.click(cx, "close-result");
    ui.wait_gone(cx, "sequence").await;
    assert_eq!(repo.git(&["log", "--format=%s"]), "Third\nSecond\nTheirs\nFirst");
    ui.wait_label(cx, "sync", "Upload 2 to origin/main").await;
    assert_eq!(published(&origin), theirs);
}

impl Ui {
    /// Types an upstream for the branch into its dialog and saves it.
    async fn set_upstream(&self, cx: &mut TestAppContext, branch: &str, upstream: &str) {
        let row = format!("refs/heads/{branch}");
        self.wait_for(cx, &row).await;
        self.open_menu(cx, &row);
        self.choose(cx, "Set upstream…");
        self.wait_for(cx, "prompt-submit").await;
        self.fill(cx, &[(0, upstream)]);
        self.click(cx, "prompt-submit");
    }
}

#[gpui_kit::test]
async fn an_upstream_the_remote_lacks_is_created_in_one_go(cx: &mut TestAppContext) {
    let (repo, origin, _) = ahead();
    let old = published(&origin);
    // As left by `git switch -c me/topic origin/main`
    repo.git(&["switch", "-q", "-c", "me/topic", "--track", "origin/main"]);
    let latest = repo.commit("two.txt", "2\n", "Mine");
    let tracked = || repo.git(&["config", "branch.me/topic.merge"]);
    let there = |name: &str| repo.git(&["ls-remote", "origin", &format!("refs/heads/{name}")]);
    let ui = Ui::repo(cx, &repo, false).await;

    // Declining leaves everything as it was
    ui.set_upstream(cx, "me/topic", "me/topic").await;
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "cancel").await;
    ui.settle(cx).await;
    assert_eq!(
        (tracked().as_str(), there("me/topic").as_str()),
        ("refs/heads/main", "")
    );

    ui.set_upstream(cx, "me/topic", "origin/me/topic").await;
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| tracked() == "refs/heads/me/topic").await;
    assert!(there("me/topic").starts_with(&latest));
    assert_eq!(published(&origin), old);
}

#[gpui_kit::test]
async fn an_upstream_created_by_others_is_only_linked(cx: &mut TestAppContext) {
    let (repo, origin, _) = ahead();
    repo.git(&["switch", "-q", "-c", "topic"]);
    // Nobody fetched it yet
    Git::at(&origin)
        .writes()
        .args(["branch", "topic", "main"])
        .run()
        .unwrap();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.set_upstream(cx, "topic", "origin/topic").await;
    ui.wait(cx, |_, _| {
        let output = Git::at(repo.path())
            .args(["config", "branch.topic.merge"])
            .output();
        output.unwrap().line() == "refs/heads/topic"
    })
    .await;
    ui.settle(cx).await;
    let there = Git::at(&origin).args(["rev-parse", "topic"]).run().unwrap();
    assert_eq!(there.line(), published(&origin), "nothing was uploaded");
}
