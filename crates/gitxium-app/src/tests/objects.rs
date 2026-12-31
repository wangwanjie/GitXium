//! Menus of single objects: what they are about, what they offer, and what a right click leaves alone.

use gpui_kit::{MouseButton, component::WindowExt as _, test::ClickOptions};

use super::{keys::staged, *};

impl Ui {
    fn has_menu(&self, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, _| window.try_find("popup-menu").is_some())
    }

    pub(super) async fn close_menu(&self, cx: &mut TestAppContext) {
        self.press(cx, "escape");
        self.wait_gone(cx, "popup-menu").await;
    }

    /// Right click at a distance from the corner of an element.
    pub(super) fn right_click_at(&self, cx: &mut TestAppContext, name: &str, x: f32, y: f32) {
        let name = id(name.to_owned());
        self.act(cx, |window, cx| {
            let options = ClickOptions::new()
                .with_button(MouseButton::Right)
                .with_offset(point(px(x), px(y)));
            window.click_with_options(name, options, cx);
        });
    }

    /// Right click on the first changed line, wherever the font puts it.
    async fn menu_of_a_changed_line(&self, cx: &mut TestAppContext) {
        for step in 1..30u8 {
            self.right_click_at(cx, "diff-lines", 200., f32::from(step) * 8.);
            if self.menu_entry(cx, "Stage").1 {
                return;
            }
            self.close_menu(cx).await;
        }
        panic!("no changed line found");
    }

    fn ticked(&self, cx: &mut TestAppContext, path: &str) -> bool {
        let row = id(format!("change:{path}"));
        self.act(cx, |window, _| {
            window.within(row).find("include").checked() == Some(true)
        })
    }
}

#[gpui_kit::test]
async fn a_menu_is_about_the_selection_or_the_row_outside_it(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    let rows = ["unstaged:one.txt", "unstaged:two.txt", "unstaged:new.txt"];
    // Without a mouse: a range, its menu, and back to the list
    ui.click(cx, rows[0]);
    ui.press(cx, "shift-down");
    assert_eq!(ui.selected(cx, &rows), rows[..2]);
    ui.press(cx, "shift-f10");
    assert!(ui.menu_entry(cx, "Stage (2)").1);
    let (label, enabled) = ui.menu_entry(cx, "Open in default");
    assert!(!enabled, "{label}");
    ui.close_menu(cx).await;
    assert_eq!(ui.selected(cx, &rows), rows[..2]);
    assert!(ui.is_focused(cx, "changes-list"));

    ui.open_menu(cx, rows[1]);
    assert_eq!(ui.selected(cx, &rows), rows[..2]);
    ui.close_menu(cx).await;
    ui.open_menu(cx, rows[2]);
    assert_eq!(ui.selected(cx, &rows), rows[2..]);
    // Git has not recorded the file, so there is no history to show
    assert!(!ui.menu_entry(cx, "File history").1);
    ui.close_menu(cx).await;

    // Below the rows there is no object, and the previous one is not used instead
    ui.right_click_at(cx, "changes-list", 40., 300.);
    assert!(!ui.has_menu(cx));

    ui.press(cx, "shift-up");
    ui.press(cx, "s");
    ui.wait_for(cx, "staged:two.txt").await;
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "new.txt\ntwo.txt");
    // The other direction is what a staged file offers
    ui.open_menu(cx, "staged:two.txt");
    let entries = ui.menu(cx);
    assert!(entries.iter().any(|(label, _)| label.starts_with("Unstage")));
    assert!(!entries.iter().any(|(label, _)| label.starts_with("Stage")));
}

#[gpui_kit::test]
async fn simple_menus_leave_the_ticks_alone(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    for name in ["a.txt", "b.txt", "c.txt"] {
        repo.write(name, "new\n");
    }
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:a.txt").await;
    ui.click_in(cx, "change:a.txt", "include");
    ui.open_menu(cx, "change:b.txt");
    assert!(!ui.ticked(cx, "a.txt"));
    assert!(ui.ticked(cx, "b.txt") && ui.ticked(cx, "c.txt"));
    // Nothing here is about the index, which simple mode does not have
    assert!(!ui.menu(cx).iter().any(|(label, _)| label.contains("tage")));
    ui.forget_copy(cx);
    ui.choose(cx, "Copy absolute path");
    ui.wait_gone(cx, "popup-menu").await;
    let copied = ui.copied(cx).unwrap();
    assert!(
        copied.ends_with("b.txt") && PathBuf::from(&copied).is_absolute(),
        "{copied}"
    );

    ui.press(cx, "shift-f10");
    ui.choose(cx, "Leave out");
    ui.wait_gone(cx, "popup-menu").await;
    assert!(!ui.ticked(cx, "b.txt"));
    ui.press(cx, "menu");
    ui.choose(cx, "Include only this");
    ui.wait_gone(cx, "popup-menu").await;
    assert!(ui.ticked(cx, "b.txt") && !ui.ticked(cx, "c.txt") && !ui.ticked(cx, "a.txt"));
    assert!(ui.is_focused(cx, "simple-list"));

    ui.open_menu(cx, "change:note.txt");
    let (label, enabled) = ui.menu_entry(cx, "Discard changes");
    assert!(!enabled && label.contains("conflict"), "{label}");
    ui.close_menu(cx).await;
    ui.open_menu(cx, "change:c.txt");
    ui.choose(cx, "Discard changes");
    ui.wait(cx, |window, cx| {
        window.has_active_dialog(cx) || !repo.path().join("c.txt").exists()
    })
    .await;
    assert_eq!(repo.read("b.txt"), "new\n");
}

#[gpui_kit::test]
async fn lines_of_a_diff_have_a_menu(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:two.txt").await;
    ui.click(cx, "unstaged:two.txt");
    ui.wait_for(cx, "diff-lines").await;
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 0usize)).is_some()
    })
    .await;
    // Below the text no line is meant, so the entries say what is missing
    ui.right_click_at(cx, "diff-lines", 200., 400.);
    let (label, enabled) = ui.menu_entry(cx, "Stage");
    assert!(!enabled && label.contains("select changed lines"), "{label}");
    ui.close_menu(cx).await;

    ui.menu_of_a_changed_line(cx).await;
    ui.close_menu(cx).await;
    ui.press(cx, "shift-f10");
    let (label, enabled) = ui.menu_entry(cx, "Who last changed");
    assert!(enabled, "{label}");
    ui.forget_copy(cx);
    ui.choose(cx, "Copy with line numbers");
    ui.wait_gone(cx, "popup-menu").await;
    assert_eq!(ui.copied(cx).unwrap(), "two.txt\n    3 + c\n");

    ui.menu_of_a_changed_line(cx).await;
    ui.choose(cx, "Stage");
    ui.wait_for(cx, "staged:two.txt").await;
    assert_eq!(staged(&repo), "two.txt");
}

#[gpui_kit::test]
async fn files_of_a_commit_never_open_a_later_file_of_the_same_name(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("note.txt", "old\n", "Add note");
    repo.write("other.txt", "other\n");
    repo.git(&["add", "other.txt"]);
    repo.commit("note.txt", "newer\n", "Change note");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    let first = repo.git(&["rev-parse", "HEAD~"]);
    ui.wait_for(cx, &first).await;
    // The newest commit has two files, so this waits for the other one's
    ui.wait(cx, |window, _| {
        window.try_find(("commit-file-row", 1usize)).is_some()
    })
    .await;
    ui.click(cx, &first);
    ui.wait(cx, |window, _| {
        window.try_find(("commit-file-row", 1usize)).is_none()
    })
    .await;
    // Reaches the file and its menu by keys alone
    let mut steps = 0;
    while !ui.is_focused(cx, "commit-files-list") {
        ui.press(cx, "tab");
        steps += 1;
        assert!(steps < 60);
    }
    ui.press(cx, "down");
    ui.press(cx, "shift-f10");
    ui.wait_for(cx, "popup-menu").await;
    assert!(ui.menu_entry(cx, "Open in default").1);
    ui.choose(cx, "Restore this file");
    ui.wait(cx, |window, cx| {
        window.has_active_dialog(cx) || repo.read("note.txt") == "old\n"
    })
    .await;
    if ui.act(cx, |window, cx| window.has_active_dialog(cx)) {
        ui.press(cx, "escape");
        ui.wait_gone(cx, "dialog").await;
    }
    ui.settle(cx).await;

    repo.git(&["rm", "-qf", "note.txt"]);
    repo.git(&["commit", "-qm", "Remove note"]);
    repo.write("note.txt", "something else\n");
    let head = repo.git(&["rev-parse", "HEAD"]);
    ui.wait_for(cx, &head).await;
    ui.wait_for(cx, "commit-files-list").await;
    ui.click(cx, &first);
    ui.wait(cx, |window, _| {
        window.try_find(("commit-file-row", 0usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| {
        window.right_click(("commit-file-row", 0usize), cx);
    });
    let (label, enabled) = ui.menu_entry(cx, "Open in default");
    assert!(!enabled, "{label}");
    assert!(ui.menu_entry(cx, "Restore this file").1);
}

#[gpui_kit::test]
async fn refs_and_journal_entries_can_be_named_and_found(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["branch", "topic", "HEAD~"]);
    let topic = repo.git(&["rev-parse", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    ui.forget_copy(cx);
    ui.submenu_on(cx, "refs/heads/topic", "Copy", "Copy its commit ID")
        .await;
    ui.wait_gone(cx, "popup-menu").await;
    assert_eq!(ui.copied(cx).unwrap(), topic);
    // The row the menu was on still has the keyboard
    assert!(ui.is_focused(cx, "sidebar"));
    ui.press(cx, "shift-f10");
    ui.wait_for(cx, "popup-menu").await;
    ui.choose(cx, "Show in history");
    ui.wait_for(cx, &topic).await;
    assert_eq!(ui.page(cx), Page::History);
    ui.wait(cx, |window, _| {
        window.try_find(id(topic.clone())).and_then(|row| row.selected()) == Some(true)
    })
    .await;

    let older = repo.repo.checkpoint("One").unwrap();
    let newer = repo.repo.checkpoint("Two").unwrap();
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, &format!("journal:{}", newer.id)).await;
    let row = format!("journal:{}", older.id);
    ui.open_menu(cx, &row);
    assert!(!ui.menu_entry(cx, "Undo").1);
    ui.forget_copy(cx);
    ui.choose(cx, "Copy operation");
    ui.wait_gone(cx, "popup-menu").await;
    assert_eq!(ui.copied(cx).unwrap(), older.id);
    assert_eq!(ui.selected(cx, &[&row]), std::slice::from_ref(&row));
}

#[gpui_kit::test]
async fn a_version_has_a_menu_without_a_mouse(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.press(cx, primary!("2"));
    ui.wait(cx, |window, _| window.try_find(("version", 1usize)).is_some())
        .await;
    ui.press(cx, "down");
    ui.press(cx, "down");
    ui.press(cx, "shift-f10");
    ui.wait_for(cx, "popup-menu").await;
    assert!(ui.menu_entry(cx, "Restore").1 || ui.menu_entry(cx, "Go back").1);
    ui.forget_copy(cx);
    ui.choose(cx, "Copy commit ID");
    ui.wait_gone(cx, "popup-menu").await;
    assert_eq!(ui.copied(cx).unwrap(), repo.git(&["rev-parse", "HEAD~"]));
    ui.press(cx, "up");
    ui.act(cx, |window, _| {
        assert_eq!(window.find(("version", 0usize)).selected(), Some(true));
    });
}

#[gpui_kit::test]
async fn the_button_of_a_changed_file_opens_its_menu(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let rows = ["unstaged:new.txt", "unstaged:one.txt", "unstaged:two.txt"];
    ui.wait_for(cx, rows[2]).await;
    ui.click(cx, rows[0]);

    // Another file than the selected one: the menu is about that one, which gets selected
    ui.click_in(cx, rows[1], "file-more");
    ui.wait_for(cx, "popup-menu").await;
    assert_eq!(ui.selected(cx, &rows), rows[1..2]);
    assert!(ui.menu_entry(cx, "Discard changes (1)").1);
    let entries = ui.menu(cx);
    for absent in ["Delete", "Ignore"] {
        assert!(!entries.iter().any(|(label, _)| label.starts_with(absent)));
    }
    ui.forget_copy(cx);
    ui.choose(cx, "Copy path");
    ui.wait_gone(cx, "popup-menu").await;
    assert_eq!(ui.copied(cx).as_deref(), Some("one.txt"));

    // Inside a selection it acts on all of it, without reducing it
    ui.press(cx, "shift-down");
    assert_eq!(ui.selected(cx, &rows), rows[1..]);
    ui.click_in(cx, rows[1], "file-more");
    ui.wait_for(cx, "popup-menu").await;
    assert_eq!(ui.selected(cx, &rows), rows[1..]);
    ui.choose(cx, "Stage (2)");
    ui.wait_for(cx, "staged:two.txt").await;
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "one.txt\ntwo.txt");

    ui.click_in(cx, "staged:one.txt", "file-more");
    ui.wait_for(cx, "popup-menu").await;
    ui.choose(cx, "Unstage (1)");
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "two.txt");
}

#[gpui_kit::test]
async fn new_files_can_be_ignored_or_deleted_from_their_menu(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.write("private.txt", "secret\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:private.txt").await;

    ui.click_in(cx, "unstaged:private.txt", "file-more");
    ui.wait_for(cx, "popup-menu").await;
    ui.choose(cx, "Ignore");
    ui.wait_choice(cx, 0).await;
    ui.act(cx, |window, cx| window.click(("choice", 0usize), cx));
    ui.wait_gone(cx, "unstaged:private.txt").await;
    assert_eq!(repo.read(".gitignore"), "/private.txt\n");
    assert_eq!(repo.read("private.txt"), "secret\n");
    ui.settle(cx).await;

    // Like discarding, one file goes at once and can be brought back
    ui.click_in(cx, "unstaged:new.txt", "file-more");
    ui.wait_for(cx, "popup-menu").await;
    let entries = ui.menu(cx);
    assert!(!entries.iter().any(|(label, _)| label.starts_with("Discard")));
    ui.choose(cx, "Delete files (1)");
    ui.wait_gone(cx, "unstaged:new.txt").await;
    assert!(!repo.path().join("new.txt").exists());
    // The journal is read after the files; until then "undo" would still mean the step before
    ui.wait(cx, |window, _| {
        let undo = window.try_find("undo");
        undo.is_some_and(|undo| undo.label().is_some_and(|label| label.contains("Discard")))
    })
    .await;
    ui.click(cx, "undo");
    ui.wait_for(cx, "unstaged:new.txt").await;
    assert_eq!(repo.read("new.txt"), "new\n");
}
