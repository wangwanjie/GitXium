//! Reading, editing and comparing files in the diff.

use std::io::Cursor;

use gitxium_core::{ErrorCode, pairs::Pair, view::Reach};
use gpui_kit::{ClipboardItem, test::TestQueryExt as _};

use super::{preview::label, *};
use crate::{
    actions::registry,
    settings::Emphasis,
    views::{diff_pane::DiffPane, pair_window},
    windows,
};

impl Ui {
    fn diff(&self, cx: &mut TestAppContext) -> Entity<DiffPane> {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            workspace.read(cx).shown_diff(cx).expect("a diff on show")
        })
    }

    pub(super) async fn open_change(&self, cx: &mut TestAppContext, row: &str) {
        self.wait_for(cx, row).await;
        self.click(cx, row);
        self.wait_for(cx, "diff-more").await;
        self.wait(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            let diff = workspace.read(cx).shown_diff(cx);
            diff.is_some_and(|diff| !diff.read(cx).is_loading())
        })
        .await;
    }

    /// Waits until this path is on show at this change.
    async fn wait_place(&self, cx: &mut TestAppContext, path: &str, place: (usize, usize)) {
        self.wait(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            let Some(diff) = workspace.read(cx).shown_diff(cx) else {
                return false;
            };
            let diff = diff.read(cx);
            diff.target().is_some_and(|target| target.path == path) && diff.place() == place
        })
        .await;
    }

    async fn start_editing(&self, cx: &mut TestAppContext, row: &str) {
        self.open_change(cx, row).await;
        self.click(cx, "diff-edit");
        self.wait_for(cx, "diff-editor").await;
    }

    /// Clicks entries of an open menu and its submenus by their names.
    async fn choose_labels(&self, cx: &mut TestAppContext, labels: &[&str]) {
        for label in labels {
            self.wait(cx, |window, _| !window.find_all_by_label(label).is_empty())
                .await;
            self.act(cx, |window, cx| {
                // Entries of several menus have the same numbers, so the place decides
                let item = window.find_all_by_label(label).pop().unwrap().bounds().center();
                let origin = window.find("workspace").bounds().origin;
                window.click_at("workspace", item - origin, cx);
            });
        }
    }

    fn edited_text(&self, cx: &mut TestAppContext) -> Option<String> {
        let diff = self.diff(cx);
        self.act(cx, |_, cx| diff.read(cx).edited_text(cx))
    }

    fn unsaved(&self, cx: &mut TestAppContext) -> Vec<String> {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            let work = workspace.read(cx).at_stake(cx);
            work.into_iter().map(|work| work.text).collect()
        })
    }
}

fn numbered(count: usize) -> String {
    (1..=count).map(|n| format!("line {n}\n")).collect()
}

/// Two changes far apart in a file of 100 lines.
pub(super) fn long_file() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("file.txt", &numbered(100), "Base");
    repo.write(
        "file.txt",
        numbered(100)
            .replace("line 20\n", "twenty\n")
            .replace("line 80\n", "eighty\n"),
    );
    repo
}

#[gpui_kit::test]
async fn unchanged_lines_unfold_and_a_hunk_is_still_staged_alone(cx: &mut TestAppContext) {
    let repo = long_file();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:file.txt").await;
    // 16 lines above the first change; between the changes lines 24 to 76 are folded
    ui.wait(cx, |window, _| {
        window.try_find(("expand", 0usize)).is_some() && window.try_find(("expand-down", 23usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("expand-down", 23usize), cx));
    // 20 of them are shown now, and the fold begins after them
    ui.wait(cx, |window, _| window.try_find(("expand-up", 43usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("expand-up", 43usize), cx));
    ui.wait(cx, |window, _| {
        window.try_find(("expand", 43usize)).is_some() && window.try_find(("expand-up", 43usize)).is_none()
    })
    .await;
    ui.click(cx, "diff-unfold");
    ui.wait(cx, |window, _| window.try_find(("expand", 43usize)).is_none())
        .await;
    ui.press(cx, "f7");
    ui.press(cx, "f7");
    ui.wait_place(cx, "file.txt", (2, 2)).await;
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 1usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("hunk-actions", 1usize), cx));
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait_for(cx, "staged:file.txt").await;
    let staged = repo.git(&["diff", "--cached"]);
    assert!(
        staged.contains("+eighty") && !staged.contains("+twenty"),
        "{staged}"
    );
    // Folding is a choice about the view, so it outlives the refresh
    ui.wait(cx, |window, _| window.try_find(("expand", 0usize)).is_none())
        .await;
}

#[gpui_kit::test]
async fn the_rest_of_a_long_file_is_read_on_request(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("file.txt", &numbered(6000), "Base");
    repo.write("file.txt", numbered(6000).replace("line 3000\n", "changed\n"));
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.wait_for(cx, "diff-unread").await;
    let fold = ("expand-up", 0usize);
    ui.act(cx, |window, _| assert!(window.try_find(fold).is_none()));
    ui.click(cx, "read-rest");
    ui.wait(cx, |window, _| window.try_find(fold).is_some()).await;
    ui.wait_gone(cx, "diff-unread").await;
    // Another file starts over
    repo.commit("other.txt", "1\n", "Other");
    repo.write("other.txt", "2\n");
    ui.press(cx, primary!("r"));
    ui.open_change(cx, "unstaged:other.txt").await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.wait_for(cx, "diff-unread").await;
    // The button in the header reads and unfolds in one go
    ui.click(cx, "diff-unfold");
    ui.wait_gone(cx, "diff-unread").await;
    ui.act(cx, |window, _| assert!(window.try_find(fold).is_none()));
}

#[gpui_kit::test]
async fn hidden_whitespace_explains_why_nothing_can_be_staged(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("file.txt", "one\ntwo\n", "Base");
    repo.write("file.txt", "one  \nTWO\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 0usize)).is_some()
    })
    .await;
    ui.click(cx, "diff-more");
    ui.choose_labels(cx, &["Ignore whitespace", "Ignore at Line End"])
        .await;
    ui.wait_for(cx, "diff-whitespace").await;
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 0usize)).is_none()
    })
    .await;
    ui.act(cx, |window, _| {
        assert!(label(window, "diff-whitespace").contains("cannot be staged"));
    });
    let diff = ui.diff(cx);
    ui.wait(cx, |_, cx| diff.read(cx).changed_lines() == ["two", "TWO"])
        .await;
    ui.click(cx, "show-whitespace");
    ui.wait(cx, |_, cx| diff.read(cx).changed_lines().len() == 4)
        .await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.diff_emphasis = Emphasis::Character);
    });
    ui.wait_gone(cx, "diff-whitespace").await;
}

#[gpui_kit::test]
async fn diffs_begin_with_what_the_settings_say(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let lines = |changed: &str| {
        let line = |number: usize| match number {
            5 | 30 => format!("{number} {changed}\n"),
            // Only a blank at the end
            18 if changed == "new" => format!("{number} \n"),
            _ => format!("{number}\n"),
        };
        (0..40).map(line).collect::<String>()
    };
    repo.commit("file.txt", &lines("old"), "Base");
    repo.write("file.txt", lines("new"));
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.diff_context = 10;
        settings.diff_whitespace = gitxium_core::model::Whitespace::All;
    })
    .await;
    ui.wait_for(cx, "workspace").await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.wait_for(cx, "diff-whitespace").await;
    let diff = ui.diff(cx);
    assert_eq!(ui.act(cx, |_, cx| diff.read(cx).context_lines(cx)), Some(10));
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.diff_context = 1;
            settings.diff_whitespace = gitxium_core::model::Whitespace::Exact;
        });
    });
    ui.wait_gone(cx, "diff-whitespace").await;
    assert_eq!(ui.act(cx, |_, cx| diff.read(cx).context_lines(cx)), Some(1));
    // Fewer lines on show do not change what a block is
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 2usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("hunk-actions", 2usize), cx));
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait_for(cx, "staged:file.txt").await;
    ui.wait(cx, |_, _| {
        let staged = repo.git(&["diff", "--cached"]);
        staged.contains("+30 new") && !staged.contains("+5 new")
    })
    .await;
}

#[gpui_kit::test]
async fn another_encoding_is_shown_and_the_choice_is_remembered(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    // "第一行文字" and "第二行文字" in GBK
    repo.write("file.txt", b"\xb5\xda\xd2\xbb\xd0\xd0\xce\xc4\xd7\xd6\n");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Base"]);
    repo.write("file.txt", b"\xb5\xda\xb6\xfe\xd0\xd0\xce\xc4\xd7\xd6\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.wait_for(cx, "diff-encoding").await;
    ui.wait_for(cx, "diff-lossy").await;
    let diff = ui.diff(cx);
    ui.wait(cx, |_, cx| {
        diff.read(cx).changed_lines() == ["第一行文字", "第二行文字"]
    })
    .await;
    // Automatic, UTF-8, UTF-16LE, UTF-16BE, GB 18030, Big5
    ui.click(cx, "diff-encoding");
    for _ in 0..6 {
        ui.press(cx, "down");
    }
    ui.press(cx, "enter");
    ui.wait(cx, |_, cx| {
        let known = settings(cx).encoding_of(repo.path(), "file.txt");
        known == Some("Big5") && diff.read(cx).changed_lines()[0] != "第一行文字"
    })
    .await;
}

pub(super) fn picture(color: [u8; 4], width: u32) -> Vec<u8> {
    let mut data = Vec::new();
    image::RgbaImage::from_pixel(width, 8, image::Rgba(color))
        .write_to(&mut Cursor::new(&mut data), image::ImageFormat::Png)
        .unwrap();
    data
}

#[gpui_kit::test]
async fn images_and_other_bytes_are_compared(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.write("a.png", picture([255, 0, 0, 255], 8));
    repo.write("data.bin", b"\0one");
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Base"]);
    repo.write("a.png", picture([0, 0, 255, 128], 16));
    repo.write("data.bin", b"\0two!");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:a.png").await;
    ui.wait_for(cx, "sides-images").await;
    ui.act(cx, |window, _| {
        let facts = label(window, "sides-facts");
        assert!(facts.contains("8 × 8") && facts.contains("16 × 8"), "{facts}");
    });
    for (tab, shown) in [
        ("sides-slide", "sides-slid"),
        ("sides-overlay", "sides-overlaid"),
        ("sides-bytes", "sides-hex"),
        ("sides-beside", "sides-images"),
    ] {
        ui.click(cx, tab);
        ui.wait_for(cx, shown).await;
    }
    // A newer version of the image replaces the one on show
    repo.write("a.png", picture([0, 255, 0, 255], 24));
    ui.press(cx, primary!("r"));
    ui.wait(cx, |window, _| label(window, "sides-facts").contains("24 × 8"))
        .await;
    ui.open_change(cx, "unstaged:data.bin").await;
    ui.wait_for(cx, "sides-hex").await;
    ui.wait_gone(cx, "sides-beside").await;
}

#[gpui_kit::test]
async fn a_file_is_edited_in_place_saved_and_undone(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.start_editing(cx, "unstaged:one.txt").await;
    ui.act(cx, |window, cx| window.input("typed ", cx));
    assert_eq!(ui.edited_text(cx).unwrap(), "typed 1\n2 changed\n3\n");
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
    assert_eq!(ui.unsaved(cx), ["Unsaved edits in one.txt"]);
    ui.press(cx, primary!("s"));
    ui.wait(cx, |_, _| repo.read("one.txt") == "typed 1\n2 changed\n3\n")
        .await;
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.read(cx).at_stake(cx).is_empty()
    })
    .await;
    ui.click(cx, "edit-close");
    ui.wait_gone(cx, "diff-editor").await;
    let diff = ui.diff(cx);
    ui.wait(cx, |_, cx| {
        diff.read(cx).changed_lines().contains(&"typed 1".to_owned())
    })
    .await;
    ui.click(cx, "undo");
    ui.wait(cx, |_, _| repo.read("one.txt") == "1\n2 changed\n3\n")
        .await;
}

#[gpui_kit::test]
async fn a_change_from_outside_stops_saving_until_decided(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.start_editing(cx, "change:one.txt").await;
    // Nothing typed yet: the editor simply follows
    repo.write("one.txt", "theirs\n");
    ui.press(cx, primary!("r"));
    let diff = ui.diff(cx);
    ui.wait(cx, |_, cx| {
        diff.read(cx).edited_text(cx).as_deref() == Some("theirs\n")
    })
    .await;
    assert!(ui.unsaved(cx).is_empty());
    ui.act(cx, |window, cx| window.input("mine ", cx));
    repo.write("one.txt", "theirs again\n");
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, "edit-outside").await;
    ui.press(cx, primary!("s"));
    assert_eq!(repo.read("one.txt"), "theirs again\n");
    assert_eq!(ui.edited_text(cx).unwrap(), "mine theirs\n");
    ui.click(cx, "keep-mine");
    ui.wait_gone(cx, "edit-outside").await;
    ui.press(cx, primary!("s"));
    ui.wait(cx, |_, _| repo.read("one.txt") == "mine theirs\n").await;
    // What was replaced can be brought back
    ui.wait(cx, |_, _| {
        let entries = repo.repo.journal(1).unwrap();
        entries
            .first()
            .is_some_and(|entry| entry.action == "file.edit" && entry.success)
    })
    .await;
    repo.repo.undo().unwrap();
    assert_eq!(repo.read("one.txt"), "theirs again\n");
}

#[gpui_kit::test]
async fn unsaved_edits_survive_other_files_and_another_window(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let mut ui = Ui::repo(cx, &repo, false).await;
    ui.start_editing(cx, "unstaged:one.txt").await;
    ui.act(cx, |window, cx| window.input("typed ", cx));
    ui.open_change(cx, "unstaged:two.txt").await;
    ui.wait_for(cx, "edit-others").await;
    ui.wait_gone(cx, "diff-editor").await;
    ui.click(cx, "unstaged:one.txt");
    ui.wait_for(cx, "diff-editor").await;
    // A closed editor leaves the text where it is, and says so
    ui.click(cx, "edit-close");
    ui.wait_for(cx, "edit-unsaved").await;

    let other = changed_repo();
    ui.open_beside(cx, &other).await;
    assert_eq!(ui.window_count(cx), 2);
    // The window it leaves is empty then and goes away
    let target = cx.update(|cx| windows::all(cx)[1].id());
    let key = cx.update(|cx| windows::all(cx)[0].tabs[0].key.clone());
    let from = cx.update(|cx| windows::all(cx)[0].id());
    cx.update(|cx| windows::move_tab(key, from, windows::Destination::Window(target, None), cx));
    ui.wait_windows(cx, 1).await;
    ui.look_at(cx, 0);
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    // The editor belonged to the other window; its text came along
    ui.wait_for(cx, "diff-editor").await;
    assert_eq!(ui.edited_text(cx).unwrap(), "typed 1\n2 changed\n3\n");
    ui.click(cx, "edit-discard");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_gone(cx, "diff-editor").await;
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
    assert!(ui.unsaved(cx).is_empty());
}

#[gpui_kit::test]
async fn changes_are_walked_through_across_files_and_in_full(cx: &mut TestAppContext) {
    let repo = long_file();
    repo.commit("last.txt", "a\nb\nc\nd\ne\nf\n", "Last");
    repo.write("last.txt", "a\nb\nc\nd\ne\nchanged\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.press(cx, "shift-f11");
    ui.wait_for(cx, "full-diff").await;
    ui.wait_gone(cx, "unstaged:file.txt").await;
    ui.press(cx, "f7");
    ui.wait_place(cx, "file.txt", (1, 2)).await;
    ui.press(cx, "f7");
    ui.wait_place(cx, "file.txt", (2, 2)).await;
    ui.press(cx, "f7");
    ui.wait_place(cx, "last.txt", (1, 1)).await;
    // There is nothing after the last file
    ui.press(cx, "f7");
    ui.wait_place(cx, "last.txt", (1, 1)).await;
    ui.press(cx, "shift-f7");
    ui.wait_place(cx, "file.txt", (2, 2)).await;
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("line 50", cx));
    // The line is folded away, and finding it brings it out
    ui.wait(cx, |window, _| label(window, "find-count") == "1 of 1")
        .await;
    ui.press(cx, "escape");
    ui.press(cx, "escape");
    ui.wait_gone(cx, "full-diff").await;
    ui.wait_for(cx, "unstaged:file.txt").await;
    ui.click(cx, "diff-overview");
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        let diff = workspace.read(cx).shown_diff(cx).unwrap();
        diff.read(cx).place().0 > 0
    })
    .await;
}

#[gpui_kit::test]
async fn a_diff_knows_when_another_page_took_its_place(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    for command in [&registry::SHOW_HEAD, &registry::REFLOG] {
        ui.press(cx, primary!("1"));
        ui.open_change(cx, "unstaged:one.txt").await;
        let diff = ui.act(cx, |_, cx| {
            let workspace = ui.shell.read(cx).workspace().unwrap();
            workspace.read(cx).shown_diff(cx).unwrap()
        });
        ui.press(cx, "shift-f11");
        ui.wait_for(cx, "full-diff").await;
        assert!(cx.update(|cx| diff.read(cx).is_full()));
        ui.perform(cx, command);
        ui.wait_gone(cx, "full-diff").await;
        assert!(cx.update(|cx| !diff.read(cx).is_full()), "{}", command.id);
    }
}

#[gpui_kit::test]
async fn commands_for_a_diff_say_when_there_is_none(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    let ui = Ui::repo(cx, &repo, false).await;
    for command in [&registry::FULL_DIFF, &registry::NEXT_CHANGE, &registry::EDIT_FILE] {
        ui.perform(cx, command);
        assert_eq!(ui.refusal(cx), "No diff is open");
    }
}

/// The window that opened last, which is not one of a repository.
async fn pair_window(ui: &Ui, cx: &mut TestAppContext) -> AnyWindowHandle {
    let known = ui.handle.window_id();
    let mut found = None;
    ui.wait(cx, |_, cx| {
        found = cx
            .windows()
            .into_iter()
            .find(|window| window.window_id() != known);
        found.is_some()
    })
    .await;
    found.unwrap()
}

#[gpui_kit::test]
async fn any_files_and_folders_are_compared_in_their_own_window(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in [
        ("a/same", "1"),
        ("b/same", "1"),
        ("a/x.txt", "one\n"),
        ("b/x.txt", "two\n"),
        ("b/y.txt", "new\n"),
    ] {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let (a, b) = (dir.path().join("a"), dir.path().join("b"));
    ui.act(cx, |_, cx| pair_window::open_paths(a, b, cx));
    let window = pair_window(&ui, cx).await;
    cx.wait_for(window, TIMEOUT, |window, _| {
        window.try_find("pair-file:x.txt").is_some()
            && window.try_find("pair-file:y.txt").is_some()
            && window.try_find("diff-body").is_some()
            && window.try_find("pair-file:same").is_none()
    })
    .await;
    // Past the only change of the first file comes the next one
    for _ in 0..2 {
        cx.update_window(window, |_, window, cx| window.press("f7", cx))
            .unwrap();
    }
    cx.wait_for(window, TIMEOUT, |window, _| {
        window
            .find("pair-file:y.txt")
            .selected()
            .is_some_and(|selected| selected)
    })
    .await;
    cx.update_window(window, |_, window, cx| window.press(primary!("w"), cx))
        .unwrap();
    // The window of the repository stays
    ui.wait(cx, |_, cx| cx.windows().len() == 1).await;
    ui.wait_for(cx, "workspace").await;
}

#[gpui_kit::test]
async fn a_file_is_compared_with_the_clipboard(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:one.txt").await;
    ui.act(cx, |_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(String::new()))
    });
    ui.perform(cx, &registry::COMPARE_FILE_CLIPBOARD);
    assert_eq!(ui.refusal(cx), "There is no text on the clipboard");
    ui.act(cx, |_, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("1\ncopied\n3\n".into()));
    });
    ui.perform(cx, &registry::COMPARE_FILE_CLIPBOARD);
    let window = pair_window(&ui, cx).await;
    cx.wait_for(window, TIMEOUT, |window, _| {
        window.try_find("diff-body").is_some() && label(window, "pair-new") == "Clipboard"
    })
    .await;
    // A file that is gone is explained instead of shown as empty
    let gone = Pair::files(repo.path().join("one.txt"), repo.path().join("gone"));
    assert_eq!(
        gone.view(Default::default(), None, Reach::Short)
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
}

/// Runs like the process that `--compare` starts, next to an application with settings and windows of its own.
#[gpui_kit::test]
#[expect(
    clippy::await_holding_lock,
    reason = "each test drives its own executor, so waiting for another test cannot deadlock"
)]
async fn a_comparison_leaves_the_files_of_the_application_alone(cx: &mut TestAppContext) {
    let _serial = LANGUAGE.lock().unwrap_or_else(PoisonError::into_inner);
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (dir.path().join("old"), dir.path().join("new"));
    std::fs::write(&old, "one\n").unwrap();
    std::fs::write(&new, "two\n").unwrap();
    let config = tempfile::tempdir().unwrap();
    let stored = [
        // With tabs of an old version, which the application would move to its session
        (
            "settings.json",
            r#"{"language": "en", "open_tabs": ["/somewhere"]}"#,
        ),
        (
            "session.json",
            r#"{"windows": [{"tabs": [{"path": "/elsewhere"}]}]}"#,
        ),
    ];
    for (name, text) in stored {
        std::fs::write(config.path().join(name), text).unwrap();
    }
    cx.update(|cx| {
        crate::init_tool(config.path().to_owned(), cx);
        pair_window::open_paths(old, new, cx);
    });
    cx.run_until_parked();
    let start = std::time::Instant::now();
    while cx.windows().is_empty() {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    let window = cx.windows()[0];
    cx.wait_for(window, TIMEOUT, |window, _| {
        window.try_find("diff-body").is_some()
    })
    .await;
    cx.update(|cx| {
        update_settings(cx, |settings| settings.split_diff ^= true);
        assert!(crate::session::take_kept(cx).is_empty());
    });
    // Even a window of the application that was opened from here stays unknown to the next start
    cx.update(|cx| crate::windows::restore(Vec::new(), cx)).await;
    cx.executor().advance_clock(Duration::from_secs(5));
    cx.run_until_parked();
    cx.quit();
    for (name, text) in stored {
        assert_eq!(
            std::fs::read_to_string(config.path().join(name)).unwrap(),
            text,
            "{name}"
        );
    }
    assert_eq!(std::fs::read_dir(config.path()).unwrap().count(), 2);
}

#[gpui_kit::test]
async fn each_hunk_has_buttons_of_its_own(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let base = numbered(60);
    repo.commit("file.txt", &base, "Base");
    // At the start, where no line is above it, in the middle, and at the end
    let long = "long ".repeat(200);
    let changed = base
        .replace("line 1\n", &format!("first {long}\n"))
        .replace("line 30\n", "thirty\n")
        .replace("line 60\n", "sixty\n");
    repo.write("file.txt", &changed);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:file.txt").await;
    for ix in 0..3usize {
        ui.wait(cx, |window, _| {
            window.try_find(("stage-hunk", ix)).is_some() && window.try_find(("discard-hunk", ix)).is_some()
        })
        .await;
    }
    ui.act(cx, |window, _| {
        let pane = window.find("diff-lines").bounds();
        let right = |name: &'static str, ix: usize| window.find((name, ix)).bounds().right();
        // On the right, and in view although the first bar is as wide as the long line
        assert!(right("stage-hunk", 0) > pane.center().x);
        for ix in 0..3 {
            assert!(right("stage-hunk", ix) < right("discard-hunk", ix));
            assert!(right("discard-hunk", ix) <= pane.right());
            assert_eq!(right("discard-hunk", ix), right("discard-hunk", 0));
        }
    });
    ui.act(cx, |window, cx| window.click(("stage-hunk", 0usize), cx));
    ui.wait_for(cx, "staged:file.txt").await;
    let staged = repo.git(&["diff", "--cached"]);
    assert!(
        staged.contains("+first") && !staged.contains("+thirty"),
        "{staged}"
    );
    // The one in the middle is the first now
    ui.wait(cx, |window, _| window.try_find(("stage-hunk", 2usize)).is_none())
        .await;
    ui.act(cx, |window, cx| window.click(("discard-hunk", 0usize), cx));
    ui.wait(cx, |_, _| !repo.read("file.txt").contains("thirty"))
        .await;
    assert!(repo.read("file.txt").contains("sixty") && repo.read("file.txt").contains("first"));
    ui.open_change(cx, "staged:file.txt").await;
    ui.wait(cx, |window, _| {
        window.try_find(("unstage-hunk", 0usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| {
        assert!(window.try_find(("discard-hunk", 0usize)).is_none());
        window.click(("unstage-hunk", 0usize), cx);
    });
    ui.wait_gone(cx, "staged:file.txt").await;
    assert_eq!(repo.git(&["diff", "--cached"]), "");
}

#[gpui_kit::test]
async fn hunk_buttons_stay_without_lines_around_the_changes(cx: &mut TestAppContext) {
    let repo = long_file();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.diff_context = 0;
        settings.split_diff = true;
    })
    .await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.wait(cx, |window, _| window.try_find(("stage-hunk", 1usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("stage-hunk", 1usize), cx));
    ui.wait_for(cx, "staged:file.txt").await;
    let staged = repo.git(&["diff", "--cached"]);
    assert!(
        staged.contains("+eighty") && !staged.contains("+twenty"),
        "{staged}"
    );
}
