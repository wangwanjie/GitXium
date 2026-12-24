//! Quick preview: what it shows, how it is left, and that late results never appear in it.

use std::io::Cursor;

use gitxium_core::runner::Git;

use super::*;

pub(super) fn label(window: &Window, name: &str) -> String {
    let found = window.try_find(id(name.to_owned()));
    found
        .and_then(|found| found.label().map(str::to_owned))
        .unwrap_or_default()
}

fn line(window: &Window, ix: usize) -> Option<String> {
    window.try_find(("content-line", ix))?.label().map(str::to_owned)
}

impl Ui {
    /// The command has no key of its own yet.
    pub(super) fn toggle_preview(&self, cx: &mut TestAppContext) {
        self.act(cx, |window, cx| {
            window.dispatch_action(Box::new(crate::actions::QuickPreview), cx);
        });
    }

    async fn wait_title(&self, cx: &mut TestAppContext, title: &str) {
        self.wait(cx, |window, _| label(window, "preview-title") == title)
            .await;
    }

    async fn wait_line(&self, cx: &mut TestAppContext, ix: usize, text: &str) {
        self.wait(cx, |window, _| line(window, ix).as_deref() == Some(text))
            .await;
    }

    fn selected(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.find(name).selected() == Some(true))
    }
}

#[gpui_kit::test]
async fn files_are_previewed_without_moving_the_list(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["rm", "-q", "--cached", "two.txt"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.toggle_preview(cx);
    ui.wait_title(cx, "one.txt · working folder · 2/4").await;
    ui.wait_line(cx, 1, "2 changed").await;

    // The other side of the change is one click away
    ui.click(cx, "preview-diff");
    ui.wait_for(cx, "diff-body").await;
    ui.click(cx, "preview-content");
    ui.wait_line(cx, 1, "2 changed").await;

    // Up to the staged deletion, which shows the version of HEAD
    ui.press(cx, "up");
    let head = repo.git(&["rev-parse", "HEAD"]);
    ui.wait_title(cx, &format!("two.txt · {} · 1/4", &head[..8]))
        .await;
    ui.wait_for(cx, "content-deleted").await;
    ui.press(cx, "up");
    ui.wait_title(cx, &format!("two.txt · {} · 1/4", &head[..8]))
        .await;
    assert!(ui.selected(cx, "unstaged:one.txt"));

    // The list has the keyboard again and goes on where it was
    ui.press(cx, "escape");
    ui.wait_gone(cx, "quick-preview").await;
    ui.press(cx, "j");
    assert!(ui.selected(cx, "unstaged:new.txt"));
    ui.toggle_preview(cx);
    ui.wait_line(cx, 0, "new").await;
    ui.press(cx, "space");
    ui.wait_gone(cx, "quick-preview").await;
    // Space closed the preview and did not stage anything
    assert_eq!(repo.git(&["status", "--porcelain", "new.txt"]), "?? new.txt");
}

#[gpui_kit::test]
async fn thirty_quick_switches_never_show_another_file(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("base", "base\n", "Base");
    for ix in 0..40 {
        repo.write(&format!("f{ix:02}.txt"), format!("content of f{ix:02}.txt\n"));
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:f00.txt").await;
    ui.click(cx, "unstaged:f00.txt");
    ui.toggle_preview(cx);
    let check = |window: &Window| {
        let title = label(window, "preview-title");
        let path = title.split(' ').next().unwrap_or_default().to_owned();
        if let Some(line) = line(window, 0) {
            assert_eq!(line, format!("content of {path}"));
        }
        path
    };
    for ix in 1..=30 {
        ui.press(cx, "down");
        if ix % 3 == 0 {
            // Lets some of the reads finish while the next ones start
            cx.run_until_parked();
        }
        assert_eq!(ui.act(cx, |window, _| check(window)), format!("f{ix:02}.txt"));
    }
    ui.wait(cx, |window, _| {
        check(window);
        line(window, 0).as_deref() == Some("content of f30.txt")
    })
    .await;
}

#[gpui_kit::test]
async fn a_preview_stays_with_its_repository(cx: &mut TestAppContext) {
    let (first, second) = (changed_repo(), TestRepo::new());
    second.commit("other", "other\n", "Other");
    second.write("other", "other changed\n");
    let paths = vec![second.path().to_owned(), first.path().to_owned()];
    let ui = Ui::open(cx, paths, |settings| settings.simple = false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.toggle_preview(cx);
    // Without waiting for the content
    ui.press(cx, "ctrl-tab");
    ui.wait_for(cx, "unstaged:other").await;
    cx.run_until_parked();
    assert!(ui.act(cx, |window, _| window.try_find("quick-preview").is_none()));
    ui.press(cx, "ctrl-tab");
    ui.wait_line(cx, 1, "2 changed").await;
    // Closed before a read has finished: nothing comes back
    ui.press(cx, "down");
    ui.press(cx, "escape");
    cx.run_until_parked();
    assert!(ui.act(cx, |window, _| window.try_find("quick-preview").is_none()));
    // A page change closes it as well
    ui.toggle_preview(cx);
    ui.wait_for(cx, "quick-preview").await;
    ui.press(cx, primary!("2"));
    ui.wait_gone(cx, "quick-preview").await;
    ui.toggle_preview(cx);
    ui.wait_for(cx, "preview-commit").await;
}

#[gpui_kit::test]
async fn the_letter_stays_a_letter_in_the_search_field(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let pick = repo.commit("a", "1\n", "pppp");
    let other = repo.commit("a", "2\n", "Other");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &other).await;
    ui.press(cx, primary!("f"));
    ui.press(cx, "p");
    ui.wait_gone(cx, &other).await;
    ui.wait_for(cx, &pick).await;
    assert!(ui.act(cx, |window, _| window.try_find("quick-preview").is_none()));
}

#[gpui_kit::test]
async fn commits_merges_and_stashes_are_previewed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a\n", "Base");
    repo.git(&["checkout", "-q", "-b", "other"]);
    repo.commit("theirs.txt", "theirs\n", "Theirs");
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("ours.txt", "ours\n", "Ours");
    repo.git(&["merge", "-q", "--no-edit", "-m", "Merge other", "other"]);
    let merge = repo.git(&["rev-parse", "HEAD"]);
    repo.write("a.txt", "a stashed\n");
    repo.write("untracked.txt", "untracked\n");
    repo.git(&["stash", "push", "-q", "-u", "-m", "Work"]);
    let stash = repo.git(&["rev-parse", "stash@{0}"]);

    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &merge).await;
    ui.click(cx, &merge);
    ui.toggle_preview(cx);
    ui.wait_title(cx, &format!("Merge other · {} · 1/4", &merge[..8]))
        .await;
    ui.wait_for(cx, "preview-commit").await;
    ui.press(cx, "enter");
    ui.wait_title(cx, &format!("theirs.txt · {} · 1/1", &merge[..8]))
        .await;
    ui.wait_line(cx, 0, "theirs").await;
    ui.press(cx, "backspace");
    ui.wait_for(cx, "preview-commit").await;
    // Compared with the other parent, the merge brought in the other file
    ui.click(cx, "preview-parent");
    ui.wait(cx, |window, _| {
        label(window, "preview-title").starts_with("Merge other")
    })
    .await;
    ui.press(cx, "enter");
    ui.wait_title(cx, &format!("ours.txt · {} · 1/1", &merge[..8]))
        .await;
    ui.press(cx, "left");
    ui.press(cx, "down");
    ui.wait(cx, |window, _| label(window, "preview-title").ends_with("2/4"))
        .await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "quick-preview").await;
    assert!(ui.selected(cx, &merge));

    // From the menu, which has to give the keyboard to the preview
    let row = id(format!("stash:{stash}"));
    ui.wait_for(cx, &format!("stash:{stash}")).await;
    ui.act(cx, |window, cx| window.right_click(row, cx));
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait_for(cx, "preview-commit").await;
    ui.press(cx, "enter");
    ui.wait_title(cx, &format!("a.txt · {} · 1/2", &stash[..8])).await;
    ui.wait_line(cx, 0, "a stashed").await;
    ui.press(cx, "down");
    ui.wait_line(cx, 0, "untracked").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "quick-preview").await;
}

fn png(color: u8) -> Vec<u8> {
    let mut data = Vec::new();
    image::RgbaImage::from_pixel(5, 4, image::Rgba([color, 0, 0, 100]))
        .write_to(&mut Cursor::new(&mut data), image::ImageFormat::Png)
        .unwrap();
    data
}

#[gpui_kit::test]
async fn images_large_files_and_markup_are_shown_safely(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    std::fs::write(repo.path().join("logo.png"), png(1)).unwrap();
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-q", "-m", "Logo"]);
    std::fs::write(repo.path().join("logo.png"), png(200)).unwrap();
    repo.write("big.txt", "0123456789abcde\n".repeat(200_000));
    repo.write("page.html", "<script>alert(1)</script>\n");
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:logo.png").await;
    ui.click(cx, "change:big.txt");
    ui.toggle_preview(cx);
    ui.wait_for(cx, "content-truncated").await;
    let notice = ui.act(cx, |window, _| label(window, "content-truncated"));
    assert_eq!(notice, "Showing the first 1.0 MB of 3.1 MB");
    ui.click(cx, "content-more");
    ui.wait_gone(cx, "content-truncated").await;
    ui.wait(cx, |window, _| {
        label(window, "content-facts").contains("200000 lines")
    })
    .await;
    ui.press(cx, "down");
    ui.wait_title(cx, "logo.png · working folder · 2/3").await;
    ui.wait_for(cx, "content-image").await;
    assert!(ui.act(cx, |window, _| {
        label(window, "content-facts").ends_with("5 × 4 pixels")
    }));
    // Both versions side by side
    ui.click(cx, "preview-diff");
    ui.wait(cx, |window, _| window.find_all("content-image").len() == 2)
        .await;
    ui.press(cx, "down");
    ui.click(cx, "preview-content");
    ui.wait_line(cx, 0, "<script>alert(1)</script>").await;
    // An editor saves the file while it is open here
    repo.write("page.html", "saved again\n");
    ui.press(cx, primary!("r"));
    ui.wait_line(cx, 0, "saved again").await;
}

#[gpui_kit::test]
async fn a_partial_clone_is_previewed_without_downloading(cx: &mut TestAppContext) {
    let origin = TestRepo::new();
    let first = origin.commit("a", "one\n", "One");
    let second = origin.commit("a", "two\n", "Two");
    let (plain, clone) = (origin.sibling("origin"), origin.sibling("clone"));
    origin.git(&["clone", "-q", "--bare", ".", &plain.to_string_lossy()]);
    let git = |args: &[&str]| Git::at(&plain).writes().args(args).run().unwrap();
    git(&["config", "uploadpack.allowFilter", "true"]);
    git(&[
        "clone",
        "-q",
        "--no-local",
        "--filter=blob:none",
        &format!("file://{}", plain.display()),
        &clone.to_string_lossy(),
    ]);
    let objects = || {
        Git::at(&clone)
            .args(["count-objects", "-v"])
            .run()
            .unwrap()
            .text()
    };
    let before = objects();
    let ui = Ui::open(cx, vec![clone.clone()], |settings| settings.simple = true).await;
    ui.wait_for(cx, "workspace").await;
    let state = ui.act(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).state.clone()
    });
    ui.act(cx, |_, cx| {
        crate::commands::preview_commit(&state, second.clone(), cx);
    });
    ui.wait_for(cx, "preview-commit").await;
    ui.press(cx, "enter");
    ui.wait_line(cx, 0, "two").await;
    ui.act(cx, |_, cx| {
        crate::commands::preview_commit(&state, first.clone(), cx);
    });
    ui.wait(cx, |window, _| label(window, "preview-title").starts_with("One"))
        .await;
    ui.press(cx, "enter");
    ui.wait_for(cx, "content-missing").await;
    ui.click(cx, "preview-diff");
    ui.wait_for(cx, "content-missing").await;
    assert_eq!(objects(), before, "something was downloaded");
}
