//! Comparing two places chosen from the menus.

use gpui_kit::test::TestQueryExt as _;

use super::{preview::label, *};

impl Ui {
    /// Runs a menu entry of a row by its text.
    pub(super) async fn menu_on(&self, cx: &mut TestAppContext, row: &str, entry: &str) {
        self.wait_for(cx, row).await;
        let row = id(row.to_owned());
        self.act(cx, |window, cx| window.right_click(row, cx));
        self.choose_entry(cx, entry).await;
    }

    /// Runs an entry of the menu behind a button.
    pub(super) async fn choose_in(&self, cx: &mut TestAppContext, button: &str, entry: &str) {
        self.click(cx, button);
        self.choose_entry(cx, entry).await;
    }

    pub(super) async fn choose_entry(&self, cx: &mut TestAppContext, entry: &str) {
        self.wait_for(cx, "popup-menu").await;
        let entry = entry.to_owned();
        self.act(cx, |window, cx| {
            let item = window.find_all_by_label(&entry).pop();
            let item = item.unwrap_or_else(|| panic!("no menu entry {entry:?}"));
            let item = item.path().last().unwrap().clone();
            window.within("popup-menu").click(item, cx);
        });
    }

    async fn wait_files(&self, cx: &mut TestAppContext, files: &[(&str, bool)]) {
        for (name, listed) in files {
            let name = id(format!("compared:{name}"));
            self.wait(cx, |window, _| window.try_find(name.clone()).is_some() == *listed)
                .await;
        }
    }
}

/// Both branches have a commit of their own.
fn diverged() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("base", "base\n", "Base");
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.commit("theirs", "theirs\n", "Theirs");
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("ours", "ours\n", "Ours");
    repo
}

#[gpui_kit::test]
async fn two_branches_are_compared_both_ways(cx: &mut TestAppContext) {
    let repo = diverged();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.menu_on(cx, "refs/heads/main", "Use as compare base").await;
    ui.wait(cx, |window, _| {
        label(window, "compare-bar") == "Compare base: main"
    })
    .await;
    ui.menu_on(cx, "refs/heads/topic", "Compare with base main").await;
    ui.wait_for(cx, "compare-view").await;
    ui.wait_files(cx, &[("ours", true), ("theirs", true)]).await;
    let (main, topic) = (
        repo.git(&["rev-parse", "main"]),
        repo.git(&["rev-parse", "topic"]),
    );
    // Names with the commits they stand for
    let ends = |window: &Window| (label(window, "compare-from"), label(window, "compare-to"));
    let (from, to) = (format!("main {}", &main[..8]), format!("topic {}", &topic[..8]));
    ui.wait(cx, |window, _| ends(window) == (from.clone(), to.clone()))
        .await;
    ui.wait(cx, |window, _| {
        label(window, "compare-notes").contains("Commits only in main: 1. Only in topic: 1.")
    })
    .await;

    // Only what the second branch did
    ui.click(cx, "compare-since");
    ui.wait_files(cx, &[("ours", false), ("theirs", true)]).await;
    ui.click(cx, "compare-swap");
    ui.wait_files(cx, &[("ours", true), ("theirs", false)]).await;
    ui.wait(cx, |window, _| ends(window) == (to.clone(), from.clone()))
        .await;
    ui.click(cx, "compare-contents");
    ui.wait_files(cx, &[("ours", true), ("theirs", true)]).await;

    // Files are walked through with the keyboard and previewed from here
    ui.press(cx, "j");
    ui.press(cx, "p");
    ui.wait(cx, |window, _| label(window, "preview-title").ends_with("2/2"))
        .await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "quick-preview").await;

    ui.click(cx, "compare-filter");
    ui.act(cx, |window, cx| window.input("OUR", cx));
    ui.wait_files(cx, &[("ours", true), ("theirs", false)]).await;

    // A branch that moves meanwhile is followed, and its new commit shown
    repo.git(&["update-ref", "refs/heads/main", &topic]);
    ui.wait(cx, |window, _| {
        label(window, "compare-to") == format!("main {}", &topic[..8])
    })
    .await;

    ui.click(cx, "compare-clear");
    ui.wait_gone(cx, "compare-view").await;
    assert!(ui.act(cx, |window, _| window.try_find("compare-bar").is_none()));
}

#[gpui_kit::test]
async fn unrelated_histories_ask_instead_of_guessing(cx: &mut TestAppContext) {
    let repo = diverged();
    repo.git(&["checkout", "-q", "--orphan", "alone"]);
    repo.commit("alone", "alone\n", "Alone");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.menu_on(cx, "refs/heads/main", "Use as compare base").await;
    ui.menu_on(cx, "refs/heads/alone", "Compare with base main").await;
    ui.wait_for(cx, "compare-view").await;
    ui.click(cx, "compare-since");
    ui.wait_for(cx, "compare-no-base").await;

    // Merged into each other, both tips are ancestors to choose from
    let (a, b) = (
        repo.git(&["rev-parse", "main"]),
        repo.git(&["rev-parse", "topic"]),
    );
    for (branch, other) in [("main", &b), ("topic", &a)] {
        repo.git(&["checkout", "-q", "-f", branch]);
        repo.git(&["merge", "-q", "--no-edit", other]);
    }
    repo.commit("later", "later\n", "Later");
    ui.press(cx, primary!("r"));
    ui.press(cx, "escape");
    ui.wait_gone(cx, "compare-view").await;
    ui.menu_on(cx, "refs/heads/topic", "Compare with base main").await;
    ui.wait_for(cx, "compare-view").await;
    ui.click(cx, "compare-since");
    ui.wait_for(cx, "compare-bases").await;
    ui.act(cx, |window, cx| window.click(("compare-base", 0usize), cx));
    ui.wait_files(cx, &[("later", true)]).await;
}

#[gpui_kit::test]
async fn a_commit_is_compared_with_uncommitted_work(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let first = repo.git(&["rev-parse", "HEAD~"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.menu_on(cx, &first, "Compare with working folder").await;
    ui.wait_files(cx, &[("one.txt", true), ("two.txt", true), ("new.txt", false)])
        .await;
    ui.wait(cx, |window, _| {
        label(window, "compare-notes").contains("left out: 1.")
    })
    .await;
    // Saved again while the page is open
    repo.write("one.txt", "1\n2\n3\n");
    ui.press(cx, primary!("r"));
    ui.wait_files(cx, &[("one.txt", false), ("two.txt", true)]).await;
    ui.press(cx, "escape");
    ui.wait_for(cx, &first).await;
}
