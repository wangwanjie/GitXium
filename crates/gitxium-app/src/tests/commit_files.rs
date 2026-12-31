//! The files of a commit as a tree of folders, and the line between them and the message.

use gpui_kit::{InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseUpEvent};

use super::{history_page::open, preview::label, *};
use crate::{desktop::Motion, state::history_layout::DetailPlace};

const DOCS: &str = "commit-folder:docs";
const SRC: &str = "commit-folder:src/app";
const VIEWS: &str = "commit-folder:src/app/views";

/// One commit; in the tree its files are docs/guide.md, src/app/views/{a,b}.rs, src/app/main.rs and top.md.
fn nested() -> (TestRepo, String) {
    let repo = TestRepo::new();
    repo.commit("base", "base\n", "Base");
    for path in [
        "top.md",
        "src/app/main.rs",
        "src/app/views/a.rs",
        "src/app/views/b.rs",
        "docs/guide.md",
    ] {
        repo.write(path, "text\n");
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Many places"]);
    let id = repo.git(&["rev-parse", "HEAD"]);
    (repo, id)
}

impl Ui {
    /// The highlighted rows, folders by their path and files by the whole of theirs.
    fn lit_rows(&self, cx: &mut TestAppContext) -> Vec<String> {
        let folders = [DOCS, SRC, VIEWS];
        self.act(cx, |window, _| {
            let mut lit: Vec<String> = folders
                .iter()
                .filter(|name| window.try_find(**name).and_then(|row| row.selected()) == Some(true))
                .map(|name| name.trim_start_matches("commit-folder:").to_owned())
                .collect();
            for ix in 0..5usize {
                if let Some(row) = window.try_find(("commit-file-row", ix))
                    && row.selected() == Some(true)
                {
                    lit.push(row.label().unwrap_or_default().to_owned());
                }
            }
            lit
        })
    }

    fn file_shown(&self, cx: &mut TestAppContext, place: usize) -> bool {
        self.act(cx, |window, _| {
            window.try_find(("commit-file-row", place)).is_some()
        })
    }

    pub(super) fn double_click_on(&self, cx: &mut TestAppContext, name: &str) {
        let position = self.area(cx, name).center();
        self.act(cx, |window, cx| {
            for click_count in [1, 2] {
                let down = MouseDownEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                    ..MouseDownEvent::default()
                };
                let up = MouseUpEvent {
                    button: MouseButton::Left,
                    position,
                    modifiers: Modifiers::none(),
                    click_count,
                };
                window.dispatch_event(down.to_platform_input(), cx);
                window.dispatch_event(up.to_platform_input(), cx);
                window.render_frame(cx);
            }
        });
    }

    fn drag_edge(&self, cx: &mut TestAppContext, name: &str, y: f32) -> f32 {
        let from = self.area(cx, name).center();
        self.act(cx, |window, cx| {
            window.drag(from, from + point(px(0.), px(y)), cx)
        });
        self.act(cx, |_, _| {});
        (self.area(cx, name).center().y - from.y).into()
    }
}

#[gpui_kit::test]
async fn the_files_of_a_commit_are_a_tree_that_folds(cx: &mut TestAppContext) {
    let (repo, id) = nested();
    let ui = open(cx, &repo, Motion::Reduced).await;
    // The first file as it is listed
    ui.wait_diff(cx, &id, "docs/guide.md").await;
    assert_eq!(
        ui.act(cx, |window, _| label(window, "files-header")),
        "Changed files 5"
    );
    assert_eq!(ui.act(cx, |window, _| label(window, SRC)), "src/app Files: 3");
    let tops = [DOCS, SRC, VIEWS].map(|name| ui.area(cx, name).top());
    assert!(tops[0] < tops[1] && tops[1] < tops[2]);

    ui.click(cx, SRC);
    assert!(!ui.shows(cx, VIEWS) && !ui.file_shown(cx, 1));
    assert_eq!(ui.lit_rows(cx), ["src/app"]);
    assert_eq!(ui.on_show(cx).unwrap().1, "docs/guide.md", "the diff stays");
    ui.click(cx, SRC);
    assert!(ui.shows(cx, VIEWS) && ui.file_shown(cx, 1));

    ui.click(cx, "fold-files");
    assert!(!ui.file_shown(cx, 0) && ui.file_shown(cx, 4));
    ui.click(cx, "fold-files");
    assert!(ui.file_shown(cx, 0) && ui.file_shown(cx, 1));

    let looks = ["files-tree", "files-flat"];
    assert_eq!(ui.selected(cx, &looks), ["files-tree"]);
    ui.click(cx, "files-flat");
    assert_eq!(ui.selected(cx, &looks), ["files-flat"]);
    assert!(!ui.shows(cx, DOCS) && !ui.shows(cx, "fold-files"));
    // Ordered by path, and the names of Git come in that order
    let first = ui.act(cx, |window, _| {
        (0..5usize)
            .map(|ix| window.find(("commit-file-row", ix)).label().unwrap().to_owned())
            .collect::<Vec<_>>()
    });
    let listed = repo.git(&["show", "--format=", "--name-only", "HEAD"]);
    assert_eq!(first, listed.lines().collect::<Vec<_>>());
    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        !saved.history.tree
    })
    .await;
    ui.click(cx, "files-tree");
    assert!(ui.shows(cx, DOCS));
}

#[gpui_kit::test]
async fn keys_walk_through_the_tree(cx: &mut TestAppContext) {
    let (repo, id) = nested();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &id, "docs/guide.md").await;
    ui.press(cx, "enter");
    assert!(ui.is_focused(cx, "commit-files-list"));
    // Over two folders, which leave the diff alone
    ui.press(cx, "down");
    assert_eq!(ui.lit_rows(cx), ["src/app"]);
    ui.press(cx, "down");
    cx.executor().advance_clock(Duration::from_millis(500));
    assert_eq!(ui.lit_rows(cx), ["src/app/views"]);
    assert_eq!(ui.on_show(cx).unwrap().1, "docs/guide.md");
    ui.press(cx, "down");
    ui.wait_diff(cx, &id, "src/app/views/a.rs").await;
    // Out to the folder, closed, out again, closed
    ui.press_all(cx, &["left", "left"]);
    assert!(!ui.file_shown(cx, 1) && ui.shows(cx, VIEWS));
    ui.press(cx, "left");
    assert_eq!(ui.lit_rows(cx), ["src/app"]);
    ui.press(cx, "left");
    assert!(!ui.shows(cx, VIEWS));
    ui.press(cx, "down");
    ui.wait_diff(cx, &id, "top.md").await;
    // Back in; the inner folder is still closed
    ui.press_all(cx, &["up", "right", "right"]);
    assert_eq!(ui.lit_rows(cx), ["src/app/views"]);
    assert!(!ui.file_shown(cx, 1));
    ui.press(cx, "enter");
    assert!(ui.file_shown(cx, 1), "Enter opens a folder");
    assert!(ui.is_focused(cx, "commit-files-list"));
    ui.press(cx, "right");
    ui.wait_diff(cx, &id, "src/app/views/a.rs").await;

    // The file after this one is hidden, so its folder opens
    ui.press(cx, "down");
    ui.wait_diff(cx, &id, "src/app/views/b.rs").await;
    ui.click(cx, "fold-files");
    assert_eq!(ui.lit_rows(cx), ["src/app"]);
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        let diff = workspace.read(cx).shown_diff(cx).unwrap();
        diff.read(cx).place().1 > 0
    })
    .await;
    let back = |cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            let workspace = ui.shell.read(cx).workspace().unwrap();
            let diff = workspace.read(cx).shown_diff(cx).unwrap();
            diff.update(cx, |diff, cx| diff.step_change(false, cx));
        });
    };
    back(cx);
    if ui.on_show(cx).unwrap().1 == "src/app/views/b.rs" {
        back(cx);
    }
    ui.wait_diff(cx, &id, "src/app/views/a.rs").await;
    assert_eq!(ui.lit_rows(cx), ["src/app/views/a.rs"]);
}

#[gpui_kit::test]
async fn ranges_and_menus_cover_whole_folders(cx: &mut TestAppContext) {
    let (repo, id) = nested();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &id, "docs/guide.md").await;
    ui.press(cx, "enter");
    // Onto an open folder nothing is added yet, its files follow one by one
    ui.press_all(cx, &["shift-down", "shift-down"]);
    assert_eq!(ui.lit_rows(cx), ["docs/guide.md"]);
    ui.press(cx, "shift-down");
    assert_eq!(ui.lit_rows(cx), ["docs/guide.md", "src/app/views/a.rs"]);
    // Onto a closed one all of them are
    ui.click(cx, VIEWS);
    ui.act(cx, |window, cx| window.click(("commit-file-row", 0usize), cx));
    ui.press_all(cx, &["shift-down", "shift-down"]);
    assert_eq!(ui.lit_rows(cx), ["src/app/views", "docs/guide.md"]);
    ui.press(cx, "shift-down");
    ui.act(cx, |window, cx| {
        window.right_click(("commit-file-row", 0usize), cx)
    });
    assert!(ui.menu_entry(cx, "Restore 4 files").1);
    ui.close_menu(cx).await;
    assert_eq!(ui.on_show(cx).unwrap().1, "docs/guide.md");

    // The menu of a folder is about what is in it, seen or not
    ui.open_menu(cx, SRC);
    assert!(ui.menu_entry(cx, "Restore 3 files").1);
    ui.close_menu(cx).await;
    assert_eq!(ui.lit_rows(cx), ["src/app"]);
    // Added to the selection with the primary key
    ui.act(cx, |window, cx| window.click(("commit-file-row", 4usize), cx));
    ui.act(cx, |window, cx| {
        window.click_with_modifiers(id_of(DOCS), Modifiers::secondary_key(cx), cx);
    });
    assert_eq!(ui.lit_rows(cx), ["docs/guide.md", "top.md"]);
    assert!(ui.file_shown(cx, 0), "it stays open");

    // The preview goes through them in the order of the tree
    ui.click(cx, SRC);
    ui.press(cx, "space");
    let title = |start: &'static str| {
        move |window: &mut Window, _: &mut App| {
            let title = window.try_find("preview-title");
            title.is_some_and(|title| title.label().is_some_and(|label| label.starts_with(start)))
        }
    };
    ui.wait(cx, title("src/app/views/a.rs")).await;
    ui.press(cx, "down");
    ui.wait(cx, title("src/app/views/b.rs")).await;
    ui.press(cx, "down");
    ui.wait(cx, title("src/app/main.rs")).await;
    ui.press(cx, "escape");
}

fn id_of(name: &'static str) -> SharedString {
    name.into()
}

#[gpui_kit::test]
async fn the_line_above_the_files_is_dragged_and_reset(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let words = "A line of a very long message\n".repeat(60);
    let id = repo.commit("one.txt", "1\n", &format!("Long\n\n{words}"));
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &id, "one.txt").await;
    for place in ["detail-below", "detail-right"] {
        ui.click(cx, place);
        ui.act(cx, |_, _| {});
        let page = ui.area(cx, "history-detail");
        let before = ui.area(cx, "edge-message").center().y;
        assert!(before > page.top() && before < page.bottom(), "{place}");
        let moved = ui.drag_edge(cx, "edge-message", -40.);
        assert!((moved + 40.).abs() < 3., "{place} {moved}");
        // However far it is pulled, both are left
        ui.drag_edge(cx, "edge-message", 2000.);
        let files = ui.area(cx, "commit-files-list");
        assert!(files.size.height > px(30.), "{place} {files:?}");
        ui.drag_edge(cx, "edge-message", -2000.);
        assert!(ui.area(cx, "commit-message").size.height > px(30.), "{place}");
        ui.double_click_on(cx, "edge-message");
        assert_eq!(ui.act(cx, |_, cx| settings(cx).history.message_share), None);
        let again = ui.area(cx, "edge-message").center().y;
        assert!((again - before).abs() < px(2.), "{place} {before:?} {again:?}");
    }
    // The least space the page allows
    for share in [None, Some(0.), Some(9.), Some(f32::NAN)] {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| {
                settings.history.message_share = share;
                settings.history.info_height = 0.;
                settings.history.detail_height = 0.;
            });
        });
        for (width, height) in [(880., 560.), (880., 420.)] {
            cx.simulate_window_resize(ui.handle, gpui_kit::size(px(width), px(height)));
            for place in [DetailPlace::Below, DetailPlace::Right] {
                ui.place_detail(cx, place);
                ui.act(cx, |_, _| {});
                let message = ui.area(cx, "commit-message").size.height;
                let files = ui.area(cx, "commit-files-list").size.height;
                assert!(
                    message > px(10.) && files > px(10.),
                    "{share:?} {message:?} {files:?}"
                );
            }
        }
    }
}

#[gpui_kit::test]
async fn versions_of_simple_mode_have_the_same_list(cx: &mut TestAppContext) {
    let (repo, _) = nested();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.press(cx, primary!("2"));
    ui.wait(cx, |window, _| window.try_find(("version", 0usize)).is_some())
        .await;
    ui.press_all(cx, &["down", "enter"]);
    ui.wait_for(cx, SRC).await;
    let moved = ui.drag_edge(cx, "edge-message", 60.);
    assert!((moved - 60.).abs() < 3., "{moved}");
    ui.click(cx, SRC);
    assert!(!ui.shows(cx, VIEWS));
    ui.click(cx, "files-flat");
    assert!(ui.file_shown(cx, 1) && !ui.shows(cx, SRC));
}

#[gpui_kit::test]
async fn a_commit_with_thousands_of_files_draws_only_what_is_seen(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    for folder in 0..30 {
        for file in 0..100 {
            repo.write(&format!("d{folder:02}/e/f{file:02}"), "x\n");
        }
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Thousands"]);
    let id = repo.git(&["rev-parse", "HEAD"]);
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &id, "d00/e/f00").await;
    assert_eq!(
        ui.act(cx, |window, _| label(window, "files-header")),
        "Changed files 3000"
    );
    assert!(ui.file_shown(cx, 0) && !ui.file_shown(cx, 200));
    ui.press(cx, "enter");
    let last = if cfg!(target_os = "macos") {
        "cmd-down"
    } else {
        "end"
    };
    ui.press(cx, last);
    ui.wait_diff(cx, &id, "d29/e/f99").await;
    assert!(ui.file_shown(cx, 2999) && !ui.file_shown(cx, 0));
    ui.click(cx, "fold-files");
    assert!(ui.shows(cx, "commit-folder:d29/e") && !ui.file_shown(cx, 2999));
    ui.press(cx, "right");
    assert!(ui.shows(cx, "commit-folder:d29/e"));
}
