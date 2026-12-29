//! Working out conflicts: truthful names, the result, edits made elsewhere, and conflicts that are not about lines.

use gitxium_core::runner::Git;
use gpui_kit::App;

use super::*;
use crate::state::ConflictDraft;

const TOP: &str = "top\n";
const MIDDLE: &str = "1\n2\n3\n4\n5\n";

impl Ui {
    async fn wait_text(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| {
            window
                .try_find(name.clone())
                .is_some_and(|element| element.label().is_some_and(|label| label.contains(text)))
        })
        .await;
    }

    fn draft<R>(
        &self,
        cx: &mut TestAppContext,
        path: &str,
        read: impl FnOnce(&ConflictDraft, &App) -> R,
    ) -> R {
        self.act(cx, |_, cx| {
            let state = self.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            let draft = state.read(cx).conflict_drafts[path].clone();
            read(draft.read(cx), cx)
        })
    }

    pub(super) fn result(&self, cx: &mut TestAppContext, path: &str) -> String {
        self.draft(cx, path, |draft, cx| draft.result(cx).to_string())
    }

    fn click_part(&self, cx: &mut TestAppContext, button: &'static str, part: usize) {
        self.act(cx, |window, cx| window.click((button, part), cx));
    }

    async fn wait_part(&self, cx: &mut TestAppContext, button: &'static str, part: usize) {
        self.wait(cx, |window, _| window.try_find((button, part)).is_some())
            .await;
    }

    fn exists(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.try_find(name).is_some())
    }
}

fn stops(repo: &TestRepo, args: &[&str]) {
    let output = Git::at(repo.path()).writes().args(args).output().unwrap();
    assert_ne!(output.code, 0, "git {args:?} should have stopped");
}

fn text(first: &str, second: &str) -> String {
    format!("{TOP}{first}{MIDDLE}{second}end\n")
}

/// Two conflicts in `a.txt` and one in `b.txt`, between `main` and `topic`.
fn diverged() -> TestRepo {
    let repo = TestRepo::new();
    let commit = |a: String, b: &str, message: &str| {
        repo.write("a.txt", a);
        repo.write("b.txt", b);
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", message]);
    };
    commit(text("base one\n", "base two\n"), "b\n", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    commit(text("topic one\n", "topic two\n"), "b topic\n", "Topic work");
    repo.git(&["switch", "-q", "main"]);
    commit(text("main one\n", "main two\n"), "b main\n", "Main work");
    repo
}

/// Decides both files the same way and finishes the operation.
async fn decide(ui: &Ui, cx: &mut TestAppContext) {
    ui.wait_part(cx, "use-ours", 1).await;
    ui.wait_text(cx, "conflict-state", "2 of 2").await;
    ui.click_part(cx, "use-ours", 1);
    // The result is there while choosing
    let result = ui.result(cx, "a.txt");
    assert!(result.starts_with("top\nmain one\n1\n"), "{result}");
    assert!(result.contains("<<<<<<< "), "{result}");
    ui.wait_text(cx, "conflict-state", "1 of 2").await;
    ui.click(cx, "next-conflict");
    ui.wait_part(cx, "use-both", 3).await;
    ui.click_part(cx, "use-both", 3);
    ui.wait_text(cx, "conflict-state", "ready").await;
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict:a.txt").await;
}

#[gpui_kit::test]
async fn a_merge_and_a_rebase_of_the_same_commits_name_the_sides_differently(cx: &mut TestAppContext) {
    let expected = text("main one\n", "main two\ntopic two\n");

    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_text(cx, "conflict-operation", "Merging topic into main")
        .await;
    ui.wait_text(cx, "source-ours", "Current branch: main · ").await;
    ui.wait_text(cx, "source-ours", "Main work").await;
    ui.wait_text(cx, "source-theirs", "Branch being merged: topic · ")
        .await;
    ui.wait_text(cx, "source-base", "Base").await;
    decide(&ui, cx).await;
    assert_eq!(repo.read("a.txt"), expected);
    // One file is still open, so the operation cannot go on
    ui.click(cx, "ongoing-continue");
    ui.settle(cx).await;
    assert!(ui.exists(cx, "ongoing"));
    ui.wait_for(cx, "take-theirs").await;
    ui.click(cx, "take-theirs");
    ui.wait_gone(cx, "conflict-view").await;
    ui.click(cx, "ongoing-continue");
    ui.wait_gone(cx, "ongoing").await;
    assert_eq!(repo.git(&["show", "HEAD:b.txt"]), "b topic");
    assert_eq!(repo.git(&["log", "-1", "--format=%P"]).split(' ').count(), 2);
    drop(ui);

    // Now the commit of the current branch is the incoming side
    let repo = diverged();
    let topic = repo.git(&["rev-parse", "--short=7", "topic"]);
    repo.git(&["switch", "-q", "topic"]);
    stops(&repo, &["rebase", "main"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_text(cx, "conflict-operation", "Rebasing topic onto main")
        .await;
    ui.wait_text(cx, "source-ours", "Content on the new base: main · ")
        .await;
    ui.wait_text(cx, "source-theirs", &format!("Commit being replayed: {topic}"))
        .await;
    ui.wait_text(cx, "source-theirs", "Topic work").await;
    decide(&ui, cx).await;
    assert_eq!(repo.read("a.txt"), expected);
    ui.wait_for(cx, "take-theirs").await;
    ui.click(cx, "take-theirs");
    ui.wait_gone(cx, "conflict-view").await;
    ui.click(cx, "ongoing-continue");
    ui.wait_gone(cx, "ongoing").await;
    assert_eq!(repo.git(&["show", "HEAD:b.txt"]), "b topic");
    assert_eq!(repo.git(&["log", "--format=%s"]), "Topic work\nMain work\nBase");
}

#[gpui_kit::test]
async fn a_file_changed_elsewhere_is_never_overwritten(cx: &mut TestAppContext) {
    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_part(cx, "use-ours", 1).await;
    ui.click_part(cx, "use-ours", 1);
    ui.click(cx, "next-conflict");
    ui.wait_part(cx, "use-ours", 3).await;
    ui.click_part(cx, "use-ours", 3);
    ui.wait_text(cx, "conflict-state", "ready").await;

    let other = text("someone\n", "else\n");
    repo.write("a.txt", &other);
    // Whether or not the change was noticed by now, saving must not go through
    ui.click(cx, "save-resolution");
    ui.settle(cx).await;
    ui.wait_for(cx, "conflict-outside").await;
    assert_eq!(repo.read("a.txt"), other);
    ui.click(cx, "save-resolution");
    ui.click(cx, "take-ours");
    ui.settle(cx).await;
    assert_eq!(repo.read("a.txt"), other);
    assert_ne!(repo.git(&["ls-files", "-u", "a.txt"]), "");

    // Taking it over keeps the own result one undo away
    let mine = ui.result(cx, "a.txt");
    ui.click(cx, "take-outside");
    ui.wait_gone(cx, "conflict-outside").await;
    assert_eq!(ui.result(cx, "a.txt"), other);
    ui.click(cx, "result-undo");
    assert_eq!(ui.result(cx, "a.txt"), mine);
    assert_eq!(ui.draft(cx, "a.txt", |draft, _| draft.undecided()), Some(0));
    ui.click(cx, "result-redo");
    assert_eq!(ui.result(cx, "a.txt"), other);
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict:a.txt").await;
    assert_eq!(repo.git(&["show", ":a.txt"]), other.trim_end());
}

#[gpui_kit::test]
async fn a_file_resolved_in_an_editor_only_needs_to_be_marked(cx: &mut TestAppContext) {
    for simple in [false, true] {
        let repo = diverged();
        stops(&repo, &["merge", "topic"]);
        let markers = repo.read("a.txt");
        let ui = Ui::repo(cx, &repo, simple).await;
        ui.wait_text(cx, "conflict-state", "2 of 2").await;
        let start = ui.result(cx, "a.txt");

        // Half done: the other conflict can still be decided here
        let half = markers.replacen(
            "<<<<<<< HEAD\nmain one\n=======\ntopic one\n>>>>>>> topic\n",
            "both one\n",
            1,
        );
        assert_ne!(half, markers);
        repo.write("a.txt", &half);
        ui.press(cx, primary!("r"));
        ui.wait_text(cx, "conflict-state", "1 of 2").await;
        assert!(!ui.exists(cx, "conflict-outside"));

        // Back to how Git left it
        repo.write("a.txt", &markers);
        ui.press(cx, primary!("r"));
        ui.wait_text(cx, "conflict-state", "2 of 2").await;
        assert_eq!(ui.result(cx, "a.txt"), start);

        let done = text("mine one\n", "mine two\n");
        repo.write("a.txt", &done);
        ui.press(cx, primary!("r"));
        ui.wait_text(cx, "conflict-state", "Updated").await;
        assert_eq!(ui.result(cx, "a.txt"), done);
        assert!(!ui.exists(cx, "conflict-outside"));
        ui.draft(cx, "a.txt", |draft, _| assert!(!draft.is_written()));

        // The choices are one undo away
        ui.click(cx, "result-undo");
        assert_eq!(ui.result(cx, "a.txt"), start);
        ui.click(cx, "result-redo");
        assert_eq!(ui.result(cx, "a.txt"), done);
        ui.click(cx, "save-resolution");
        ui.wait(cx, |_, _| repo.git(&["ls-files", "-u", "a.txt"]).is_empty())
            .await;
        assert_eq!(repo.git(&["show", ":a.txt"]), done.trim_end());
        assert_eq!(repo.read("a.txt"), done);
    }
}

#[gpui_kit::test]
async fn a_file_resolved_before_it_is_shown_can_be_marked(cx: &mut TestAppContext) {
    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    // Nothing is left of the lines between the conflicts, so they cannot be told apart
    repo.write("a.txt", "rewritten\n<<<<<<< HEAD\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_text(cx, "conflict-state", "Updated").await;
    ui.click(cx, "save-resolution");
    ui.wait_text(cx, "conflict-state", "Line 2 ").await;
    assert_ne!(repo.git(&["ls-files", "-u", "a.txt"]), "");
    repo.write("a.txt", "rewritten\n");
    ui.press(cx, primary!("r"));
    ui.wait_text(cx, "conflict-state", "Updated").await;
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict:a.txt").await;
    assert_eq!(repo.git(&["show", ":a.txt"]), "rewritten");
}

#[gpui_kit::test]
async fn an_unsaved_result_survives_other_files_and_the_other_mode(cx: &mut TestAppContext) {
    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_part(cx, "use-ours", 1).await;
    ui.click(cx, "conflict-result");
    ui.act(cx, |window, cx| {
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-up"
            } else {
                "ctrl-home"
            },
            cx,
        );
        window.input("typed ", cx);
    });
    let typed = ui.result(cx, "a.txt");
    assert!(typed.starts_with("typed top\n<<<<<<< "), "{typed}");
    ui.click(cx, "conflict:b.txt");
    ui.wait_for(cx, "conflict-unsaved").await;
    ui.wait_text(cx, "conflict-state", "1 of 1").await;
    ui.click(cx, "conflict:a.txt");
    ui.wait_text(cx, "conflict-state", "2 of 2").await;
    assert_eq!(ui.result(cx, "a.txt"), typed);
    ui.click(cx, "mode");
    ui.wait_for(cx, "change:a.txt").await;
    ui.wait_text(cx, "conflict-state", "2 of 2").await;
    // Choosing works in the text as it is now
    ui.click_part(cx, "use-theirs", 1);
    let chosen = ui.result(cx, "a.txt");
    assert!(chosen.starts_with("typed top\ntopic one\n1\n"), "{chosen}");
    // Undo goes back through both, and stops there instead of undoing something in the repository
    for _ in 0..12 {
        ui.click(cx, "result-undo");
    }
    let start = ui.result(cx, "a.txt");
    assert!(start.starts_with("top\n<<<<<<< "), "{start}");
    ui.settle(cx).await;
    assert!(repo.path().join(".git/MERGE_HEAD").exists());
    assert_eq!(repo.repo.journal(5).unwrap().len(), 0);
}

#[gpui_kit::test]
async fn a_forgotten_marker_is_found_before_saving(cx: &mut TestAppContext) {
    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_part(cx, "use-ours", 1).await;
    for part in [1, 3] {
        ui.click_part(cx, "use-ours", part);
        ui.click(cx, "next-conflict");
        ui.wait_part(cx, "use-ours", if part == 1 { 3 } else { 1 }).await;
    }
    ui.wait_text(cx, "conflict-state", "ready").await;
    ui.click(cx, "conflict-result");
    ui.act(cx, |window, cx| {
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-up"
            } else {
                "ctrl-home"
            },
            cx,
        );
        window.input("=======\n", cx);
    });
    ui.click(cx, "save-resolution");
    ui.wait_text(cx, "conflict-state", "Line 1 ").await;
    assert_ne!(repo.git(&["ls-files", "-u", "a.txt"]), "");
    // The line break and the line itself are two steps
    ui.click(cx, "result-undo");
    ui.click(cx, "result-undo");
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict:a.txt").await;
    assert_eq!(repo.read("a.txt"), text("main one\n", "main two\n"));
}

#[gpui_kit::test]
async fn a_rebase_started_in_a_terminal_is_picked_up(cx: &mut TestAppContext) {
    let repo = diverged();
    repo.git(&["switch", "-q", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.settle(cx).await;
    assert!(!ui.exists(cx, "ongoing"));
    stops(&repo, &["rebase", "main"]);
    ui.press(cx, primary!("r"));
    ui.wait_text(cx, "conflict-operation", "Rebasing topic onto main")
        .await;

    // Two different ways back, and only one of them changes anything by itself
    ui.click(cx, "ongoing-snapshots");
    assert!(ui.page(cx) == Page::Journal);
    ui.settle(cx).await;
    assert!(ui.exists(cx, "ongoing"));
    ui.click(cx, "ongoing-abort");
    ui.wait_gone(cx, "ongoing").await;
    assert_eq!(repo.git(&["status", "--porcelain", "--branch"]), "## topic");
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Topic work");
}

#[gpui_kit::test]
async fn a_deleted_file_is_a_decision_of_its_own(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("f", "1\n", "Base");
    repo.commit("keep", "x\n", "Keep");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("f", "2\n", "Change");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["rm", "-q", "f"]);
    repo.git(&["commit", "-qm", "Remove"]);
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "conflict-decision").await;
    assert!(!ui.exists(cx, "conflict-result") && !ui.exists(cx, "take-disk"));
    ui.wait_text(cx, "take-ours", "Delete the file").await;
    ui.wait_text(cx, "take-theirs", "Keep the file").await;
    // Edited in the meantime: that becomes a third way
    repo.write("f", "3\n");
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, "take-disk").await;
    ui.click(cx, "take-disk");
    ui.wait_gone(cx, "conflict-view").await;
    assert_eq!(repo.git(&["show", ":f"]), "3");
}

#[gpui_kit::test]
async fn a_file_renamed_twice_gets_one_name(cx: &mut TestAppContext) {
    let body = "same\n".repeat(20);
    let repo = TestRepo::new();
    repo.commit("old.txt", &format!("a\n{body}b\n"), "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.git(&["mv", "old.txt", "theirs.txt"]);
    repo.commit("theirs.txt", &format!("a\n{body}B\n"), "Theirs");
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["mv", "old.txt", "ours.txt"]);
    repo.commit("ours.txt", &format!("A\n{body}b\n"), "Ours");
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_text(cx, "rename-theirs", "theirs.txt").await;
    ui.click(cx, "rename-theirs");
    ui.wait_gone(cx, "conflict-view").await;
    assert_eq!(repo.git(&["ls-files"]), "theirs.txt");
    assert_eq!(repo.read("theirs.txt"), format!("A\n{body}B\n"));
}

#[gpui_kit::test]
async fn windows_line_endings_are_kept(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("f", "1\r\n2\r\n3\r\n", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("f", "1\r\ntopic\r\n3\r\n", "Topic");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("f", "1\r\nmain\r\n3\r\n", "Main");
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_part(cx, "use-both", 1).await;
    ui.click_part(cx, "use-both", 1);
    ui.click(cx, "conflict-result");
    ui.act(cx, |window, cx| {
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-up"
            } else {
                "ctrl-home"
            },
            cx,
        );
        window.input("new\n", cx);
    });
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict-view").await;
    assert_eq!(repo.read("f"), "new\r\n1\r\nmain\r\ntopic\r\n3\r\n");
}

#[gpui_kit::test]
async fn a_result_comes_back_with_its_conflict_and_never_moves_to_another_one(cx: &mut TestAppContext) {
    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_part(cx, "use-ours", 1).await;
    ui.click_part(cx, "use-ours", 1);
    let mine = ui.result(cx, "a.txt");
    ui.click(cx, "ongoing-abort");
    ui.wait_gone(cx, "ongoing").await;
    ui.settle(cx).await;
    ui.perform(cx, &crate::actions::registry::UNDO);
    ui.wait_text(cx, "conflict-state", "1 of 2").await;
    assert_eq!(ui.result(cx, "a.txt"), mine);

    ui.click(cx, "ongoing-abort");
    ui.wait_gone(cx, "ongoing").await;
    ui.settle(cx).await;
    repo.commit("a.txt", &text("newer one\n", "newer two\n"), "Newer");
    stops(&repo, &["merge", "topic"]);
    ui.press(cx, primary!("r"));
    ui.wait_text(cx, "conflict-state", "2 of 2").await;
    assert!(ui.result(cx, "a.txt").contains("newer one"));
    ui.wait_for(cx, "conflict-earlier").await;
    ui.click(cx, "copy-earlier");
    let copied = ui.act(cx, |_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some(mine.as_str()));
    ui.click(cx, "drop-earlier");
    ui.wait_gone(cx, "conflict-earlier").await;
}

/// The smallest window still has room for a conflict and the result.
#[gpui_kit::test]
async fn everything_fits_the_smallest_window(cx: &mut TestAppContext) {
    let repo = diverged();
    stops(&repo, &["merge", "topic"]);
    for simple in [false, true] {
        let ui = Ui::repo(cx, &repo, simple).await;
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(880.), px(560.)));
        ui.wait_for(cx, "take-ours").await;
        ui.click(cx, "next-conflict");
        ui.click(cx, "previous-conflict");
        ui.wait_part(cx, "use-ours", 1).await;
        ui.act(cx, |window, _| {
            assert_eq!(window.viewport_size().height, px(560.));
            let view = window.find("conflict-view").bounds();
            for name in [
                "conflict-operation",
                "conflict-result",
                "save-resolution",
                "conflict-state",
            ] {
                let element = window.find(name);
                let bounds = element.bounds();
                assert!(element.visible(), "{name}");
                assert!(
                    bounds.bottom() <= view.bottom() && bounds.right() <= view.right(),
                    "{name} {bounds:?} {view:?}"
                );
            }
            assert!(window.find("conflict-result").bounds().size.height >= px(85.));
            assert!(window.find(("use-ours", 1usize)).visible());
        });
    }
}

#[gpui_kit::test]
async fn choices_survive_a_branch_that_moves_on(cx: &mut TestAppContext) {
    let repo = diverged();
    let topic = repo.git(&["rev-parse", "topic"]);
    stops(&repo, &["merge", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_part(cx, "use-ours", 1).await;
    ui.click_part(cx, "use-ours", 1);
    let chosen = ui.result(cx, "a.txt");
    let label = |ui: &Ui, cx: &mut TestAppContext| {
        ui.draft(cx, "a.txt", |draft, _| draft.details.file.theirs_label.clone())
    };
    let before = label(&ui, cx);
    let next = repo.git(&["commit-tree", "-p", &topic, "-m", "More", "topic^{tree}"]);
    repo.git(&["update-ref", "refs/heads/topic", &next]);
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let draft = state.read(cx).conflict_drafts["a.txt"].clone();
        draft.read(cx).details.file.theirs_label != before
    })
    .await;
    assert_eq!(ui.result(cx, "a.txt"), chosen);
    ui.draft(cx, "a.txt", |draft, _| {
        assert!(draft.is_written() && draft.earlier.is_none());
    });
}
