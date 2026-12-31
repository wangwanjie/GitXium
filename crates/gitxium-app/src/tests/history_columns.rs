//! The columns of the commit list: header, rows and handles share the same edges, wherever they are dragged.

use gpui_kit::{
    Bounds, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput,
    point,
};

use super::*;
use crate::state::history_layout::Column;

const NAMES: [(Column, &str, &str); 5] = [
    (Column::Graph, "graph", "commit-graph"),
    (Column::Subject, "subject", "commit-description"),
    (Column::Author, "author", "commit-author"),
    (Column::Date, "date", "commit-time"),
    (Column::Id, "id", "commit-sha"),
];

fn names(column: Column) -> (&'static str, &'static str) {
    let found = NAMES.iter().find(|(known, ..)| *known == column);
    found.map(|(_, title, cell)| (*title, *cell)).unwrap()
}

fn near(one: Pixels, other: Pixels) -> bool {
    (one - other).abs() <= px(1.)
}

impl Ui {
    fn on_screen(&self, cx: &mut TestAppContext) -> Vec<Column> {
        self.act(cx, |window, cx| {
            let mut shown: Vec<Column> = settings(cx)
                .history
                .shown()
                .iter()
                .map(|known| known.column)
                .collect();
            // The graph is not always there, and in a narrow list others stay away
            shown.retain(|column| {
                window
                    .try_find(id(format!("column:{}", names(*column).0)))
                    .is_some()
            });
            shown
        })
    }

    fn heading(&self, cx: &mut TestAppContext, column: Column) -> Bounds<Pixels> {
        self.bounds(cx, &format!("column:{}", names(column).0))
    }

    /// Titles stand above their cells, and each handle fills the gap between two titles.
    fn check_columns(&self, cx: &mut TestAppContext, row: &str, about: &str) {
        let shown = self.on_screen(cx);
        let header = self.bounds(cx, "history-header");
        let titles: Vec<_> = shown.iter().map(|column| self.heading(cx, *column)).collect();
        for (column, title) in shown.iter().zip(&titles) {
            let cell = self.act(cx, |window, _| {
                window.within(id(row.to_owned())).find(names(*column).1).bounds()
            });
            assert!(
                near(title.left(), cell.left()) && near(title.right(), cell.right()),
                "{about}: {column:?} {title:?} {cell:?}"
            );
        }
        for ix in 1..shown.len() {
            let handle = self.bounds(cx, &format!("column-edge:{}", names(shown[ix]).0));
            assert!(
                near(handle.left(), titles[ix - 1].right()) && near(handle.right(), titles[ix].left()),
                "{about}: {handle:?} between {titles:?}"
            );
        }
        let first = format!("column-edge:{}", names(shown[0]).0);
        self.act(cx, |window, _| {
            assert!(window.try_find(id(first)).is_none(), "{about}")
        });
        assert!(
            titles.last().unwrap().right() <= header.right(),
            "{about}: {titles:?} in {header:?}"
        );
    }

    /// Drags the handle on the left of a column step by step.
    fn drag_handle(&self, cx: &mut TestAppContext, column: Column, by: f32) {
        let handle = self
            .bounds(cx, &format!("column-edge:{}", names(column).0))
            .center();
        self.act(cx, |window, cx| {
            let mut send = |event: PlatformInput| {
                window.dispatch_event(event, cx);
                window.render_frame(cx);
            };
            send(PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Left,
                position: handle,
                modifiers: Modifiers::none(),
                click_count: 1,
                ..MouseDownEvent::default()
            }));
            for part in [0.3, 0.7, 1.] {
                send(PlatformInput::MouseMove(MouseMoveEvent {
                    position: point(handle.x + px(by * part), handle.y),
                    pressed_button: Some(MouseButton::Left),
                    modifiers: Modifiers::none(),
                }));
            }
            send(PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Left,
                position: point(handle.x + px(by), handle.y),
                modifiers: Modifiers::none(),
                click_count: 1,
            }));
        });
    }

    fn double_click_handle(&self, cx: &mut TestAppContext, column: Column) {
        let handle = self
            .bounds(cx, &format!("column-edge:{}", names(column).0))
            .center();
        self.act(cx, |window, cx| {
            for click_count in [1, 2] {
                for event in [
                    PlatformInput::MouseDown(MouseDownEvent {
                        button: MouseButton::Left,
                        position: handle,
                        modifiers: Modifiers::none(),
                        click_count,
                        ..MouseDownEvent::default()
                    }),
                    PlatformInput::MouseUp(MouseUpEvent {
                        button: MouseButton::Left,
                        position: handle,
                        modifiers: Modifiers::none(),
                        click_count,
                    }),
                ] {
                    window.dispatch_event(event, cx);
                    window.render_frame(cx);
                }
            }
        });
    }

    fn arrange(&self, cx: &mut TestAppContext, order: &[Column], hidden: &[Column]) {
        self.act(cx, |_, cx| {
            update_settings(cx, |settings| {
                let layout = &mut settings.history;
                *layout = Default::default();
                for (ix, column) in order.iter().enumerate() {
                    let at = layout.columns()[ix].column;
                    layout.place(*column, at);
                }
                for known in layout.columns() {
                    if known.shown == hidden.contains(&known.column) {
                        layout.toggle(known.column);
                    }
                }
            });
        });
        // Once more, as the width of the list is only known after a layout
        self.act(cx, |_, _| {});
    }
}

/// Three branches side by side, joined again further up.
fn woven() -> (TestRepo, String) {
    let repo = TestRepo::new();
    repo.commit("base.txt", "base\n", "Base");
    for name in ["one", "two", "three", "four"] {
        repo.git(&["switch", "-qc", name, "main"]);
        repo.commit(&format!("{name}.txt"), "1\n", name);
    }
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "one", "two", "three", "four"]);
    let last = repo.commit("last.txt", "last\n", "Last");
    (repo, last)
}

#[gpui_kit::test]
async fn handles_sit_on_the_boundaries_in_every_order(cx: &mut TestAppContext) {
    use Column::{Author, Date, Graph, Id, Subject};
    let (repo, last) = woven();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &last).await;
    for order in [
        [Graph, Subject, Author, Date, Id],
        [Id, Date, Subject, Graph, Author],
        [Author, Graph, Date, Id, Subject],
        [Subject, Id, Author, Graph, Date],
    ] {
        for hidden in [&[][..], &[Graph], &[Author, Id], &[Date]] {
            ui.arrange(cx, &order, hidden);
            let about = format!("{order:?} without {hidden:?}");
            ui.check_columns(cx, &last, &about);
            for column in ui.on_screen(cx).into_iter().skip(1) {
                let before: Vec<_> = ui
                    .on_screen(cx)
                    .into_iter()
                    .map(|known| (known, ui.heading(cx, known).left()))
                    .collect();
                ui.drag_handle(cx, column, 12.);
                for (known, left) in before {
                    // Nothing but the boundary moves, and that exactly as far as the pointer
                    let wanted = if known == column { left + px(12.) } else { left };
                    let now = ui.heading(cx, known).left();
                    assert!(
                        near(now, wanted),
                        "{about}, {column:?}: {known:?} {now:?} {wanted:?}"
                    );
                }
                ui.check_columns(cx, &last, &about);
            }
        }
    }
}

#[gpui_kit::test]
async fn the_space_between_time_and_sha_can_be_changed(cx: &mut TestAppContext) {
    let (repo, last) = woven();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &last).await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.history.toggle(Column::Id));
    });
    let (date, sha) = (ui.heading(cx, Column::Date), ui.heading(cx, Column::Id));
    ui.drag_handle(cx, Column::Id, 20.);
    assert!(near(ui.heading(cx, Column::Date).left(), date.left()));
    assert!(near(ui.heading(cx, Column::Id).left(), sha.left() + px(20.)));
    // Not further than the column can shrink
    ui.drag_handle(cx, Column::Id, 400.);
    ui.check_columns(cx, &last, "at the end");
    assert!(near(ui.heading(cx, Column::Id).right(), sha.right()));
    ui.double_click_handle(cx, Column::Id);
    assert!(near(ui.heading(cx, Column::Id).size.width, sha.size.width));
    ui.check_columns(cx, &last, "set back");

    // The graph goes back to what its lines need
    let graph = ui.heading(cx, Column::Graph).size.width;
    ui.drag_handle(cx, Column::Subject, 60.);
    assert!(near(ui.heading(cx, Column::Graph).size.width, graph + px(60.)));
    ui.double_click_handle(cx, Column::Subject);
    assert!(near(ui.heading(cx, Column::Graph).size.width, graph));
}

#[gpui_kit::test]
async fn columns_stay_together_in_a_narrow_window(cx: &mut TestAppContext) {
    let (repo, last) = woven();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &last).await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.history.toggle(Column::Id);
            settings.history.resize(Column::Author, 14.);
            settings.history.resize(Column::Graph, 12.);
        });
    });
    for width in [1600., 1100., 880.] {
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(width), px(560.)));
        ui.settle(cx).await;
        ui.act(cx, |_, _| {});
        ui.check_columns(cx, &last, &format!("{width} wide"));
        let message = ui.heading(cx, Column::Subject).size.width;
        assert!(message > px(120.), "{message:?} for the message at {width}");
        // What is stored does not change, so everything comes back with the room
        let stored = ui.act(cx, |_, cx| settings(cx).history.shown());
        assert_eq!((stored[0].width, stored[2].width), (12., 14.));
        for column in ui.on_screen(cx).into_iter().skip(1) {
            let left = ui.heading(cx, column).left();
            ui.drag_handle(cx, column, 8.);
            let moved = ui.heading(cx, column).left() - left;
            assert!(
                moved > px(-1.) && moved < px(9.),
                "{column:?} moved by {moved:?} at {width}"
            );
            ui.check_columns(cx, &last, &format!("{width} wide, {column:?} dragged"));
        }
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| {
                for (column, width) in [(Column::Graph, 12.), (Column::Author, 14.), (Column::Date, 5.8)] {
                    settings.history.resize(column, width);
                }
            });
        });
    }
}

#[gpui_kit::test]
async fn the_message_stays_readable_next_to_the_details(cx: &mut TestAppContext) {
    use crate::state::history_layout::DetailPlace;
    let (repo, last) = woven();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &last).await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.history.detail = DetailPlace::Right;
            settings.detail_width = 700.;
        });
    });
    ui.settle(cx).await;
    let all = ui.on_screen(cx);
    assert!(all.contains(&Column::Author) && all.contains(&Column::Date));
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(880.), px(560.)));
    // Once the details have slid in
    ui.wait(cx, |window, _| {
        window.find("history-header").bounds().size.width < px(400.)
    })
    .await;
    ui.act(cx, |_, _| {});
    ui.check_columns(cx, &last, "880 wide with details on the right");
    let message = ui.heading(cx, Column::Subject).size.width;
    let shown = ui.on_screen(cx);
    assert!(message > px(120.), "{message:?} beside {shown:?}");
    assert!(!shown.contains(&Column::Author), "{shown:?}");
    // Everything is back with the room, as nothing was stored
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(1536.), px(1000.)));
    ui.wait(cx, |window, _| {
        window.try_find("column:author").is_some() && window.try_find("column:date").is_some()
    })
    .await;
    assert_eq!(ui.on_screen(cx), all);
}

#[gpui_kit::test]
async fn the_graph_is_a_column_that_keeps_its_width_while_scrolling(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("base.txt", "base\n", "Base");
    for name in ["one", "two", "three", "four"] {
        repo.git(&["switch", "-qc", name, "main"]);
        repo.commit(&format!("{name}.txt"), "1\n", name);
    }
    repo.git(&["switch", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-edit", "one", "two", "three", "four"]);
    let wide = repo.git(&["rev-parse", "HEAD"]);
    for ix in 0..60 {
        repo.git(&["commit", "-q", "--allow-empty", "-m", &format!("Straight {ix}")]);
    }
    let last = repo.git(&["rev-parse", "HEAD"]);
    repo.write("base.txt", "changed\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.history(cx, &last).await;
    ui.wait_for(cx, "uncommitted").await;
    let width = |ui: &Ui, cx: &mut TestAppContext| ui.heading(cx, Column::Graph).size.width;
    let narrow = width(&ui, cx);
    // The row without a commit follows the same edges
    let label = ui.bounds(cx, "uncommitted-label");
    let title = ui.heading(cx, Column::Subject);
    assert!(near(label.left(), title.left()) && near(label.right(), title.right()));

    ui.click(cx, &last);
    ui.press(cx, "end");
    ui.wait_for(cx, &wide).await;
    ui.wait(cx, |window, _| {
        window.find(id("column:graph")).bounds().size.width > narrow + px(10.)
    })
    .await;
    let grown = width(&ui, cx);
    ui.press(cx, "home");
    ui.wait_for(cx, &last).await;
    assert_eq!(width(&ui, cx), grown, "it must not go back and forth");
    ui.check_columns(cx, &last, "after scrolling");

    // Lines between rows that are no neighbours would mean nothing
    ui.type_search(cx, "straight 5");
    ui.wait_gone(cx, "column:graph").await;
    ui.wait_for(cx, &repo.git(&["rev-parse", "HEAD~4"])).await;
    let found = repo.git(&["rev-parse", "HEAD~4"]);
    ui.check_columns(cx, &found, "filtered");
    ui.type_search(cx, "");
    ui.wait_for(cx, "column:graph").await;

    ui.choose_in(cx, "history-layout", "Graph").await;
    ui.wait_gone(cx, "column:graph").await;
    ui.check_columns(cx, &last, "without graph");
    let label = ui.bounds(cx, "uncommitted-label");
    assert!(near(label.left(), ui.heading(cx, Column::Subject).left()));
}
