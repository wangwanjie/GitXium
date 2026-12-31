//! The divider between both sides of a comparison.

use gpui_kit::{Bounds, Modifiers, MouseButton, Pixels, test::TestQueryExt as _};

use super::{
    diffs::{long_file, picture},
    *,
};
use crate::views::common::Split;

impl Ui {
    fn line(&self, cx: &mut TestAppContext) -> Bounds<Pixels> {
        self.act(cx, |window, _| window.find("diff-divider").bounds())
    }

    /// Drags the divider sideways, past where it can go if need be.
    fn drag_divider(&self, cx: &mut TestAppContext, by: f32) {
        let from = self.line(cx).center();
        self.act(cx, |window, cx| {
            window.drag(from, from + point(px(by), px(0.)), cx)
        });
    }

    fn halve(&self, cx: &mut TestAppContext) {
        let at = self.line(cx).center();
        self.click_place(cx, at, MouseButton::Left, Modifiers::none(), 1);
        self.click_place(cx, at, MouseButton::Left, Modifiers::none(), 2);
    }

    fn share(&self, cx: &mut TestAppContext) -> f32 {
        cx.update(|cx| Split::Diff.share(cx))
    }

    fn left_of(&self, cx: &mut TestAppContext, text: &str) -> f32 {
        self.line_place(cx, text).left().into()
    }
}

async fn beside(cx: &mut TestAppContext, repo: &TestRepo, wrap: bool) -> Ui {
    Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.split_diff = true;
        settings.wrap_diff = wrap;
    })
    .await
}

fn two_files() -> TestRepo {
    let repo = TestRepo::new();
    for name in ["one.txt", "two.txt"] {
        repo.commit(name, "a\nb\nc\nd\ne\n", "Base");
        repo.write(name, "A\nb\nC\nd\nE\n");
    }
    repo
}

#[gpui_kit::test]
async fn the_divider_moves_the_text_and_holds_for_all_files(cx: &mut TestAppContext) {
    let repo = two_files();
    let ui = beside(cx, &repo, false).await;
    ui.show_lines(cx, "unstaged:one.txt").await;
    let (line, old, new) = (ui.line(cx).center().x, ui.left_of(cx, "a"), ui.left_of(cx, "A"));
    ui.drag_divider(cx, 120.);
    assert!((f32::from(ui.line(cx).center().x - line) - 120.).abs() < 1.5);
    // The left side stays where it begins, the right one moves along
    assert_eq!(ui.left_of(cx, "a"), old);
    assert!((ui.left_of(cx, "A") - new - 120.).abs() < 1.5);
    let share = ui.share(cx);
    assert!(share > 0.55, "{share}");
    // Dragging selected neither lines nor text
    assert_eq!(ui.picked_count(cx), 0);

    // Lines are met where they are shown now, by click, by dragging and by the menu
    ui.click_line(cx, "A", MouseButton::Left, Modifiers::none(), 1);
    assert_eq!(ui.picked_count(cx), 1);
    ui.drag_lines(cx, "A", "E");
    assert_eq!(ui.picked_count(cx), 3);
    ui.click_line(cx, "e", MouseButton::Left, Modifiers::none(), 1);
    assert_eq!(ui.picked_count(cx), 1);
    ui.click_line(cx, "e", MouseButton::Right, Modifiers::none(), 1);
    ui.wait(cx, |window, _| {
        !window.find_all_by_role(gpui_kit::Role::MenuItem).is_empty()
    })
    .await;
    ui.press(cx, "escape");

    // Another file begins with the same share, and so does the next start
    ui.show_lines(cx, "unstaged:two.txt").await;
    assert!((ui.left_of(cx, "A") - new - 120.).abs() < 1.5);
    let saved = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&saved).unwrap()).unwrap();
        saved.splits.get("Diff:0") == Some(&share)
    })
    .await;

    ui.halve(cx);
    assert_eq!(ui.share(cx), 0.5);
    assert_eq!(ui.left_of(cx, "A"), new);
}

#[gpui_kit::test]
async fn both_sides_stay_wide_enough_in_any_window(cx: &mut TestAppContext) {
    let repo = two_files();
    let ui = beside(cx, &repo, false).await;
    ui.show_lines(cx, "unstaged:one.txt").await;
    let least = 10. * ui.act(cx, |window, _| f32::from(window.rem_size()));
    let sides = |cx: &mut TestAppContext| {
        let whole = ui.act(cx, |window, _| window.find("diff-lines").bounds());
        let line = ui.line(cx).center().x;
        (f32::from(line - whole.left()), f32::from(whole.right() - line))
    };
    ui.drag_divider(cx, -3000.);
    let (left, _) = sides(cx);
    assert!((left - least).abs() < 3., "{left} {least}");
    ui.drag_divider(cx, 3000.);
    let (left, right) = sides(cx);
    assert!(right >= least - 3. && left > right, "{left} {right}");
    let share = ui.share(cx);

    // A narrow window limits what is shown, not what was chosen
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(1150.), px(1000.)));
    let (small, right) = sides(cx);
    assert!(small < left && right >= least - 3., "{small} {right}");
    assert_eq!(ui.share(cx), share);
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(1536.), px(1000.)));
    assert!((sides(cx).0 - left).abs() < 1.5);
}

#[gpui_kit::test]
async fn long_lines_wrap_and_scroll_within_their_side(cx: &mut TestAppContext) {
    let long = format!("start {}", "word ".repeat(120));
    let (long, other) = (long.trim_end().to_owned(), long.replace("word", "WORD"));
    let other = other.trim_end().to_owned();
    let repo = TestRepo::new();
    repo.commit("long.txt", &format!("{long}\nend\n"), "Base");
    repo.write("long.txt", format!("{other}\nend\n"));
    let ui = beside(cx, &repo, true).await;
    ui.show_lines(cx, "unstaged:long.txt").await;
    let height = |cx: &mut TestAppContext, text: &str| f32::from(ui.line_place(cx, text).size.height);
    let before = height(cx, &other);
    ui.drag_divider(cx, 180.);
    assert!(height(cx, &other) > before, "the narrower side needs more rows");

    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.wrap_diff = false);
    });
    ui.act(cx, |_, _| {});
    let (line, old, new) = (ui.line(cx), ui.left_of(cx, &long), ui.left_of(cx, &other));
    ui.act(cx, |window, cx| {
        window.scroll("diff-lines", ScrollDelta::Pixels(point(px(-90.), px(0.))), cx)
    });
    // Both texts move below a divider that stays
    assert_eq!(ui.line(cx), line);
    assert!((old - ui.left_of(cx, &long) - 90.).abs() < 1.5);
    assert!((new - ui.left_of(cx, &other) - 90.).abs() < 1.5);
}

#[gpui_kit::test]
async fn folds_hunks_and_search_follow_the_divider(cx: &mut TestAppContext) {
    let repo = long_file();
    let ui = beside(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:file.txt").await;
    ui.wait(cx, |window, _| {
        window.try_find(("expand-down", 23usize)).is_some()
    })
    .await;
    ui.drag_divider(cx, -150.);
    ui.act(cx, |window, cx| window.click(("expand-down", 23usize), cx));
    ui.wait(cx, |window, _| window.try_find(("expand-up", 43usize)).is_some())
        .await;
    // Found lines are brought into view on their side
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("eighty", cx));
    ui.wait(cx, |window, _| {
        let lines = window.find_all("source");
        lines.iter().any(|line| line.value() == Some("eighty"))
    })
    .await;
    assert!(ui.left_of(cx, "eighty") > f32::from(ui.line(cx).center().x));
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

#[gpui_kit::test]
async fn images_share_the_divider_and_one_column_has_none(cx: &mut TestAppContext) {
    let repo = two_files();
    repo.write("a.png", picture([255, 0, 0, 255], 8));
    repo.git(&["add", "a.png"]);
    repo.git(&["commit", "-qm", "Image"]);
    repo.write("a.png", picture([0, 0, 255, 128], 16));
    let ui = beside(cx, &repo, false).await;
    ui.open_change(cx, "unstaged:a.png").await;
    ui.wait_for(cx, "sides-old").await;
    let width = |cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            f32::from(window.find("sides-old").bounds().size.width)
        })
    };
    let before = width(cx);
    ui.drag_divider(cx, 100.);
    assert!((width(cx) - before - 100.).abs() < 1.5);
    let share = ui.share(cx);
    ui.show_lines(cx, "unstaged:one.txt").await;
    assert_eq!(ui.share(cx), share);
    assert!(ui.left_of(cx, "A") > ui.left_of(cx, "a") + before);

    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.split_diff = false);
    });
    ui.wait_gone(cx, "diff-divider").await;
}

impl Ui {
    /// Drags the right edge of a column, whose rows fill its width, and checks that it follows and is kept.
    fn widen_column(&self, cx: &mut TestAppContext, row: &str, split: Split) {
        let name = id(row.to_owned());
        let place = |cx: &mut TestAppContext| {
            let name = name.clone();
            self.act(cx, |window, _| window.find(name).bounds())
        };
        let before = place(cx);
        let edge = point(before.right(), before.center().y + px(200.));
        self.act(cx, |window, cx| {
            window.drag(edge, edge + point(px(60.), px(0.)), cx)
        });
        let wider = f32::from(place(cx).size.width - before.size.width);
        assert!((wider - 60.).abs() < 4., "{row}: {wider}");
        assert!(cx.update(|cx| split.chosen(cx)).is_some(), "{row}");
    }
}

#[gpui_kit::test]
async fn columns_of_requests_and_their_files_can_be_widened(cx: &mut TestAppContext) {
    let server = hosting::platform();
    let repo = hosting::hosted_repo(&server);
    let ui = Ui::repo(cx, &repo, false).await;
    hosting::sign_in(&ui, &server, hosting::SECRET);
    ui.perform(cx, &crate::actions::registry::PULLS);
    ui.wait_for(cx, "pull:3").await;
    ui.widen_column(cx, "pull:3", Split::Pulls);
    ui.click(cx, "pull:3");
    ui.wait_for(cx, "hosting-title").await;
    let view = ui.act(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).hosting()
    });
    ui.act(cx, |_, cx| view.update(cx, |view, cx| view.show_files(cx)));
    ui.wait_for(cx, "pull-file:a.txt").await;
    ui.widen_column(cx, "pull-file:a.txt", Split::PullFiles);
}

#[gpui_kit::test]
async fn the_column_of_tasks_can_be_widened(cx: &mut TestAppContext) {
    let scene = handover::scene();
    let ui = Ui::repo(cx, &scene.repo, false).await;
    handover::show_tasks(&ui, cx).await;
    ui.wait_for(cx, "task:one").await;
    ui.widen_column(cx, "task:one", Split::Tasks);
}
