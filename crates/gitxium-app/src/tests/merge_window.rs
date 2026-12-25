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
