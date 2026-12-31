//! Browsing the files of a commit and getting a single old file back.

use gitxium_core::{browse::LineMarks, runner::Git};
use gpui_kit::test::TestQueryExt as _;

use super::{preview::label, *};
use crate::views::browse::{self, BrowseView};

impl Ui {
    /// Runs a menu entry of the only file of the selected commit.
    async fn menu_on_file(&self, cx: &mut TestAppContext, path: &str, entry: &str) {
        // The commit selected before stays on screen until this one is loaded
        self.wait(cx, |window, _| {
            window.try_find(("commit-file-row", 0usize)).is_some()
                && !window.find_all_by_label(path).is_empty()
        })
        .await;
        self.act(cx, |window, cx| {
            window.right_click(("commit-file-row", 0usize), cx)
        });
        self.choose_entry(cx, entry).await;
    }

    async fn wait_selected(&self, cx: &mut TestAppContext, row: &str) {
        let row = id(row.to_owned());
        self.wait(cx, |window, _| {
            window
                .try_find(row.clone())
                .is_some_and(|row| row.selected() == Some(true))
        })
        .await;
    }
}

/// `guide.md` was written, renamed to `docs/manual.md`, changed and finally deleted.
fn renamed() -> (TestRepo, [String; 4]) {
    let repo = TestRepo::new();
    let text = "first\nsecond\nthird\nfourth\nfifth\n";
    repo.commit("other", "other\n", "Start");
    let written = repo.commit("guide.md", text, "Write");
    std::fs::create_dir(repo.path().join("docs")).unwrap();
    repo.git(&["mv", "guide.md", "docs/manual.md"]);
    repo.git(&["commit", "-qm", "Rename"]);
    let moved = repo.git(&["rev-parse", "HEAD"]);
    let changed = repo.commit("docs/manual.md", &format!("{text}sixth\n"), "Extend");
    repo.git(&["rm", "-q", "docs/manual.md"]);
    repo.git(&["commit", "-qm", "Delete"]);
    let deleted = repo.git(&["rev-parse", "HEAD"]);
    (repo, [written, moved, changed, deleted])
}

/// T07: find a file across its rename, restore only that file, undo it.
#[gpui_kit::test]
async fn an_old_file_is_found_across_a_rename_restored_and_undone(cx: &mut TestAppContext) {
    let (repo, [written, moved, _, deleted]) = renamed();
    repo.write("other", "staged\n");
    repo.git(&["add", "other"]);
    repo.write("other", "unstaged\n");
    let index = repo.git(&["ls-files", "-s"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &deleted).await;
    ui.click(cx, &deleted);
    // The deleted file leads to its history, which goes on under the old name
    ui.menu_on_file(cx, "docs/manual.md", "File history").await;
    ui.wait(cx, |window, _| {
        label(window, "file-page-title") == "History of manual.md"
    })
    .await;
    for commit in [&moved, &written] {
        ui.wait_for(cx, commit).await;
    }
    ui.click(cx, &written);
    ui.menu_on_file(cx, "guide.md", "Restore this file from here…")
        .await;
    let restored = repo.path().join("guide.md");
    ui.wait(cx, |_, _| restored.exists()).await;
    assert_eq!(repo.read("guide.md"), "first\nsecond\nthird\nfourth\nfifth\n");
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), deleted);
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");
    assert_eq!(repo.git(&["ls-files", "-s"]), index);
    assert_eq!(repo.read("other"), "unstaged\n");

    // What was done since then stays
    repo.write("other", "later\n");
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait(cx, |_, _| !restored.exists()).await;
    assert_eq!(repo.read("other"), "later\n");
    assert_eq!(repo.git(&["ls-files", "-s"]), index);
}

#[gpui_kit::test]
async fn a_deleted_file_comes_back_from_the_commit_that_deleted_it(cx: &mut TestAppContext) {
    let (repo, [.., deleted]) = renamed();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &deleted).await;
    ui.click(cx, &deleted);
    ui.menu_on_file(cx, "docs/manual.md", "Restore version before this commit")
        .await;
    let restored = repo.path().join("docs/manual.md");
    ui.wait(cx, |_, _| restored.exists()).await;
    assert!(repo.read("docs/manual.md").ends_with("sixth\n"));
    assert_eq!(repo.git(&["status", "--porcelain", "-uall"]), "?? docs/manual.md");
}

/// The window with the files of a version.
#[derive(Clone, Copy)]
pub(super) struct Browse(AnyWindowHandle);

impl Ui {
    pub(super) async fn browse(&self, cx: &mut TestAppContext, commit: &str) -> Browse {
        self.press(cx, primary!("2"));
        self.menu_on(cx, commit, "Browse files").await;
        let known = self.handle.window_id();
        let mut found = None;
        self.wait(cx, |_, cx| {
            found = cx
                .windows()
                .into_iter()
                .find(|window| window.window_id() != known);
            found.is_some()
        })
        .await;
        let window = Browse(found.unwrap());
        cx.simulate_window_resize(window.0, gpui_kit::size(px(1400.), px(900.)));
        window
    }
}

impl Browse {
    async fn wait(self, cx: &mut TestAppContext, ready: impl FnMut(&mut Window, &mut App) -> bool) {
        cx.wait_for(self.0, TIMEOUT, ready).await;
    }

    async fn wait_for(self, cx: &mut TestAppContext, name: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| window.try_find(name.clone()).is_some())
            .await;
    }

    async fn wait_gone(self, cx: &mut TestAppContext, name: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| window.try_find(name.clone()).is_none())
            .await;
    }

    pub(super) async fn wait_selected(self, cx: &mut TestAppContext, row: &str) {
        let row = id(row.to_owned());
        self.wait(cx, |window, _| {
            window
                .try_find(row.clone())
                .is_some_and(|row| row.selected() == Some(true))
        })
        .await;
    }

    pub(super) fn view(self, cx: &mut TestAppContext) -> Entity<BrowseView> {
        self.act(cx, |_, cx| browse::of_window(self.0.window_id(), cx).unwrap())
    }

    pub(super) async fn wait_text(self, cx: &mut TestAppContext, text: &str) {
        let view = self.view(cx);
        self.wait(cx, |_, cx| {
            view.read(cx)
                .code()
                .read(cx)
                .text()
                .is_some_and(|shown| shown == text)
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

    pub(super) fn click(self, cx: &mut TestAppContext, name: &str) {
        let name = id(name.to_owned());
        self.act(cx, |window, cx| window.click(name, cx));
    }

    fn press(self, cx: &mut TestAppContext, key: &str) {
        self.act(cx, |window, cx| window.press(key, cx));
    }

    fn says(self, cx: &mut TestAppContext, name: &'static str) -> String {
        self.act(cx, |window, _| label(window, name))
    }

    fn marks(self, cx: &mut TestAppContext) -> LineMarks {
        let view = self.view(cx);
        self.act(cx, |_, cx| view.read(cx).code().read(cx).marks())
    }

    async fn menu_on(self, cx: &mut TestAppContext, row: &str, entry: &str) {
        let row = id(row.to_owned());
        self.act(cx, |window, cx| window.right_click(row, cx));
        self.wait_for(cx, "popup-menu").await;
        self.act(cx, |window, cx| {
            let item = window.find_all_by_label(entry).pop().expect("a menu entry");
            let item = item.path().last().unwrap().clone();
            window.within("popup-menu").click(item, cx);
        });
    }
}

#[gpui_kit::test]
async fn every_file_of_a_commit_can_be_browsed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("src/deep/a.txt", "deep\n", "One");
    repo.commit("src/b.txt", "old b\n", "Two");
    let old = repo.commit("readme", "old readme\n", "Three");
    repo.commit("src/b.txt", "new b\n", "Four");
    let ui = Ui::repo(cx, &repo, false).await;
    let head = repo.git(&["rev-parse", "HEAD"]);
    let browse = ui.browse(cx, &old).await;
    // Begins with what the commit changed
    browse.wait_selected(cx, "browse:readme").await;
    browse.wait_text(cx, "old readme\n").await;
    assert_eq!(browse.says(cx, "browse-footer"), "Changed files: 1");
    assert_eq!(browse.says(cx, "browse-about"), "Three");
    // With the keys into folders and to files the commit did not change
    browse.press(cx, "up");
    browse.wait_selected(cx, "browse:src").await;
    browse.press(cx, "right");
    browse.wait_for(cx, "browse:src/b.txt").await;
    browse.press(cx, "right");
    browse.wait_selected(cx, "browse:src/deep").await;
    // The file stays while folders are walked through
    browse.wait_text(cx, "old readme\n").await;
    browse.press(cx, "down");
    browse.wait_text(cx, "old b\n").await;
    browse.press(cx, "left");
    browse.wait_selected(cx, "browse:src").await;
    browse.press(cx, "left");
    browse.wait_gone(cx, "browse:src/b.txt").await;

    // The filter looks into all folders
    browse.click(cx, "browse-filter");
    browse.act(cx, |window, cx| window.input("A.TXT", cx));
    browse.wait_for(cx, "browse:src/deep/a.txt").await;
    browse.wait_gone(cx, "browse:readme").await;
    browse.press(cx, "enter");
    browse.wait_text(cx, "deep\n").await;

    // The page behind it stays, and nothing is checked out
    ui.wait_for(cx, "history-list").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[gpui_kit::test]
async fn changed_files_have_a_list_marks_and_a_diff(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let text = |second: &str| format!("one\n{second}\nthree\nfour\n");
    repo.commit("a/one.txt", &text("two"), "One");
    repo.commit("gone.txt", "gone\n", "Two");
    repo.commit("same.txt", "same\n", "Three");
    repo.write("a/one.txt", text("changed"));
    repo.git(&["rm", "-q", "gone.txt"]);
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Change"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &head).await;
    browse.wait_selected(cx, "browse:a/one.txt").await;
    browse.wait_text(cx, &text("changed")).await;
    let view = browse.view(cx);
    browse
        .wait(cx, |_, cx| view.read(cx).code().read(cx).place().1 == 1)
        .await;
    assert_eq!(browse.marks(cx).added.first(), Some(&(1..2)));
    assert_eq!(browse.says(cx, "browse-place"), "1/1");

    browse.click(cx, "browse-changed");
    browse.wait_gone(cx, "browse:same.txt").await;
    browse.click(cx, "browse-kind:D");
    browse.wait_gone(cx, "browse:a/one.txt").await;
    browse.click(cx, "browse-kind:D");
    browse.wait_for(cx, "browse:a/one.txt").await;
    browse.click(cx, "browse-diff");
    browse.wait_for(cx, "diff-body").await;
    browse.click(cx, "browse-content");
    browse.wait_gone(cx, "diff-body").await;
    // Past the last change the next file goes on. A deleted one has nothing but its diff
    browse.click(cx, "browse-next");
    browse.wait_selected(cx, "browse:gone.txt").await;
    browse.wait_for(cx, "diff-body").await;
    assert!(browse.act(cx, |window, _| window.try_find("browse-restore").is_none()));
    // Only among the files that are listed
    browse.click(cx, "browse:a/one.txt");
    browse.act(cx, |window, cx| {
        window.click("browse-filter", cx);
        window.input("a/one", cx);
    });
    browse.wait_gone(cx, "browse:gone.txt").await;
    browse.wait_for(cx, "browse-next").await;
    browse.click(cx, "browse-next");
    cx.run_until_parked();
    browse.wait_selected(cx, "browse:a/one.txt").await;
    browse.click(cx, "browse-filter");
    browse.press(cx, "escape");
    // Everything has its place in the smallest window
    cx.simulate_window_resize(browse.0, gpui_kit::size(px(880.), px(560.)));
    browse.act(cx, |window, _| {
        let (left, right) = (
            window.find("browse-content").bounds(),
            window.find("browse-diff").bounds(),
        );
        assert!(
            left.size.width > px(40.) && right.size.width > px(25.),
            "{left:?} {right:?}"
        );
        assert!(window.find("browse-options").bounds().right() <= px(880.));
    });
    cx.simulate_window_resize(browse.0, gpui_kit::size(px(1400.), px(900.)));
    // The choice of the list is kept for the next window
    assert!(browse.act(cx, |_, cx| settings(cx).browse.only_changed));
    browse.click(cx, "browse-all");
    browse.wait_for(cx, "browse:same.txt").await;
}

#[gpui_kit::test]
async fn a_merge_shows_what_each_side_and_the_merge_itself_did(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    repo.write("note.txt", "by hand\n");
    repo.write("more.txt", "more\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Merge"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &head).await;
    browse.wait_for(cx, "browse-basis-3").await;
    browse.click(cx, "browse-basis-2");
    browse
        .wait(cx, |window, _| {
            window.find("browse-basis-2").selected() == Some(true)
        })
        .await;
    browse.click(cx, "browse-basis-3");
    browse.wait_text(cx, "more\n").await;
    let footer = |window: &mut Window| label(window, "browse-footer");
    browse
        .wait(cx, |window, _| footer(window) == "Changed files: 2")
        .await;
}

#[gpui_kit::test]
async fn authors_and_blame_are_shown_on_demand(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let old = repo.commit("a.rs", "use b;\n\nfn one() {\n    1\n}\n\nfn two() {}\n", "One");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &old).await;
    let view = browse.view(cx);
    let stories = |cx: &App| view.read(cx).code().read(cx).story_lines();
    browse.wait(cx, |_, cx| stories(cx) == [2, 6]).await;
    assert!(browse.act(cx, |window, _| window.try_find("browse-blame-lines").is_none()));
    browse.click(cx, "browse-blame");
    browse.wait_for(cx, "browse-blame-lines").await;
    browse
        .wait(cx, |_, cx| view.read(cx).code().read(cx).blamed())
        .await;
    browse.act(cx, |_, cx| {
        update_settings(cx, |settings| assert!(settings.browse.blame))
    });
    // A line leads to its commit, in the window of the repository
    browse.act(cx, |window, cx| {
        window.click_at("browse-blame-lines", point(px(20.), px(30.)), cx);
    });
    ui.wait_selected(cx, &old).await;
}

#[gpui_kit::test]
async fn the_function_around_stays_in_sight_and_words_are_found_again(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let body: String = (0..200).map(|ix| format!("    call(value, {ix});\n")).collect();
    let text = format!("fn long(value: u8) {{\n{body}}}\n");
    let old = repo.commit("a.rs", &text, "One");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &old).await;
    browse.wait_text(cx, &text).await;
    assert!(browse.act(cx, |window, _| window.try_find("browse-scopes").is_none()));
    let code = browse.act(cx, |_, cx| {
        browse::of_window(browse.0.window_id(), cx)
            .unwrap()
            .read(cx)
            .code()
            .clone()
    });
    // The small picture leads to the end
    browse.act(cx, |window, cx| {
        window.click_at("browse-map", point(px(20.), px(380.)), cx)
    });
    browse.wait_for(cx, "browse-scopes").await;
    browse.act(cx, |window, cx| window.click(("browse-scope", 0usize), cx));
    browse.wait_gone(cx, "browse-scopes").await;

    let at = text.find("value").unwrap();
    browse.act(cx, |window, cx| {
        code.update(cx, |code, cx| {
            code.focus(window, cx);
            code.put_cursor(at + 2, cx);
        });
    });
    browse
        .wait(cx, |_, cx| code.read(cx).same_words() == Some(201))
        .await;
    assert_eq!(browse.says(cx, "browse-words"), "Occurrences: 201");
}

#[gpui_kit::test]
async fn the_buttons_of_the_title_stay_whatever_the_message(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let words = "A subject that is much longer than any window is wide ".repeat(8);
    let old = repo.commit("a", "a\n", words.trim());
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &old).await;
    browse.wait_for(cx, "browse-about").await;
    for width in [880., 960., 1100., 1210., 1230., 1400., 1800.] {
        cx.simulate_window_resize(browse.0, gpui_kit::size(px(width), px(700.)));
        browse.act(cx, |window, _| {
            let mut left = window.find("browse-version").bounds().right();
            let about = window.find("browse-about").bounds();
            // The message is what gives way
            assert!(about.size.width > px(100.), "{width} {about:?}");
            for name in [
                "browse-about",
                "browse-in-history",
                "browse-compare-folder",
                "browse-archive",
            ] {
                let area = window.find(name).bounds();
                assert!(
                    area.left() >= left && area.right() <= px(width),
                    "{width} {name} {area:?}"
                );
                left = area.right();
            }
        });
    }
}

#[gpui_kit::test]
async fn begins_where_something_changed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let text = |line: usize, new: &str| -> String {
        (0..300)
            .map(|ix| {
                if ix == line {
                    format!("{new}\n")
                } else {
                    format!("line {ix}\n")
                }
            })
            .collect()
    };
    repo.commit("a.txt", &text(200, "old"), "One");
    let two = repo.commit("a.txt", &text(200, "new"), "Two");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &two).await;
    let view = browse.view(cx);
    // In the upper part, with some lines above it to tell what it belongs to
    browse
        .wait(cx, |_, cx| {
            let shown = view.read(cx).code().read(cx).visible_in(cx);
            shown.is_some_and(|lines| (190..=196).contains(&lines.start))
        })
        .await;
}

#[gpui_kit::test]
async fn the_same_version_has_one_window_and_another_can_be_chosen(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "first\n", "One");
    repo.git(&["branch", "early"]);
    let two = repo.commit("a", "second\n", "Two");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &two).await;
    browse.wait_text(cx, "second\n").await;
    ui.menu_on(cx, &two, "Browse files").await;
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);

    browse.click(cx, "browse-version");
    browse.wait_for(cx, "revision:early").await;
    browse.act(cx, |window, cx| window.input("early", cx));
    browse
        .wait(cx, |window, _| {
            window.find("revision:early").selected() == Some(true)
        })
        .await;
    browse.press(cx, "enter");
    browse.wait_text(cx, "first\n").await;
    assert_eq!(browse.says(cx, "browse-about"), "One");
    // Whatever Git understands can be typed
    browse.click(cx, "browse-version");
    browse.wait_for(cx, "revision:early").await;
    browse.act(cx, |window, cx| window.input("early~0", cx));
    browse.wait_for(cx, "revision:early~0").await;
    browse.press(cx, "escape");
    browse.wait_gone(cx, "revision:early~0").await;
    browse.press(cx, primary!("w"));
    ui.wait(cx, |_, cx| cx.windows().len() == 1).await;
}

#[gpui_kit::test]
async fn restoring_asks_before_unsaved_work_is_replaced(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let old = repo.commit("a", "old\n", "One");
    repo.commit("a", "new\n", "Two");
    repo.write("a", "mine\n");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &old).await;
    browse.wait_text(cx, "old\n").await;
    browse.click(cx, "browse-restore");
    browse.wait_for(cx, "ok").await;
    browse.click(cx, "cancel");
    browse.wait_gone(cx, "ok").await;
    assert_eq!(repo.read("a"), "mine\n");
    // The staged version can be replaced alone
    browse
        .menu_on(cx, "browse:a", "Restore to staged content only")
        .await;
    browse.wait(cx, |_, _| repo.git(&["show", ":a"]) == "old").await;
    assert_eq!(repo.read("a"), "mine\n");
    browse.click(cx, "browse-restore");
    browse.wait_for(cx, "ok").await;
    browse.click(cx, "ok");
    browse.wait(cx, |_, _| repo.read("a") == "old\n").await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait(cx, |_, _| repo.read("a") == "mine\n").await;
}

#[gpui_kit::test]
async fn a_file_is_exported_to_the_chosen_place(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let old = repo.commit("a", "old\n", "One");
    repo.commit("a", "new\n", "Two");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &old).await;
    browse.wait_text(cx, "old\n").await;
    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("copy");
    for chosen in [None, Some(target.clone())] {
        browse.click(cx, "browse-export");
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| chosen);
    }
    ui.wait(cx, |_, _| target.exists()).await;
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "old\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[gpui_kit::test]
async fn pages_open_where_the_repository_is(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let old = repo.commit("a", "old\n", "One");
    repo.commit("a", "new\n", "Two");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &old).await;
    browse.wait_text(cx, "old\n").await;
    browse.click(cx, "browse-history");
    ui.wait_for(cx, "file-page-title").await;
    browse.click(cx, "browse-in-history");
    ui.wait_gone(cx, "file-page-title").await;
    ui.wait_selected(cx, &old).await;
    // Without its tab there is nowhere to go, which is said and does no harm
    ui.press(cx, primary!("w"));
    ui.wait_gone(cx, "workspace").await;
    browse.click(cx, "browse-history");
    browse.wait_text(cx, "old\n").await;
}

#[gpui_kit::test]
async fn files_passed_on_the_way_are_not_blamed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    for ix in 0..6 {
        repo.write(&format!("f{ix}"), format!("text {ix}\n"));
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Files"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &head).await;
    browse.wait_text(cx, "text 0\n").await;
    let view = browse.view(cx);
    browse
        .wait(cx, |_, cx| view.read(cx).code().read(cx).blames == 1)
        .await;
    for ix in 1..6 {
        browse.click(cx, &format!("browse:f{ix}"));
        // Everything that is ready runs, but no time passes
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| view.read(cx).code().read(cx).text()),
            Some(format!("text {ix}\n").into())
        );
    }
    browse
        .wait(cx, |_, cx| view.read(cx).code().read(cx).blames > 1)
        .await;
    cx.run_until_parked();
    assert_eq!(cx.update(|cx| view.read(cx).code().read(cx).blames), 2);
}

/// Three commits in a clone that left out what `filter` says.
fn partial(filter: &str) -> (TestRepo, PathBuf, [String; 3]) {
    let origin = TestRepo::new();
    let ids = ["one\n", "one\ntwo\n", "one\ntwo\nthree\n"].map(|text| origin.commit("a", text, text.trim()));
    origin.git(&["branch", "early", &ids[0]]);
    let (plain, clone) = (origin.sibling("origin"), origin.sibling("clone"));
    origin.git(&["clone", "-q", "--bare", ".", &plain.to_string_lossy()]);
    let git = |args: &[&str]| Git::at(&plain).writes().args(args).run().unwrap();
    git(&["config", "uploadpack.allowFilter", "true"]);
    git(&[
        "clone",
        "-q",
        "--no-local",
        &format!("--filter={filter}"),
        &format!("file://{}", plain.display()),
        &clone.to_string_lossy(),
    ]);
    (origin, clone, ids)
}

#[gpui_kit::test]
async fn looking_at_a_file_downloads_nothing(cx: &mut TestAppContext) {
    let (_origin, clone, ids) = partial("blob:none");
    let ui = Ui::open(cx, vec![clone.clone()], |settings| settings.simple = false).await;
    ui.wait_for(cx, "workspace").await;
    let browse = ui.browse(cx, &ids[2]).await;
    browse.wait_text(cx, "one\ntwo\nthree\n").await;
    let missing = |id: &str| {
        let git = Git::at(&clone).env("GIT_NO_LAZY_FETCH", "1");
        let blob = format!("{id}:a");
        git.args(["cat-file", "-e", &blob]).run().is_err()
    };
    let view = browse.view(cx);
    browse
        .wait(cx, |_, cx| view.read(cx).code().read(cx).blames == 1)
        .await;
    cx.run_until_parked();
    assert!(missing(&ids[0]), "the blame has downloaded old versions");
}

#[gpui_kit::test]
async fn a_version_that_cannot_be_read_does_not_show_the_files_of_another(cx: &mut TestAppContext) {
    let (_origin, clone, ids) = partial("tree:0");
    let ui = Ui::open(cx, vec![clone], |settings| settings.simple = false).await;
    ui.wait_for(cx, "workspace").await;
    let browse = ui.browse(cx, &ids[2]).await;
    browse.wait_for(cx, "browse:a").await;
    browse.click(cx, "browse-version");
    browse.wait_for(cx, "revision:origin/early").await;
    browse.click(cx, "revision:origin/early");
    browse
        .wait(cx, |window, _| {
            window.try_find(("browse-error", 0usize)).is_some()
        })
        .await;
    browse.wait_gone(cx, "browse:a").await;
    browse.wait_gone(cx, "revision:origin/early").await;
    // Back to one that can
    browse.click(cx, "browse-version");
    browse.wait_for(cx, "revision:main").await;
    browse.click(cx, "revision:main");
    browse.wait_selected(cx, "browse:a").await;
    browse.wait_text(cx, "one\ntwo\nthree\n").await;
}

#[gpui_kit::test]
async fn the_filter_works_in_the_background_and_enter_waits_for_it(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    for path in ["a", "folder/wanted", "z"] {
        repo.write(path, format!("{path}\n"));
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Files"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &head).await;
    browse.wait_selected(cx, "browse:a").await;
    browse.act(cx, |window, cx| {
        window.click("browse-filter", cx);
        window.input("wanted", cx);
    });
    // The rows are those from before until the answer is there
    assert!(browse.act(cx, |window, _| window.try_find("browse:z").is_some()));
    browse.press(cx, "enter");
    browse.wait_selected(cx, "browse:folder/wanted").await;
    browse.wait_text(cx, "folder/wanted\n").await;
    browse.wait_gone(cx, "browse:z").await;
}

#[gpui_kit::test]
async fn marks_that_come_late_do_not_belong_to_the_next_file(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let text = |changed: usize, new: &str| -> String {
        let line = |ix: usize| if ix == changed { new } else { "line" }.to_owned();
        (0..300).map(|ix| format!("{} {ix}\n", line(ix))).collect()
    };
    let write = |new: &str| {
        repo.write("a.txt", text(50, new));
        repo.write("b.txt", text(200, new));
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", new]);
        repo.git(&["rev-parse", "HEAD"])
    };
    write("old");
    let head = write("new");
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &head).await;
    browse.wait_text(cx, &text(50, "new")).await;
    let view = browse.view(cx);
    let shown = |cx: &mut TestAppContext| cx.update(|cx| view.read(cx).code().read(cx).text());
    browse.click(cx, "browse:b.txt");
    browse.wait_text(cx, &text(200, "new")).await;
    // What comes first is up to the executor, so it is tried several times
    for _ in 0..8 {
        browse.click(cx, "browse:a.txt");
        // As soon as the text is there its marks are asked for, and the next file is chosen before they come
        while shown(cx).is_none() {
            assert!(cx.executor().tick(), "the text never came");
        }
        browse.click(cx, "browse:b.txt");
        while shown(cx).is_none() {
            assert!(browse.marks(cx).is_empty(), "marks of the file before");
            assert!(cx.executor().tick(), "the text never came");
        }
        browse
            .wait(cx, |_, cx| {
                let shown = view.read(cx).code().read(cx).visible_in(cx);
                shown.is_some_and(|lines| (190..=196).contains(&lines.start))
            })
            .await;
    }
    assert_eq!(browse.marks(cx).added.first(), Some(&(200..201)));
}

#[gpui_kit::test]
async fn the_commands_of_a_file_fit_into_the_smallest_window(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let head = repo.commit("a", "a\n", "One");
    let ui = Ui::repo(cx, &repo, false).await;
    // The list was made as wide as it gets, which leaves the least for the file
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.splits.insert("Browse:0".into(), 720.);
        });
    });
    let browse = ui.browse(cx, &head).await;
    browse.wait_for(cx, "browse-export").await;
    cx.simulate_window_resize(browse.0, gpui_kit::size(px(880.), px(560.)));
    for language in ["en", "zh-Hans", "zh-Hant", "ja"] {
        browse.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.language = Some(language.into()));
        });
        cx.run_until_parked();
        browse.act(cx, |window, _| {
            let code = window.find("browse-code").bounds();
            for name in [
                "browse-restore",
                "browse-history",
                "browse-lines",
                "browse-export",
                "browse-open",
            ] {
                let area = window.find(name).bounds();
                assert!(
                    area.right() <= code.right() && area.bottom() <= code.top(),
                    "{language} {name} {area:?} {code:?}"
                );
            }
        });
    }
}

#[gpui_kit::test]
async fn enter_waits_for_the_version_that_was_typed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let one = repo.commit("a", "first\n", "One");
    let two = repo.commit("a", "second\n", "Two");
    repo.git(&["branch", "aaa"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let browse = ui.browse(cx, &two).await;
    browse.wait_text(cx, "second\n").await;
    browse.click(cx, "browse-version");
    browse.wait_for(cx, "revision:aaa").await;
    // With nothing to go to, the question stays, however long looking for it took
    browse.act(cx, |window, cx| window.input("no such version", cx));
    browse.press(cx, "enter");
    browse.wait_gone(cx, "revision:aaa").await;
    let start = std::time::Instant::now();
    browse
        .wait(cx, |_, _| start.elapsed() > Duration::from_millis(500))
        .await;
    assert!(browse.act(cx, |window, _| window.try_find("dialog").is_some()));
    browse.press(cx, primary!("a"));
    browse.act(cx, |window, cx| window.input(&one, cx));
    browse.press(cx, "enter");
    browse.wait_text(cx, "first\n").await;
}
