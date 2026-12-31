//! Selecting lines of a diff with the pointer, and what can be done with them.

use gpui_kit::{
    Bounds, InputEvent as _, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point,
};

use super::*;

const BEFORE: &str = "a\nb\nc\nd\ne\n";
/// The diff shows a, A, b, c, C, d, e, E.
const AFTER: &str = "A\nb\nC\nd\nE\n";

impl Ui {
    /// Where the line with this text is.
    pub(super) fn line_place(&self, cx: &mut TestAppContext, text: &str) -> Bounds<Pixels> {
        self.act(cx, |window, _| {
            let lines = window.find_all("source");
            let line = lines.iter().find(|line| line.value() == Some(text));
            line.unwrap_or_else(|| panic!("no line {text:?}")).bounds()
        })
    }

    pub(super) fn click_line(
        &self,
        cx: &mut TestAppContext,
        text: &str,
        button: MouseButton,
        modifiers: Modifiers,
        count: usize,
    ) {
        let place = self.line_place(cx, text);
        // Right of the text the line goes on
        let past = px(if count > 1 { 0. } else { 60. });
        self.click_place(cx, place.center() + point(past, px(0.)), button, modifiers, count);
    }

    /// Everything is drawn anew between going down and up, as it is for a hand.
    pub(super) fn click_place(
        &self,
        cx: &mut TestAppContext,
        position: Point<Pixels>,
        button: MouseButton,
        modifiers: Modifiers,
        click_count: usize,
    ) {
        let moved = MouseMoveEvent {
            position,
            modifiers,
            ..MouseMoveEvent::default()
        };
        let down = MouseDownEvent {
            button,
            position,
            modifiers,
            click_count,
            first_mouse: false,
        };
        let up = MouseUpEvent {
            button,
            position,
            modifiers,
            click_count,
        };
        for event in [
            moved.to_platform_input(),
            down.to_platform_input(),
            up.to_platform_input(),
        ] {
            self.act(cx, |window, cx| {
                window.dispatch_event(event, cx);
            });
        }
    }

    fn click_slowly(&self, cx: &mut TestAppContext, name: &'static str) {
        let place = self.act(cx, |window, _| window.find(name).bounds().center());
        self.click_place(cx, place, MouseButton::Left, Modifiers::none(), 1);
    }

    fn pick(&self, cx: &mut TestAppContext, text: &str) {
        self.click_line(cx, text, MouseButton::Left, Modifiers::none(), 1);
    }

    fn pick_also(&self, cx: &mut TestAppContext, text: &str) {
        let key = self.act(cx, |_, cx| Modifiers::secondary_key(cx));
        self.click_line(cx, text, MouseButton::Left, key, 1);
    }

    pub(super) fn drag_lines(&self, cx: &mut TestAppContext, from: &str, to: &str) {
        let (from, to) = (self.line_place(cx, from), self.line_place(cx, to));
        self.act(cx, |window, cx| {
            window.drag(
                point(from.left() + px(1.), from.center().y),
                point(to.right() - px(1.), to.center().y),
                cx,
            );
        });
    }

    /// The number of selected changes the bar tells.
    pub(super) fn picked_count(&self, cx: &mut TestAppContext) -> usize {
        let diff = self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            workspace.read(cx).shown_diff(cx).expect("a diff on show")
        });
        self.act(cx, |_, cx| diff.read(cx).selected_changes(cx))
    }

    pub(super) async fn show_lines(&self, cx: &mut TestAppContext, row: &str) {
        self.wait_for(cx, row).await;
        self.click(cx, row);
        self.wait_for(cx, "selection-bar").await;
        self.wait(cx, |window, _| !window.find_all("source").is_empty())
            .await;
    }
}

fn edited() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("file.txt", BEFORE, "Base");
    repo.write("file.txt", AFTER);
    repo
}

#[gpui_kit::test]
async fn lines_are_selected_by_clicks_and_staged_together(cx: &mut TestAppContext) {
    let repo = edited();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.show_lines(cx, "unstaged:file.txt").await;
    assert_eq!(ui.picked_count(cx), 0);
    let place = ui.line_place(cx, "E");
    ui.pick(cx, "a");
    assert_eq!(ui.picked_count(cx), 1);
    // The bar does not push the text away under the pointer
    assert_eq!(ui.line_place(cx, "E"), place);
    ui.pick(cx, "A");
    assert_eq!(ui.picked_count(cx), 1);
    // Lines apart from each other, and one of them taken out again
    for (line, count) in [
        ("e", 2),
        ("E", 3),
        ("c", 4),
        ("c", 3),
        ("a", 4),
        ("A", 3),
        ("A", 4),
    ] {
        ui.pick_also(cx, line);
        assert_eq!(ui.picked_count(cx), count, "{line}");
    }
    // Inside the selection a right click is about all of it
    ui.click_line(cx, "E", MouseButton::Right, Modifiers::none(), 1);
    for entry in ["Stage lines", "Stash lines", "Discard lines", "Copy"] {
        let (label, enabled) = ui.menu_entry(cx, entry);
        assert!(enabled, "{label}");
    }
    let (label, enabled) = ui.menu_entry(cx, "Copy with line numbers");
    assert!(enabled, "{label}");
    ui.choose(cx, "Stage lines");
    ui.wait_for(cx, "staged:file.txt").await;
    assert_eq!(repo.git(&["show", ":file.txt"]), "A\nb\nc\nd\nE");
    assert_eq!(repo.read("file.txt"), AFTER);
}

#[gpui_kit::test]
async fn shift_selects_a_range_and_a_double_click_still_a_word(cx: &mut TestAppContext) {
    let repo = edited();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.show_lines(cx, "unstaged:file.txt").await;
    ui.pick(cx, "A");
    ui.click_line(cx, "e", MouseButton::Left, Modifiers::shift(), 1);
    assert_eq!(ui.picked_count(cx), 4);
    ui.click_line(cx, "a", MouseButton::Left, Modifiers::shift(), 1);
    assert_eq!(ui.picked_count(cx), 2);
    // Lines apart are copied by the key as well
    ui.pick_also(cx, "C");
    ui.forget_copy(cx);
    ui.press(cx, primary!("c"));
    assert_eq!(ui.copied(cx).as_deref(), Some("a\nA\nC\n"));
    // The picked word stands for its line
    ui.click_line(cx, "E", MouseButton::Left, Modifiers::none(), 2);
    assert_eq!(ui.picked_count(cx), 1);
    ui.forget_copy(cx);
    ui.press(cx, primary!("c"));
    assert_eq!(ui.copied(cx).as_deref(), Some("E"));
}

#[gpui_kit::test]
async fn dragging_over_lines_selects_them_for_the_menu(cx: &mut TestAppContext) {
    let repo = edited();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.show_lines(cx, "unstaged:file.txt").await;
    // Upwards, and from an old line over new ones
    ui.drag_lines(cx, "C", "a");
    assert_eq!(ui.picked_count(cx), 4);
    ui.drag_lines(cx, "a", "e");
    assert_eq!(ui.picked_count(cx), 5);
    ui.drag_lines(cx, "a", "c");
    ui.click_line(cx, "A", MouseButton::Right, Modifiers::none(), 1);
    assert!(ui.menu_entry(cx, "Stage lines").1);
    ui.close_menu(cx).await;
    ui.drag_lines(cx, "a", "A");
    ui.click_line(cx, "A", MouseButton::Right, Modifiers::none(), 1);
    ui.choose(cx, "Stash lines");
    ui.wait(cx, |_, _| repo.read("file.txt") == "a\nb\nC\nd\nE\n")
        .await;
    assert_eq!(repo.git(&["stash", "list"]).lines().count(), 1);
}

#[gpui_kit::test]
async fn lines_side_by_side_are_selected_on_their_side(cx: &mut TestAppContext) {
    let repo = edited();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.split_diff = true;
    })
    .await;
    ui.show_lines(cx, "unstaged:file.txt").await;
    ui.drag_lines(cx, "A", "E");
    assert_eq!(ui.picked_count(cx), 3);
    ui.pick_also(cx, "a");
    assert_eq!(ui.picked_count(cx), 4);
}

#[gpui_kit::test]
async fn staged_lines_are_unstaged_or_committed_together(cx: &mut TestAppContext) {
    let repo = edited();
    repo.write("other.txt", "other\n");
    repo.git(&["add", "-A"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.show_lines(cx, "staged:file.txt").await;
    ui.drag_lines(cx, "e", "E");
    ui.click_slowly(cx, "stage-lines");
    ui.wait_for(cx, "unstaged:file.txt").await;
    assert_eq!(repo.git(&["show", ":file.txt"]), "A\nb\nC\nd\ne");

    ui.wait(cx, |window, _| {
        window
            .find_all("source")
            .iter()
            .all(|line| line.value() != Some("E"))
    })
    .await;
    ui.pick(cx, "a");
    ui.pick_also(cx, "A");
    ui.click_slowly(cx, "commit-lines");
    ui.wait_for(cx, "commit-part").await;
    // A change of mind, and back again
    ui.click(cx, "commit-all");
    ui.wait_gone(cx, "commit-part").await;
    ui.drag_lines(cx, "a", "A");
    ui.click_line(cx, "A", MouseButton::Right, Modifiers::none(), 1);
    ui.choose(cx, "Commit lines");
    ui.wait_for(cx, "commit-part").await;
    // The message has the keyboard
    ui.act(cx, |window, cx| window.input("Only a", cx));
    ui.click(cx, "commit");
    ui.wait_subject(cx, &repo, "Only a").await;
    assert_eq!(repo.git(&["show", "HEAD:file.txt"]), "A\nb\nc\nd\ne");
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD"]),
        "file.txt"
    );
    assert_eq!(repo.git(&["show", ":file.txt"]), "A\nb\nC\nd\ne");
    assert_eq!(repo.git(&["status", "--porcelain"]), "MM file.txt\nA  other.txt");
    ui.wait_gone(cx, "commit-part").await;
}

#[gpui_kit::test]
async fn lines_of_a_recorded_change_are_selected_to_copy_and_annotate_them(cx: &mut TestAppContext) {
    let repo = edited();
    repo.git(&["commit", "-qam", "Change"]);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &head).await;
    ui.click(cx, &head);
    let row = ("commit-file-row", 0usize);
    ui.wait(cx, |window, _| window.try_find(row).is_some()).await;
    ui.act(cx, |window, cx| window.click(row, cx));
    ui.wait(cx, |window, _| !window.find_all("source").is_empty())
        .await;
    ui.drag_lines(cx, "c", "C");
    // There is nothing to stage, so no bar takes room
    ui.act(cx, |window, _| {
        assert!(window.try_find("selection-bar").is_none())
    });
    ui.click_line(cx, "C", MouseButton::Right, Modifiers::none(), 1);
    assert!(ui.menu_entry(cx, "Add a remark").1 && ui.menu_entry(cx, "Copy with line numbers").1);
    ui.forget_copy(cx);
    ui.choose(cx, "Copy with line numbers");
    ui.wait_gone(cx, "popup-menu").await;
    assert_eq!(ui.copied(cx).unwrap(), "file.txt\n    3 - c\n    3 + C\n");
    // Apart from each other they can be copied, but a remark is about one place
    ui.pick(cx, "C");
    ui.pick_also(cx, "E");
    ui.click_line(cx, "E", MouseButton::Right, Modifiers::none(), 1);
    assert!(!ui.menu_entry(cx, "Add a remark").1 && ui.menu_entry(cx, "Copy with line numbers").1);
}
