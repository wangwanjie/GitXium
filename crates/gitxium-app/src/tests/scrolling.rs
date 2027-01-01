//! Scrollbars next to what they scroll, never on top of it.

use gpui_kit::{
    Bounds, Context, Pixels, Render, TestSupportExt as _, Window, base,
    component::{Theme, v_flex},
    div,
    prelude::*,
};

use super::*;
use crate::{
    actions::registry,
    scrolling::{GUTTER, ScrollGutter as _, Scrolls as _},
};

fn bar_in(ui: &Ui, cx: &mut TestAppContext, name: &str) -> Option<Bounds<Pixels>> {
    let name = id(name.to_owned());
    ui.act(cx, |window, _| {
        let bar = window.within(name).try_find("scrollbar");
        bar.map(|bar| bar.bounds())
    })
}

/// A repository with this many commits, and the last of them.
fn with_history(count: usize) -> (TestRepo, String) {
    let repo = TestRepo::new();
    let mut last = String::new();
    for ix in 0..count {
        last = repo.commit("note.txt", &format!("{ix}\n"), &format!("Change {ix}"));
    }
    (repo, last)
}

#[gpui_kit::test]
async fn rows_end_where_the_scrollbar_begins(cx: &mut TestAppContext) {
    let (repo, last) = with_history(60);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::SHOW_HISTORY);
    ui.wait_for(cx, &last).await;
    ui.wait(cx, |window, _| {
        window.within("history-list").try_find("scrollbar").is_some()
    })
    .await;
    let list = ui.area(cx, "history-list");
    let bar = bar_in(&ui, cx, "history-list").unwrap();
    assert_eq!(bar.right(), list.right());
    assert_eq!(bar.size.width, GUTTER);
    assert_eq!(bar.size.height, list.size.height);
    let row = ui.area(cx, &last);
    assert!(row.right() <= bar.left(), "{row:?} lies below {bar:?}");
}

#[gpui_kit::test]
async fn a_list_that_fits_takes_the_whole_width(cx: &mut TestAppContext) {
    let (repo, last) = with_history(2);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::SHOW_HISTORY);
    ui.wait_for(cx, &last).await;
    assert_eq!(bar_in(&ui, cx, "history-list"), None);
    // Less is left free than a scrollbar would take
    let (row, list) = (ui.area(cx, &last), ui.area(cx, "history-list"));
    assert!(list.right() - row.right() < GUTTER, "{row:?} in {list:?}");
}

/// Two places that scroll, with as many lines as wanted.
struct Lines {
    count: usize,
    scroll: gpui_kit::ScrollHandle,
}

impl Render for Lines {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let lines = |name: &'static str| {
            (0..self.count).map(move |ix| div().id((name, ix)).test_support().flex_none().h(px(20.)))
        };
        div()
            .size_full()
            .child(
                div().id("first").test_support().w(px(200.)).child(
                    v_flex()
                        .max_h(px(100.))
                        .border_1()
                        .scrolls_y()
                        .children(lines("area-line")),
                ),
            )
            .child(
                div()
                    .id("second")
                    .test_support()
                    .w(px(200.))
                    .h(px(100.))
                    .child(
                        div()
                            .id("page")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .children(lines("page-line")),
                    )
                    .scroll_gutter(&self.scroll),
            )
    }
}

#[gpui_kit::test]
async fn the_room_comes_and_goes_with_the_need_to_scroll(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let window = cx.add_window(|_, _| Lines {
        count: 3,
        scroll: gpui_kit::ScrollHandle::new(),
    });
    let handle = gpui_kit::AnyWindowHandle::from(window);
    for (count, needed) in [(3, false), (30, true), (4, false)] {
        window
            .update(cx, |lines, _, cx| {
                lines.count = count;
                cx.notify();
            })
            .unwrap();
        for (place, line) in [("first", "area-line"), ("second", "page-line")] {
            cx.wait_for(handle, TIMEOUT, |window, _| {
                window.within(place).try_find("scrollbar").is_some() == needed
            })
            .await;
            let (place, line, bar) = cx
                .update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    let within = window.within(place);
                    let bar = within.try_find("scrollbar").map(|bar| bar.bounds());
                    (
                        window.find(place).bounds(),
                        window.find((line, 0_usize)).bounds(),
                        bar,
                    )
                })
                .unwrap();
            match bar {
                Some(bar) => {
                    assert!(line.right() <= bar.left(), "{line:?} lies below {bar:?}");
                    assert!(bar.right() <= place.right(), "{bar:?} leaves {place:?}");
                }
                None => assert!(place.right() - line.right() <= px(1.), "{line:?} in {place:?}"),
            }
        }
    }
    drop(ui);
}

#[gpui_kit::test]
async fn diffs_leave_the_scrollbars_of_others_alone(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.show_lines(cx, "unstaged:one.txt").await;
    ui.act(cx, |_, cx| {
        assert_eq!(
            base::Theme::global(cx).scrollbar.mode(),
            Theme::global(cx).scrollbar_mode
        );
    });
}

#[gpui_kit::test]
async fn an_editor_keeps_its_text_off_both_scrollbars(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("long.txt", "1\n", "Base");
    repo.write("long.txt", format!("{}\n", "wide ".repeat(200)).repeat(200));
    let ui = Ui::repo(cx, &repo, false).await;
    ui.show_lines(cx, "unstaged:long.txt").await;
    ui.click(cx, "diff-edit");
    ui.wait_for(cx, "diff-editor").await;
    // The bars are there when the editor has made room at the right and at the bottom
    ui.wait(cx, |window, _| {
        let area = window.find("diff-editor").bounds();
        window.try_find("editor-text").is_some_and(|text| {
            let text = text.bounds();
            area.right() - text.right() == GUTTER && area.bottom() - text.bottom() == GUTTER
        })
    })
    .await;
}
