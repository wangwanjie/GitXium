//! Three columns for conflicts, forecasts before a merge, single commits changed from the history, and the options of a
//! commit.

use gitxium_core::runner::Git;

use super::*;
use crate::{commands, views::rework::Wish};

impl Ui {
    async fn wait_said(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| {
            window
                .try_find(name.clone())
                .is_some_and(|element| element.label().is_some_and(|label| label.contains(text)))
        })
        .await;
    }

    fn has(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.try_find(name).is_some())
    }

    fn written(&self, cx: &mut TestAppContext) -> String {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap().read(cx);
            workspace.commit_message(cx)
        })
    }
}

/// Both branches change `a.txt`: the same line in different words, and another one in the same word.
fn diverged() -> TestRepo {
    let repo = TestRepo::new();
    let text = |price: &str, name: &str| format!("top\n{price}\n1\n2\n3\n4\n5\n{name}\nend\n");
    repo.commit("a.txt", &text("let total = price * 2;", "old name"), "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit(
        "a.txt",
        &text("let total = price * 3;", "their name"),
        "Topic work",
    );
    repo.git(&["switch", "-q", "main"]);
    repo.commit("a.txt", &text("let sum = price * 2;", "our name"), "Main work");
    repo
}

#[gpui_kit::test]
async fn changes_that_do_not_clash_are_applied_at_once(cx: &mut TestAppContext) {
    let repo = diverged();
    assert!(repo.repo.merge("topic", Default::default()).is_err());
    let ui = Ui::repo(cx, &repo, false).await;
    for column in ["conflict-ours", "conflict-result", "conflict-theirs"] {
        ui.wait_for(cx, column).await;
    }
    ui.wait_said(cx, "conflict-state", "2 of 2").await;
    ui.click(cx, "combine-words");
    ui.wait_said(cx, "conflict-state", "1 of 2").await;
    let result = ui.result(cx, "a.txt");
    assert!(result.starts_with("top\nlet sum = price * 3;\n1\n"), "{result}");
    assert!(!ui.has(cx, "combine-words"));
    ui.click(cx, "result-undo");
    ui.wait_said(cx, "conflict-state", "2 of 2").await;
    ui.click(cx, "result-redo");
    ui.wait_said(cx, "conflict-state", "1 of 2").await;
    // The other one is a question of content
    ui.click(cx, "next-conflict");
    ui.wait(cx, |window, _| window.try_find(("use-theirs", 3usize)).is_some())
        .await;
    assert!(ui.act(cx, |window, _| window.try_find(("use-words", 3usize)).is_none()));
    ui.act(cx, |window, cx| window.click(("use-theirs", 3usize), cx));
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict:a.txt").await;
    let saved = repo.read("a.txt");
    assert!(saved.contains("let sum = price * 3;") && saved.contains("their name"));

    // Second thoughts
    let state = ui.state(cx);
    ui.act(cx, |window, cx| commands::reopen_conflict(&state, window, cx));
    ui.wait(cx, |window, _| window.try_find(("choice", 0usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("choice", 0usize), cx));
    ui.wait_for(cx, "conflict:a.txt").await;
    assert_ne!(repo.git(&["ls-files", "-u"]), "");
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("a.txt"), saved);
}

#[gpui_kit::test]
async fn both_layouts_show_the_same_result(cx: &mut TestAppContext) {
    let repo = diverged();
    assert!(repo.repo.merge("topic", Default::default()).is_err());
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "conflict-theirs").await;
    ui.act(cx, |window, cx| window.click(("use-words", 1usize), cx));
    ui.wait_said(cx, "conflict-state", "1 of 2").await;
    ui.click(cx, "conflict-layout");
    ui.wait_gone(cx, "conflict-theirs").await;
    // Every conflict has its own choices there
    ui.wait(cx, |window, _| window.try_find(("use-words", 1usize)).is_some())
        .await;
    ui.wait_said(cx, "conflict-state", "1 of 2").await;
    ui.click(cx, "conflict-layout");
    ui.wait_for(cx, "conflict-theirs").await;
    assert!(ui.result(cx, "a.txt").contains("let sum = price * 3;"));
}

#[cfg(unix)]
#[gpui_kit::test]
async fn an_outside_program_resolves_a_file(cx: &mut TestAppContext) {
    let repo = diverged();
    repo.git(&["config", "merge.tool", "fake"]);
    repo.git(&["config", "merge.guitool", ""]);
    repo.git(&["config", "mergetool.fake.trustExitCode", "true"]);
    repo.git(&["config", "mergetool.fake.cmd", "echo merged > \"$MERGED\""]);
    assert!(repo.repo.merge("topic", Default::default()).is_err());
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "conflict-theirs").await;
    ui.click(cx, "merge-tool");
    ui.wait_gone(cx, "conflict:a.txt").await;
    assert_eq!(repo.read("a.txt"), "merged\n");
}

#[gpui_kit::test]
async fn a_merge_says_beforehand_which_files_conflict(cx: &mut TestAppContext) {
    let repo = diverged();
    repo.write("untracked", "mine");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::integrate(&state, "topic".into(), window, cx);
    });
    ui.wait_said(cx, "prediction", "a.txt").await;
    ui.wait_said(cx, "integrate-apply", "resolve conflicts").await;
    // The rebase stops at the commit that is moved
    ui.act(cx, |window, cx| window.click(("strategy", 4usize), cx));
    ui.wait_said(cx, "prediction", "Main work").await;
    ui.wait_said(cx, "integrate-apply", "Rebase 1").await;
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    ui.act(cx, |window, cx| window.click(("strategy", 1usize), cx));
    ui.click(cx, "integrate-apply");
    ui.wait_for(cx, "conflict:a.txt").await;
}

fn line() -> TestRepo {
    let repo = TestRepo::new();
    for name in ["base", "one", "two", "three"] {
        repo.commit(name, name, name);
    }
    repo
}

fn subjects(repo: &TestRepo) -> String {
    repo.git(&["log", "--reverse", "--format=%s"]).replace('\n', ",")
}

async fn rework(ui: &Ui, cx: &mut TestAppContext, wish: Wish, commits: &[&str]) {
    let state = ui.state(cx);
    let commits = commits.iter().map(|commit| (*commit).to_owned()).collect();
    ui.act(cx, |window, cx| {
        commands::rework(&state, wish, commits, window, cx)
    });
    ui.wait_for(cx, "rework-view").await;
}

#[gpui_kit::test]
async fn a_message_is_changed_from_the_history(cx: &mut TestAppContext) {
    let repo = line();
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD~1"]);
    repo.write("three", "edited");
    let two = repo.git(&["rev-parse", "HEAD~1"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &two).await;
    ui.submenu_on(cx, &two, "Rewrite history", "Change the message…")
        .await;
    ui.wait_said(cx, "rework-effect", "2 commits").await;
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("Second", cx));
    ui.click(cx, "rework-apply");
    ui.wait_gone(cx, "rework-view").await;
    assert_eq!(subjects(&repo), "base,one,Second,three");
    assert_eq!(repo.read("three"), "edited");
    ui.wait_for(cx, "notice-undo").await;
    repo.repo.undo().unwrap();
    assert_eq!(subjects(&repo), "base,one,two,three");
}

#[gpui_kit::test]
async fn commits_are_combined_divided_and_left_out(cx: &mut TestAppContext) {
    let repo = line();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    rework(&ui, cx, Wish::Fixup, &["HEAD~1"]).await;
    ui.click(cx, "rework-apply");
    ui.wait_gone(cx, "rework-view").await;
    assert_eq!(subjects(&repo), "base,one,three");
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD~1"]),
        "one\ntwo"
    );

    rework(&ui, cx, Wish::Split, &["HEAD~1"]).await;
    // Nothing is in the second part yet, and it has no message
    ui.click(cx, "file:1:1");
    ui.click(cx, "rework-apply");
    ui.settle(cx).await;
    assert_eq!(subjects(&repo), "base,one,three");
    ui.press(cx, "tab");
    ui.act(cx, |window, cx| window.input("two again", cx));
    ui.click(cx, "rework-apply");
    ui.wait_gone(cx, "rework-view").await;
    assert_eq!(subjects(&repo), "base,one,two again,three");

    rework(&ui, cx, Wish::Drop, &["HEAD~1"]).await;
    ui.wait_said(cx, "prediction", "No conflicts").await;
    ui.click(cx, "rework-apply");
    ui.wait_gone(cx, "rework-view").await;
    assert_eq!(subjects(&repo), "base,one,three");
    assert!(!repo.path().join("two").exists());

    // The first commit has nothing to go into
    rework(&ui, cx, Wish::Squash, &["HEAD~2"]).await;
    assert!(!ui.has(cx, "rework-apply"));
}

#[gpui_kit::test]
async fn a_text_survives_a_change_elsewhere(cx: &mut TestAppContext) {
    let repo = line();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let one = repo.git(&["rev-parse", "HEAD~2"]);
    rework(&ui, cx, Wish::Reword, &[&one]).await;
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("First", cx));
    repo.commit("four", "four", "four");
    ui.click(cx, "rework-apply");
    ui.wait_said(cx, "rework-effect", "4 commits").await;
    assert_eq!(subjects(&repo), "base,one,two,three,four");
    ui.click(cx, "rework-apply");
    ui.wait_gone(cx, "rework-view").await;
    assert_eq!(subjects(&repo), "base,First,two,three,four");
}

#[gpui_kit::test]
async fn organizing_across_a_merge_keeps_it(cx: &mut TestAppContext) {
    let repo = line();
    repo.git(&["switch", "-qc", "side", "HEAD~1"]);
    repo.commit("side", "x", "side");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "side"]);
    let base = repo.git(&["rev-list", "--max-parents=0", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::organize_history(&state, base, window, cx);
    });
    ui.wait_for(cx, "rewrite-blocked").await;
    ui.click(cx, "draft-allow");
    ui.wait_for(cx, "draft:0").await;
    ui.press(cx, "d");
    // Moving does nothing here
    ui.press(cx, "alt-down");
    ui.click(cx, "draft-apply");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "rewrite-result").await;
    assert!(!repo.path().join("one").exists());
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
}

#[gpui_kit::test]
async fn a_commit_is_made_and_uploaded_in_one_step(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "First");
    let origin = repo.add_origin();
    let there = || {
        Git::at(&origin)
            .args(["log", "--format=%s", "main"])
            .run()
            .unwrap()
            .line()
    };
    repo.write("a.txt", "2\n");
    repo.git(&["add", "a.txt"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:a.txt").await;
    ui.type_message(cx, "Second");
    ui.click(cx, "commit-push");
    // Only this commit goes out, so there is no further question
    ui.wait(cx, |_, _| there() == "Second\nFirst").await;

    // Something else would go along: that has to be confirmed
    repo.commit("b.txt", "b", "Made elsewhere");
    repo.write("a.txt", "3\n");
    repo.git(&["add", "a.txt"]);
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, "staged:a.txt").await;
    ui.type_message(cx, "Third");
    ui.click(cx, "commit-push");
    ui.wait_subject(cx, &repo, "Third").await;
    ui.settle(cx).await;
    assert_eq!(there(), "Second\nFirst");
}

#[gpui_kit::test]
async fn the_first_line_follows_the_conventions(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["add", "one.txt"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:one.txt").await;
    ui.type_message(cx, "log in");
    ui.click(cx, "commit-type");
    ui.choose(cx, "feat");
    assert_eq!(ui.written(cx), "feat: log in");
    ui.click(cx, "commit-emoji");
    ui.choose(cx, "✨");
    assert_eq!(ui.written(cx), "feat: ✨ log in");
    ui.click(cx, "commit-type");
    ui.choose(cx, "Breaking change");
    assert_eq!(ui.written(cx), "feat!: ✨ log in");
    // Earlier messages, and back to what was written
    ui.press(cx, "alt-up");
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
        workspace.commit_message(cx) == "Second"
    })
    .await;
    ui.press(cx, "alt-up");
    assert_eq!(ui.written(cx), "First");
    ui.press(cx, "alt-down");
    ui.press(cx, "alt-down");
    assert_eq!(ui.written(cx), "feat!: ✨ log in");
}

#[cfg(unix)]
#[gpui_kit::test]
async fn hooks_are_skipped_once_and_new_notes_are_found(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "First");
    let hook = repo.path().join(".git/hooks/pre-commit");
    repo.write(".git/hooks/pre-commit", "#!/bin/sh\nexit 1\n");
    std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    repo.write("a.txt", "1\n// TODO: more\n");
    repo.git(&["add", "a.txt"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.checks.todos = true);
    });
    ui.wait_for(cx, "staged:a.txt").await;
    ui.click(cx, "message-menu");
    ui.choose(cx, "Skip hooks");
    ui.type_message(cx, "Second");
    ui.click(cx, "commit");
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "First");
    ui.click(cx, "ok");
    ui.wait_subject(cx, &repo, "Second").await;

    // The next one asks the hook again
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.checks.todos = false);
    });
    repo.write("a.txt", "3\n");
    repo.git(&["add", "a.txt"]);
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, "staged:a.txt").await;
    ui.type_message(cx, "Third");
    ui.click(cx, "commit");
    ui.settle(cx).await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Second");
}

#[gpui_kit::test]
async fn a_patch_with_commits_makes_them_again(cx: &mut TestAppContext) {
    use gitxium_core::patch::PatchSource;
    let repo = line();
    let ids = vec!["HEAD".to_owned(), "HEAD~1".to_owned()];
    let file = repo.sibling("series.patch");
    std::fs::write(
        &file,
        repo.repo.export_patch(&PatchSource::Commits { ids }).unwrap(),
    )
    .unwrap();
    repo.git(&["reset", "-q", "--hard", "HEAD~2"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let state = ui.state(cx);
    ui.act(cx, |_, cx| commands::check_patch(&state, file.clone(), cx));
    ui.wait_said(cx, "patch-note", "2 commits").await;
    ui.click(cx, "ok");
    ui.wait_subject(cx, &repo, "three").await;
    assert_eq!(subjects(&repo), "base,one,two,three");
    // Now the changes are there, so they can only be taken back
    ui.wait_gone(cx, "patch-view").await;
    ui.act(cx, |_, cx| commands::check_patch(&state, file, cx));
    ui.wait_said(cx, "patch-note", "do not fit").await;
    ui.click(cx, "patch-changes");
    ui.click(cx, "patch-reverse");
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| !repo.path().join("three").exists()).await;
    assert_eq!(subjects(&repo), "base,one,two,three");
}
