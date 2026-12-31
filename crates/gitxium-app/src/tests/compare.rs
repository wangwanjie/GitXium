//! Comparing two places chosen from the menus.

use gpui_kit::test::TestQueryExt as _;

use super::{preview::label, *};
use crate::actions::{perform, registry};

impl Ui {
    /// Runs a menu entry of a row by its text.
    pub(super) async fn menu_on(&self, cx: &mut TestAppContext, row: &str, entry: &str) {
        self.wait_for(cx, row).await;
        let row = id(row.to_owned());
        self.act(cx, |window, cx| window.right_click(row, cx));
        self.choose_entry(cx, entry).await;
    }

    /// Runs an entry of the submenu for comparing with what was picked before.
    async fn compare_on(&self, cx: &mut TestAppContext, row: &str, entry: &str) {
        self.submenu_on(cx, row, "Compare with another version", entry)
            .await;
    }

    pub(super) async fn submenu_on(&self, cx: &mut TestAppContext, row: &str, menu: &str, entry: &str) {
        self.wait_for(cx, row).await;
        self.open_menu(cx, row);
        for label in [menu, entry] {
            self.wait(cx, |window, _| !window.find_all_by_label(label).is_empty())
                .await;
            self.act(cx, |window, cx| {
                // Entries of both menus have the same numbers, so the place decides
                let item = window.find_all_by_label(label).pop().unwrap().bounds().center();
                let origin = window.find("workspace").bounds().origin;
                window.click_at("workspace", item - origin, cx);
            });
        }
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
            // Something on the page behind may have the same name
            let menu = gpui_kit::ElementId::from("popup-menu");
            let mut found = window.find_all_by_label(&entry);
            found.retain(|item| item.path().contains(&menu));
            let item = found.pop();
            let item = item.unwrap_or_else(|| panic!("no menu entry {entry:?}"));
            let item = item.path().last().unwrap().clone();
            window.within("popup-menu").click(item, cx);
        });
    }

    /// Added and removed lines of the comparison's open file.
    async fn wait_lines(&self, cx: &mut TestAppContext, lines: &[&str]) {
        self.wait(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            workspace.read(cx).compared_lines(cx) == lines
        })
        .await;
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
    ui.compare_on(cx, "refs/heads/main", "Use as compare base").await;
    ui.wait(cx, |window, _| {
        label(window, "compare-bar") == "Compare base: main"
    })
    .await;
    ui.compare_on(cx, "refs/heads/topic", "Compare with base main")
        .await;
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
    ui.toggle_preview(cx);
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
    ui.compare_on(cx, "refs/heads/main", "Use as compare base").await;
    ui.compare_on(cx, "refs/heads/alone", "Compare with base main")
        .await;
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
    ui.compare_on(cx, "refs/heads/topic", "Compare with base main")
        .await;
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

/// Two hunks of one file, of which only the first is staged, next to other work.
fn half_staged() -> TestRepo {
    let repo = TestRepo::new();
    let lines = |first: &str, last: &str| format!("{first}\n{}{last}\n", "same\n".repeat(20));
    repo.commit("file.txt", &lines("a", "z"), "Base");
    repo.commit("other.txt", "other\n", "Other");
    repo.write("file.txt", lines("A", "z"));
    repo.git(&["add", "file.txt"]);
    repo.write("file.txt", lines("A", "Z"));
    repo.write("other.txt", "other changed\n");
    repo.write("new.txt", "new\n");
    repo
}

#[gpui_kit::test]
async fn the_next_commit_is_reviewed_apart_from_the_rest(cx: &mut TestAppContext) {
    let repo = half_staged();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:file.txt").await;
    ui.click(cx, "review-staged");
    ui.wait_files(cx, &[("file.txt", true), ("other.txt", false)])
        .await;
    ui.wait_lines(cx, &["a", "A"]).await;

    ui.act(cx, |window, cx| {
        perform(&registry::REVIEW_REST, None, window, cx);
    });
    ui.wait_files(cx, &[("file.txt", true), ("other.txt", true)])
        .await;
    ui.wait_lines(cx, &["z", "Z"]).await;

    ui.press(cx, "escape");
    ui.press(cx, "escape");
    ui.wait_for(cx, "commit").await;
    ui.type_message(cx, "First hunk");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "First hunk").await;
    let shown = repo.git(&["show", "--format=", "-U0", "HEAD"]);
    assert!(shown.contains("+A") && !shown.contains("+Z"), "{shown}");
    let rest = repo.git(&["diff", "-U0"]);
    assert!(rest.contains("+Z") && !rest.contains("+A"), "{rest}");
    assert_eq!(repo.read("other.txt"), "other changed\n");
    assert_eq!(
        repo.git(&["status", "--porcelain"]),
        " M file.txt\n M other.txt\n?? new.txt"
    );
    // Nothing is left to review
    ui.wait_gone(cx, "staged:file.txt").await;
    ui.act(cx, |window, _| {
        assert_eq!(window.find("review-staged").disabled(), Some(true));
    });
}

#[gpui_kit::test]
async fn the_first_commit_can_be_reviewed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.write("one", "1\n");
    repo.git(&["add", "one"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:one").await;
    ui.click(cx, "review-staged");
    ui.wait_files(cx, &[("one", true)]).await;
    ui.wait_lines(cx, &["1"]).await;
}
