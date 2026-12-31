//! The merge window: choosing, typing, saving, and what it refuses to do.

use std::{fs, path::Path};

use gitxium_core::merge::files::{Inputs, Source};

use super::{preview::label, *};
use crate::{
    actions::registry,
    closing, commands,
    state::merging::{Goal, Request},
    views::{merge_window, pair_window},
};

/// The window next to that of the application.
#[derive(Clone, Copy)]
pub(super) struct Merge(pub AnyWindowHandle);

impl Ui {
    /// The window that opened last, which is not one of a repository.
    async fn other_window(&self, cx: &mut TestAppContext) -> Merge {
        let known = self.handle.window_id();
        let mut found = None;
        self.wait(cx, |_, cx| {
            let mut windows = cx.windows().into_iter();
            found = windows.find(|window| window.window_id() != known);
            found.is_some()
        })
        .await;
        let window = Merge(found.unwrap());
        cx.simulate_window_resize(window.0, gpui_kit::size(px(1400.), px(900.)));
        window
    }

    pub(super) async fn merge(&self, cx: &mut TestAppContext, request: Request) -> Merge {
        self.act(cx, |_, cx| merge_window::open(request, None, cx));
        self.other_window(cx).await
    }
}

impl Merge {
    pub(super) async fn wait(
        self,
        cx: &mut TestAppContext,
        ready: impl FnMut(&mut Window, &mut App) -> bool,
    ) {
        cx.wait_for(self.0, TIMEOUT, ready).await;
    }

    async fn wait_for(self, cx: &mut TestAppContext, name: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| window.try_find(name.clone()).is_some())
            .await;
    }

    async fn wait_label(self, cx: &mut TestAppContext, name: &'static str, text: &str) {
        self.wait(cx, |window, _| {
            window.try_find(name).is_some() && label(window, name).contains(text)
        })
        .await;
    }

    pub(super) fn act<R>(self, cx: &mut TestAppContext, act: impl FnOnce(&mut Window, &mut App) -> R) -> R {
        cx.update_window(self.0, |_, window, cx| {
            window.render_frame(cx);
            let result = act(window, cx);
            window.render_frame(cx);
            result
        })
        .unwrap()
    }

    pub(super) fn click(self, cx: &mut TestAppContext, name: &'static str) {
        self.act(cx, |window, cx| window.click(name, cx));
    }

    fn press(self, cx: &mut TestAppContext, key: &str) {
        self.act(cx, |window, cx| window.press(key, cx));
    }

    /// Waits until this is on disk and the window takes orders again.
    async fn wait_saved(self, cx: &mut TestAppContext, path: &Path, text: &str) {
        self.wait(cx, |window, _| {
            let free = window.find("merge-save-right").disabled() != Some(true);
            free && fs::read_to_string(path).unwrap() == text
        })
        .await;
    }

    /// Lets everything end that may still write.
    async fn settle(self, cx: &mut TestAppContext) {
        for _ in 0..20 {
            cx.executor().advance_clock(Duration::from_millis(100));
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(5));
        }
        self.act(cx, |_, _| {});
    }

    async fn gone(self, ui: &Ui, cx: &mut TestAppContext) {
        ui.wait(cx, |_, cx| !cx.windows().contains(&self.0)).await;
    }
}

fn write(folder: &Path, name: &str, text: &str) -> PathBuf {
    let path = folder.join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

const TAKE_LEFT: &str = if cfg!(target_os = "macos") {
    "ctrl-cmd-left"
} else {
    "alt-shift-left"
};

#[gpui_kit::test]
async fn two_files_are_merged_with_the_keyboard_and_saved(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let left = write(folder.path(), "left.txt", "1\nleft\n3\n4\n5\nlast left\n");
    let right = write(
        folder.path(),
        "right.txt",
        "1\r\nright\r\n3\r\n4\r\n5\r\nlast right\r\n",
    );
    let request = commands::merge_paths(None, left.clone(), right.clone(), Goal::Choose);
    let window = ui.merge(cx, request).await;
    window.wait_label(cx, "merge-place", "1 of 2").await;
    // The result begins as the right side; the keyboard takes the other one for the first difference
    window.press(cx, TAKE_LEFT);
    window.press(cx, "f7");
    window.wait_label(cx, "merge-place", "2 of 2").await;
    window.click(cx, "merge-take-both");
    window.click(cx, "merge-save-right");
    // The line endings of the file stay
    let merged = "1\r\nleft\r\n3\r\n4\r\n5\r\nlast left\r\nlast right\r\n";
    window.wait_saved(cx, &right, merged).await;
    assert!(fs::read_to_string(&left).unwrap().ends_with("last left\n"));
    // One history for everything
    window.click(cx, "merge-undo");
    window.click(cx, "merge-undo");
    window.click(cx, "merge-save-right");
    let original = "1\r\nright\r\n3\r\n4\r\n5\r\nlast right\r\n";
    window.wait_saved(cx, &right, original).await;
    window.press(cx, primary!("w"));
    window.gone(&ui, cx).await;
}

#[gpui_kit::test]
async fn a_result_that_is_not_saved_is_asked_about(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let left = write(folder.path(), "left.txt", "left\n");
    let right = write(folder.path(), "right.txt", "right\n");
    let request = commands::merge_paths(None, left, right.clone(), Goal::Choose);
    let window = ui.merge(cx, request).await;
    window.wait_label(cx, "merge-place", "1 of 1").await;
    window.click(cx, "merge-take-left");
    // Neither its own window nor the end of the application drops it
    window.press(cx, primary!("w"));
    window.wait_for(cx, "discard-and-close").await;
    window.click(cx, "keep-open");
    window
        .wait(cx, |window, _| window.try_find("discard-and-close").is_none())
        .await;
    cx.update(|cx| closing::request(closing::What::App, cx));
    let handles = [ui.handle, window.0];
    ui.wait(cx, |_, cx| {
        let asks = |handle: &AnyWindowHandle| {
            let asks = handle.update(cx, |_, window, cx| {
                window.render_frame(cx);
                window.try_find("discard-and-close").is_some()
            });
            asks.unwrap_or(false)
        };
        handles[1..].iter().any(asks)
    })
    .await;
    assert_eq!(fs::read_to_string(&right).unwrap(), "right\n");
}

#[gpui_kit::test]
async fn a_file_changed_meanwhile_is_only_replaced_on_request(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let left = write(folder.path(), "left.txt", "left\n");
    let right = write(folder.path(), "right.txt", "right\n");
    let request = commands::merge_paths(None, left.clone(), right, Goal::Choose);
    let window = ui.merge(cx, request).await;
    window.wait_label(cx, "merge-place", "1 of 1").await;
    fs::write(&left, "somebody else\n").unwrap();
    window.click(cx, "merge-save-left");
    window.wait_for(cx, "merge-problem").await;
    assert_eq!(fs::read_to_string(&left).unwrap(), "somebody else\n");
    window.click(cx, "merge-replace");
    window
        .wait(cx, |_, _| fs::read_to_string(&left).unwrap() == "right\n")
        .await;
}

#[gpui_kit::test]
async fn one_sided_changes_are_taken_and_conflicts_stay_open(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let base = write(folder.path(), "base", "a\n1\nb\n2\nc\nlet x = 1;\n");
    let left = write(folder.path(), "left", "A\n1\nb\n2\nc left\nlet y = 1;\n");
    let right = write(folder.path(), "right", "a\n1\nB\n2\nc right\nlet x = 2;\n");
    let out = folder.path().join("out");
    let request = commands::merge_paths(Some(base), left, right, Goal::File(out.clone()));
    let window = ui.merge(cx, request).await;
    // It begins at the question, not at what was answered already
    window.wait_label(cx, "merge-place", "3 of 3").await;
    window.wait_label(cx, "merge-state", "1 of 3").await;
    window.press(cx, primary!("s"));
    window.act(cx, |_, _| {});
    assert!(!out.exists());
    window.click(cx, "merge-take-left");
    window.wait_label(cx, "merge-state", "ready").await;
    window.click(cx, "merge-save");
    window.gone(&ui, cx).await;
    assert_eq!(
        fs::read_to_string(&out).unwrap(),
        "A\n1\nB\n2\nc left\nlet y = 1;\n"
    );
}

#[gpui_kit::test]
async fn a_conflict_moves_into_the_merge_window_with_what_was_done(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let text = |a: &str, b: &str| format!("{a}\n1\n2\n3\n{b}\n");
    repo.commit("note.txt", &text("a", "b"), "Base");
    repo.git(&["checkout", "-q", "-b", "other"]);
    repo.commit("note.txt", &text("a theirs", "b theirs"), "Theirs");
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("note.txt", &text("a ours", "b ours"), "Ours");
    assert!(repo.repo.merge("other", Default::default()).is_err());
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "merge-window").await;
    // The commands of the merge window work on the page as well
    ui.perform(cx, &registry::TAKE_LEFT);
    ui.click(cx, "merge-window");
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-state", "1 of 2").await;
    window.click(cx, "merge-take-right");
    window.click(cx, "merge-save");
    window.gone(&ui, cx).await;
    ui.wait_gone(cx, "conflict-view").await;
    assert_eq!(repo.read("note.txt"), text("a ours", "b theirs"));
    assert_eq!(repo.git(&["ls-files", "-u"]), "");
    assert_eq!(repo.repo.journal(1).unwrap()[0].action, "conflict.resolve");
}

#[gpui_kit::test]
async fn an_earlier_version_of_a_file_is_merged_into_it(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    // Without a program chosen for it, comparing outside means this window
    ui.perform(cx, &registry::EXTERNAL_DIFF);
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-place", "1 of 1").await;
    window.click(cx, "merge-take-left");
    window.click(cx, "merge-save-right");
    window.wait(cx, |_, _| repo.read("one.txt") == "1\n2\n3\n").await;
    assert_eq!(repo.repo.journal(1).unwrap()[0].action, "merge.save");
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
}

#[gpui_kit::test]
async fn files_without_text_are_offered_as_a_whole(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let out = folder.path().join("out");
    let request = Request {
        inputs: Inputs {
            left: Source::Data(b"a\0b"[..].into()),
            right: Source::Data(b"c\0d"[..].into()),
            base: None,
            labels: Default::default(),
        },
        titles: ["one".into(), "two".into()],
        name: "f.bin".into(),
        goal: Goal::File(out.clone()),
        begun: None,
        encoding: None,
    };
    let window = ui.merge(cx, request).await;
    window.wait_for(cx, "merge-whole").await;
    window.click(cx, "merge-whole-right");
    window.gone(&ui, cx).await;
    assert_eq!(fs::read(&out).unwrap(), b"c\0d");
}

#[gpui_kit::test]
async fn files_are_taken_over_from_one_folder_to_the_other(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let (a, b) = (folder.path().join("a"), folder.path().join("b"));
    write(&a, "both.txt", "old\n");
    write(&b, "both.txt", "new\n");
    write(&b, "only.txt", "1\n");
    ui.act(cx, |_, cx| pair_window::open_paths(a.clone(), b.clone(), cx));
    let window = ui.other_window(cx).await;
    window.wait_for(cx, "pair-file:only.txt").await;
    // Replacing asks, and staying is the safe answer
    window.click(cx, "pair-to-left");
    window.wait_for(cx, "ok").await;
    assert_eq!(fs::read_to_string(a.join("both.txt")).unwrap(), "old\n");
    window.click(cx, "ok");
    window
        .wait(cx, |window, _| window.try_find("pair-file:both.txt").is_none())
        .await;
    assert_eq!(fs::read_to_string(a.join("both.txt")).unwrap(), "new\n");
    // A file that is not there yet takes nothing away
    window.click(cx, "pair-to-left");
    window.wait_for(cx, "pair-same").await;
    assert_eq!(fs::read_to_string(a.join("only.txt")).unwrap(), "1\n");
}

/// Two places that both sides added differently, as files without a common ancestor.
fn unrelated(folder: &Path, out: &Path) -> Request {
    let left = write(folder, "left", "a left\nsame\nb left\n");
    let right = write(folder, "right", "a right\nsame\nb right\n");
    let base = write(folder, "base", "");
    commands::merge_paths(Some(base), left, right, Goal::File(out.to_owned()))
}

#[gpui_kit::test]
async fn markers_are_found_although_the_conflicts_cannot_be_told_apart(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let out = folder.path().join("out");
    // From the middle of the first conflict to the middle of the second one everything was deleted
    let mut request = unrelated(folder.path(), &out);
    request.begun = Some("<<<<<<< left\na left\n=======\nb right\n>>>>>>> right\n".into());
    let window = ui.merge(cx, request).await;
    window.wait_for(cx, "merge-save").await;
    window.click(cx, "merge-save");
    window.settle(cx).await;
    assert!(!out.exists());
    window.wait_label(cx, "merge-state", "Line 1").await;

    // Without markers the user has to say that this is the result
    let mut request = unrelated(folder.path(), &out);
    request.begun = Some("all by hand\n".into());
    window.act(cx, |window, _| window.remove_window());
    window.gone(&ui, cx).await;
    let window = ui.merge(cx, request).await;
    window.wait_for(cx, "merge-save").await;
    window.click(cx, "merge-save");
    window.settle(cx).await;
    assert!(!out.exists());
    window.click(cx, "ok");
    window.gone(&ui, cx).await;
    assert_eq!(fs::read_to_string(&out).unwrap(), "all by hand\n");
}

#[gpui_kit::test]
async fn a_result_file_changed_since_the_window_opened_is_not_written_over(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let out = write(folder.path(), "out", "from git\n");
    let window = ui.merge(cx, unrelated(folder.path(), &out)).await;
    window.wait_label(cx, "merge-state", "2 of 2").await;
    fs::write(&out, "somebody else\n").unwrap();
    for _ in 0..2 {
        window.click(cx, "merge-take-left");
        window.click(cx, "merge-next");
    }
    window.click(cx, "merge-save");
    window.wait_for(cx, "merge-problem").await;
    assert_eq!(fs::read_to_string(&out).unwrap(), "somebody else\n");
    window.click(cx, "merge-replace");
    window.gone(&ui, cx).await;
    assert_eq!(fs::read_to_string(&out).unwrap(), "a left\nsame\nb left\n");
}

#[gpui_kit::test]
async fn a_whole_version_does_not_replace_what_nobody_has_seen(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let out = write(folder.path(), "out", "from git\n");
    let request = commands::merge_paths(
        None,
        write(folder.path(), "left", "a\0"),
        write(folder.path(), "right", "b\0"),
        Goal::File(out.clone()),
    );
    let window = ui.merge(cx, request).await;
    window.wait_for(cx, "merge-whole").await;
    fs::write(&out, "somebody else\n").unwrap();
    window.click(cx, "merge-whole-right");
    window.settle(cx).await;
    assert_eq!(fs::read_to_string(&out).unwrap(), "somebody else\n");
}

#[cfg(unix)]
#[gpui_kit::test]
async fn a_link_of_a_repository_is_no_way_to_the_file_behind_it(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let outside = tempfile::tempdir().unwrap();
    let target = write(outside.path(), "target", "outside\n");
    std::os::unix::fs::symlink("before", repo.path().join("link")).unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Link"]);
    fs::remove_file(repo.path().join("link")).unwrap();
    std::os::unix::fs::symlink(&target, repo.path().join("link")).unwrap();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:link").await;
    ui.click(cx, "unstaged:link");
    ui.perform(cx, &registry::EXTERNAL_DIFF);
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-place", "1 of 1").await;
    window.act(cx, |window, _| {
        assert!(window.try_find("merge-save-right").is_none())
    });
    assert_eq!(fs::read_to_string(&target).unwrap(), "outside\n");
}

/// Opens the window the way `git difftool` does.
fn difftool(left: &Path, right: &Path) -> crate::Tool {
    let arguments = ["--merge-two".into(), left.into(), right.into()];
    crate::requested_tool(arguments.into_iter()).unwrap()
}

#[gpui_kit::test]
async fn git_difftool_offers_only_files_that_last(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let blob = write(folder.path(), "git-blob-a1b2c3/one.txt", "1\n2\n3\n");
    let real = repo.path().join("one.txt");
    ui.act(cx, |_, cx| difftool(&blob, &real).open(cx));
    let window = ui.other_window(cx).await;
    window.wait_for(cx, "merge-save-right").await;
    window.act(cx, |window, _| {
        assert!(window.try_find("merge-save-left").is_none());
        window.remove_window();
    });
    window.gone(&ui, cx).await;

    // An added file
    let nothing = Path::new(if cfg!(windows) { "nul" } else { "/dev/null" });
    ui.act(cx, |_, cx| difftool(nothing, &real).open(cx));
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-place", "1 of 1").await;
    window.wait_for(cx, "merge-save-right").await;
}

#[gpui_kit::test]
async fn redo_is_offered_only_after_undo(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let window = ui
        .merge(cx, unrelated(folder.path(), &folder.path().join("out")))
        .await;
    window.wait_for(cx, "merge-redo").await;
    let blocked = |cx: &mut TestAppContext| {
        window.act(cx, |window, _| window.find("merge-redo").disabled() == Some(true))
    };
    assert!(blocked(cx));
    window.click(cx, "merge-take-left");
    assert!(blocked(cx));
    window.click(cx, "merge-undo");
    assert!(!blocked(cx));
    window.click(cx, "merge-redo");
    assert!(blocked(cx));
    window.click(cx, "merge-undo");
    window.click(cx, "merge-take-right");
    assert!(blocked(cx));
}

#[gpui_kit::test]
async fn text_typed_on_the_page_meanwhile_is_kept(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "merge-window").await;
    ui.click(cx, "merge-window");
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-state", "1 of 1").await;
    ui.perform(cx, &registry::TAKE_LEFT);
    // The same conflict has one window
    ui.click(cx, "merge-window");
    window.settle(cx).await;
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    window.click(cx, "merge-take-right");
    window.click(cx, "merge-save");
    window.gone(&ui, cx).await;
    assert_eq!(repo.read("note.txt"), "theirs\n");
    assert_eq!(ui.result(cx, "note.txt"), "ours\n");
}

#[gpui_kit::test]
async fn a_conflict_is_read_again_and_the_result_goes_along(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "merge-window").await;
    ui.click(cx, "merge-window");
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-state", "1 of 1").await;
    window.click(cx, "merge-take-right");
    repo.write("note.txt", "somebody else\n");
    window.click(cx, "merge-save");
    window.wait_for(cx, "merge-problem").await;
    window.click(cx, "merge-reload");
    window
        .wait(cx, |window, _| window.try_find("merge-problem").is_none())
        .await;
    window.wait_label(cx, "merge-state", "ready").await;
    window.click(cx, "merge-save");
    window.gone(&ui, cx).await;
    assert_eq!(repo.read("note.txt"), "theirs\n");
}

/// Away to an editor and back.
fn come_back(ui: &Ui, window: Merge, cx: &mut TestAppContext) {
    ui.act(cx, |window, _| window.activate_window());
    cx.run_until_parked();
    window.act(cx, |window, _| window.activate_window());
    cx.run_until_parked();
}

#[gpui_kit::test]
async fn a_conflict_resolved_in_an_editor_arrives_in_the_window(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "merge-window").await;
    ui.click(cx, "merge-window");
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-state", "1 of 1").await;
    window.settle(cx).await;
    repo.write("note.txt", "by hand\n");
    come_back(&ui, window, cx);
    window.wait_label(cx, "merge-state", "Updated").await;
    window.act(cx, |window, _| {
        assert!(window.try_find("merge-problem").is_none())
    });

    // With work of its own the window asks
    window.click(cx, "merge-undo");
    window.wait_label(cx, "merge-state", "1 of 1").await;
    window.click(cx, "merge-take-left");
    window.wait_label(cx, "merge-state", "ready").await;
    repo.write("note.txt", "by hand again\n");
    come_back(&ui, window, cx);
    window.wait_for(cx, "merge-take-outside").await;
    window.click(cx, "merge-take-outside");
    window.settle(cx).await;
    window.click(cx, "merge-save");
    window.gone(&ui, cx).await;
    assert_eq!(repo.git(&["show", ":note.txt"]), "by hand again");
}

#[gpui_kit::test]
async fn the_window_starts_with_what_is_on_disk_and_notices_the_end(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    repo.write("note.txt", "by hand\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_said(cx, "conflict-state", "Updated").await;
    ui.click(cx, "merge-window");
    let window = ui.other_window(cx).await;
    window.wait_label(cx, "merge-state", "Updated").await;
    repo.git(&["add", "note.txt"]);
    come_back(&ui, window, cx);
    window.wait_label(cx, "merge-problem", "resolved elsewhere").await;
    // Nothing would be lost
    window.press(cx, primary!("w"));
    window.gone(&ui, cx).await;
}

#[gpui_kit::test]
async fn sides_that_change_are_read_again(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    // Within a repository, as files in the folder for temporary ones count as copies
    let repo = TestRepo::new();
    let left = write(repo.path(), "left.txt", "1\nleft\n3\n4\n5\n6\n");
    let right = write(repo.path(), "right.txt", "1\nright\n3\n4\n5\n6\n");
    let request = commands::merge_paths(None, left.clone(), right, Goal::Choose);
    let window = ui.merge(cx, request).await;
    window.wait_label(cx, "merge-place", "1 of 1").await;
    fs::write(&left, "1\nleft\n3\n4\n5\nsix\n").unwrap();
    come_back(&ui, window, cx);
    window.wait_label(cx, "merge-place", "1 of 2").await;
    window.click(cx, "merge-take-left");
    fs::write(&left, "1\nleft\n3\n4\n5\n6\n").unwrap();
    come_back(&ui, window, cx);
    // Work is only dropped after asking
    window.wait_for(cx, "merge-read-again").await;
    window.click(cx, "merge-read-again");
    window.wait_for(cx, "ok").await;
    window.click(cx, "ok");
    window.wait_label(cx, "merge-place", "1 of 1").await;
}

#[gpui_kit::test]
async fn compared_folders_are_read_again(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let (a, b) = (folder.path().join("a"), folder.path().join("b"));
    write(&a, "m.txt", "old\n");
    write(&b, "m.txt", "new\n");
    ui.act(cx, |_, cx| pair_window::open_paths(a.clone(), b.clone(), cx));
    let window = ui.other_window(cx).await;
    window.wait_for(cx, "pair-file:m.txt").await;
    write(&b, "a.txt", "1\n");
    come_back(&ui, window, cx);
    window.wait_for(cx, "pair-file:a.txt").await;
    // The same file stays on show, although another one comes first now
    window.act(cx, |window, _| {
        assert_eq!(window.find("pair-file:m.txt").selected(), Some(true));
    });
    write(&b, "m.txt", "old\n");
    come_back(&ui, window, cx);
    window
        .wait(cx, |window, _| window.try_find("pair-file:m.txt").is_none())
        .await;
}

#[gpui_kit::test]
async fn both_versions_share_the_width_as_the_user_likes(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    let out = write(folder.path(), "out", "from git\n");
    let window = ui.merge(cx, unrelated(folder.path(), &out)).await;
    window.wait_label(cx, "merge-state", "2 of 2").await;
    let widths = |cx: &mut TestAppContext| {
        window.act(cx, |window, _| {
            ["merge-left", "merge-gutter", "merge-right"]
                .map(|name| f32::from(window.find(name).bounds().size.width))
        })
    };
    let before = widths(cx);
    assert!((before[0] - before[2]).abs() < 1.5, "{before:?}");
    window.act(cx, |window, cx| {
        let from = window.find("merge-divider").bounds().center();
        window.drag(from, from + point(px(80.), px(0.)), cx);
    });
    let after = widths(cx);
    assert!((after[0] - before[0] - 80.).abs() < 1.5, "{before:?} {after:?}");
    // The bands in between keep their place and their clicks
    assert_eq!(after[1], before[1]);
    assert!((before[2] - after[2] - 80.).abs() < 1.5, "{before:?} {after:?}");
}
