//! Browsing the files of a commit and getting a single old file back.

use gpui_kit::test::TestQueryExt as _;

use super::{preview::label, *};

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

    async fn wait_first_line(&self, cx: &mut TestAppContext, text: &str) {
        self.wait(cx, |window, _| {
            let line = window.try_find(("content-line", 0usize));
            line.is_some_and(|line| line.label() == Some(text))
        })
        .await;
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

#[gpui_kit::test]
async fn every_file_of_a_commit_can_be_browsed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("src/deep/a.txt", "deep\n", "One");
    repo.commit("src/b.txt", "old b\n", "Two");
    let old = repo.commit("readme", "old readme\n", "Three");
    repo.commit("src/b.txt", "new b\n", "Four");
    let ui = Ui::repo(cx, &repo, false).await;
    let head = repo.git(&["rev-parse", "HEAD"]);
    ui.press(cx, primary!("2"));
    ui.menu_on(cx, &old, "Browse files").await;
    ui.wait_selected(cx, "browse:src").await;
    assert_eq!(
        ui.act(cx, |window, _| label(window, "file-page-title")),
        format!("Files in {}", &old[..8])
    );
    // With the keys into a folder and to a file the commit did not change
    ui.press(cx, "enter");
    ui.wait_selected(cx, "browse:src/deep").await;
    ui.press(cx, "j");
    ui.wait_first_line(cx, "old b").await;
    ui.click(cx, "browse-compare");
    ui.wait_for(cx, "diff-body").await;
    ui.click(cx, "browse-content");
    ui.press(cx, "left");
    ui.wait_selected(cx, "browse:src").await;
    ui.press(cx, "j");
    ui.wait_first_line(cx, "old readme").await;

    // The filter looks into all folders
    ui.click(cx, "browse-filter");
    ui.act(cx, |window, cx| window.input("A.TXT", cx));
    ui.wait_first_line(cx, "deep").await;
    ui.wait_gone(cx, "browse:readme").await;
    ui.press(cx, "escape");
    ui.wait_for(cx, "browse:readme").await;

    // Back to the list, with nothing checked out
    ui.click(cx, "close-file-page");
    ui.wait_for(cx, "history-list").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}

#[gpui_kit::test]
async fn restoring_asks_before_unsaved_work_is_replaced(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let old = repo.commit("a", "old\n", "One");
    repo.commit("a", "new\n", "Two");
    repo.write("a", "mine\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.menu_on(cx, &old, "Browse files").await;
    ui.wait_selected(cx, "browse:a").await;
    ui.click(cx, "browse-restore");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    assert_eq!(repo.read("a"), "mine\n");
    // The staged version can be replaced alone
    ui.menu_on(cx, "browse:a", "Restore to staged content only").await;
    ui.wait(cx, |_, _| repo.git(&["show", ":a"]) == "old").await;
    assert_eq!(repo.read("a"), "mine\n");
    ui.click(cx, "browse-restore");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| repo.read("a") == "old\n").await;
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
    ui.press(cx, primary!("2"));
    ui.menu_on(cx, &old, "Browse files").await;
    ui.wait_selected(cx, "browse:a").await;
    let folder = tempfile::tempdir().unwrap();
    let target = folder.path().join("copy");
    for chosen in [None, Some(target.clone())] {
        ui.click(cx, "browse-export");
        cx.run_until_parked();
        assert!(cx.did_prompt_for_new_path());
        cx.simulate_new_path_selection(|_| chosen);
    }
    ui.wait(cx, |_, _| target.exists()).await;
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "old\n");
    assert_eq!(repo.git(&["status", "--porcelain"]), "");
}
