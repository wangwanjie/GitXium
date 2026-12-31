//! Structured search, going back and forward, and following lines and files into the past.

use super::{preview::label, *};
use crate::state::history_layout::DetailPlace;

impl Ui {
    /// Fills in the filter form. `fields` are positions in the form.
    async fn filter(&self, cx: &mut TestAppContext, fields: &[(usize, &str)]) {
        self.open_filter(cx).await;
        self.fill(cx, fields);
        self.click(cx, "prompt-submit");
    }

    async fn open_filter(&self, cx: &mut TestAppContext) {
        self.wait_for(cx, "filter").await;
        self.choose_in(cx, "filter", "Filter…").await;
        self.wait_for(cx, "prompt-submit").await;
    }

    pub(super) fn fill(&self, cx: &mut TestAppContext, fields: &[(usize, &str)]) {
        for (field, text) in fields {
            self.act(cx, |window, cx| {
                window.click(("prompt-field", *field), cx);
                window.press(primary!("a"), cx);
                window.press("backspace", cx);
                if !text.is_empty() {
                    window.input(text, cx);
                }
            });
        }
    }

    async fn status(&self, cx: &mut TestAppContext, text: &str) {
        self.wait(cx, |window, _| {
            window.try_find("search-status").is_some() && label(window, "search-status") == text
        })
        .await;
    }

    async fn wait_rows(&self, cx: &mut TestAppContext, shown: &[&String], hidden: &[&String]) {
        for (rows, listed) in [(shown, true), (hidden, false)] {
            for row in rows {
                let row = id((*row).clone());
                self.wait(cx, |window, _| window.try_find(row.clone()).is_some() == listed)
                    .await;
            }
        }
    }
}

fn authored(repo: &TestRepo, path: &str, text: &str, message: &str, author: &str) -> String {
    repo.write(path, text);
    repo.git(&["add", "-A"]);
    let author = format!("--author={author} <{}@example.com>", author.to_lowercase());
    repo.git(&["commit", "-q", "-m", message, &author]);
    repo.git(&["rev-parse", "HEAD"])
}

#[gpui_kit::test]
async fn conditions_are_combined_kept_and_explained(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let one = authored(&repo, "a", "1\n", "Start", "Ada");
    let two = authored(&repo, "b", "secret\n", "Second", "Bob");
    let three = authored(&repo, "a", "2\n", "Third", "Ada");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_rows(cx, &[&one, &two, &three], &[]).await;

    ui.filter(cx, &[(0, "ada")]).await;
    ui.wait_rows(cx, &[&one, &three], &[&two]).await;
    ui.status(cx, "Found: 2").await;
    assert_eq!(
        ui.act(cx, |window, _| label(window, "filter-summary")),
        "Author: ada"
    );
    // Words narrow it further
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("start", cx));
    ui.status(cx, "Found: 1").await;
    ui.press(cx, "escape");
    ui.status(cx, "Found: 2").await;
    // New commits are searched as well
    let four = authored(&repo, "c", "4\n", "Fourth", "Ada");
    let five = authored(&repo, "c", "5\n", "Fifth", "Bob");
    ui.press(cx, primary!("r"));
    ui.wait_rows(cx, &[&one, &three, &four], &[&two, &five]).await;

    // Impossible conditions are explained, with everything typed still there
    ui.open_filter(cx).await;
    ui.fill(cx, &[(1, "someday")]);
    ui.click(cx, "prompt-submit");
    ui.wait_for(cx, "prompt-submit").await;
    ui.fill(cx, &[(1, "")]);
    ui.fill(cx, &[(4, "secret")]);
    ui.click(cx, "prompt-submit");
    ui.status(cx, "Found: 0").await;
    ui.click(cx, "filter-clear");
    ui.wait_rows(cx, &[&one, &two, &three, &four, &five], &[]).await;
    ui.filter(cx, &[(4, "secret")]).await;
    ui.wait_rows(cx, &[&two], &[&one, &three]).await;

    // Kept for later, except searched contents
    ui.act(cx, |_, cx| {
        let known = crate::state::filter::filters(repo.repo.root(), cx);
        assert_eq!(known.recent.len(), 1);
        assert_eq!(known.recent[0].author, "ada");
    });
    ui.choose_in(cx, "filter", "Save filter").await;
    ui.wait_for(cx, "prompt-submit").await;
    ui.fill(cx, &[(0, "Leaks")]);
    ui.click(cx, "prompt-submit");
    ui.click(cx, "filter-clear");
    ui.choose_in(cx, "filter", "Author: ada").await;
    ui.status(cx, "Found: 3").await;
    ui.choose_in(cx, "filter", "Leaks").await;
    ui.status(cx, "Found: 1").await;
}

#[gpui_kit::test]
async fn stopped_failed_and_empty_searches_differ(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.filter(cx, &[(3, "gone")]).await;
    ui.status(cx, "Search failed. Found before that: 0").await;
    ui.wait_for(cx, "search-error").await;

    // The branch appears, and trying again finds its commits
    repo.git(&["branch", "gone"]);
    ui.click(cx, "search-again");
    ui.status(cx, "Found: 2").await;

    ui.filter(cx, &[(3, ""), (0, "nobody")]).await;
    ui.status(cx, "Found: 0").await;
    assert!(ui.act(cx, |window, _| window.try_find("search-again").is_none()));

    ui.open_filter(cx).await;
    ui.fill(cx, &[(0, "test")]);
    ui.click(cx, "prompt-submit");
    // Before any answer had a chance to arrive
    ui.click(cx, "search-stop");
    ui.wait(cx, |window, _| {
        label(window, "search-status").starts_with("Stopped.")
    })
    .await;
    // It does not start by itself when something is committed
    repo.commit("more", "more\n", "More");
    ui.press(cx, primary!("r"));
    cx.run_until_parked();
    assert!(ui.act(cx, |window, _| {
        label(window, "search-status").starts_with("Stopped.")
    }));
}

#[gpui_kit::test]
async fn going_back_restores_filter_selection_and_viewport(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("other", "other\n", "Other");
    let ids: Vec<String> = (0..80)
        .map(|n| repo.commit("file", &format!("{n}\n"), &format!("Change {n}")))
        .collect();
    let ui = Ui::repo(cx, &repo, false).await;
    // The diff takes the place of the list
    ui.place_detail(cx, DetailPlace::Hidden);
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &ids[79]).await;
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("change", cx));
    ui.status(cx, "Found: 80").await;
    ui.click(cx, &ids[79].clone());
    for _ in 0..50 {
        ui.press(cx, "down");
    }
    let row = id(ids[29].clone());
    ui.wait(cx, |window, _| window.try_find(row.clone()).is_some())
        .await;
    let top = |window: &Window| window.find(row.clone()).bounds().origin.y;
    let before = ui.act(cx, |window, _| top(window));

    // The first file, then blame, then the commit of a line
    ui.press(cx, "enter");
    ui.wait_for(cx, "close-diff").await;
    ui.press(cx, primary!("1"));
    ui.wait_gone(cx, "history-view").await;
    ui.click(cx, "go-back");
    ui.wait_for(cx, "close-diff").await;
    ui.click(cx, "go-back");
    ui.wait_gone(cx, "close-diff").await;
    ui.status(cx, "Found: 80").await;
    assert_eq!(ui.act(cx, |window, _| top(window)), before);

    // Another commit is shown without the search, which returns with the way back
    ui.place_detail(cx, DetailPlace::Right);
    ui.wait(cx, |window, _| window.try_find(("parent", 0usize)).is_some())
        .await;
    ui.act(cx, |window, cx| {
        window.click(("parent", 0usize), cx);
    });
    ui.wait_for(cx, &ids[28]).await;
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "journal-view").await;
    let (back, forward) = match cfg!(target_os = "macos") {
        true => ("cmd-[", "cmd-]"),
        false => ("alt-left", "alt-right"),
    };
    ui.press(cx, back);
    ui.wait_for(cx, "history-view").await;
    ui.press(cx, back);
    ui.wait(cx, |window, _| top(window) == before).await;
    ui.status(cx, "Found: 80").await;
    ui.press(cx, forward);
    ui.press(cx, forward);
    ui.wait_for(cx, "journal-view").await;
}

#[gpui_kit::test]
async fn lines_and_files_are_followed_across_renames(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let tail = "shared\n".repeat(9);
    let one = repo.commit("old", &format!("one\n{tail}"), "One");
    repo.git(&["mv", "old", "new"]);
    let two = repo.commit("new", &format!("two\n{tail}"), "Two");
    repo.write("new", format!("three\n{tail}"));
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:new").await;
    ui.click(cx, "unstaged:new");
    ui.wait_for(cx, "diff-more").await;
    ui.choose_in(cx, "diff-more", "Blame").await;
    let line = |number: usize| ("blame-before", number);
    ui.wait(cx, |window, _| window.try_find(line(1)).is_some()).await;
    // Uncommitted, then "Two", then the file it was before
    for title in [&two, &one] {
        ui.act(cx, |window, cx| window.click(line(1), cx));
        let title = title[..8].to_owned();
        ui.wait(cx, |window, _| label(window, "file-page-title").contains(&title))
            .await;
        ui.wait(cx, |window, _| window.try_find(line(1)).is_some()).await;
    }
    assert!(ui.act(cx, |window, _| label(window, "file-page-title").contains("old")));
    // Nothing came before the first version
    ui.act(cx, |window, cx| window.click(line(1), cx));
    cx.run_until_parked();
    ui.press(cx, "escape");
    ui.wait(cx, |window, _| {
        label(window, "file-page-title").contains(&two[..8])
    })
    .await;
    ui.press(cx, "escape");
    ui.press(cx, "escape");
    ui.wait_gone(cx, "blame").await;

    ui.choose_in(cx, "diff-more", "File history").await;
    ui.wait_rows(cx, &[&one, &two], &[]).await;
    ui.click(cx, "follow-renames");
    ui.wait_rows(cx, &[&two], &[&one]).await;
}

#[gpui_kit::test]
async fn blame_of_the_file_on_disk_follows_it(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("note", "one\nsame\n", "One");
    repo.write("note", "new\none\nsame\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:note").await;
    ui.click(cx, "unstaged:note");
    ui.wait_for(cx, "diff-more").await;
    ui.choose_in(cx, "diff-more", "Blame").await;
    let line = |number: usize| ("blame-before", number);
    ui.wait(cx, |window, _| window.try_find(line(2)).is_some()).await;
    repo.write("note", "one\nsame\nnew\n");
    ui.press(cx, primary!("r"));
    ui.wait(cx, |window, _| window.try_find(line(3)).is_some()).await;
}
