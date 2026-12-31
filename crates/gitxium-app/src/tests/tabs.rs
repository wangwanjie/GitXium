//! Order of the tabs: pinned ones, and moving them by keyboard and mouse.

use gpui_kit::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point};

use super::*;
use crate::{
    actions::{
        LastRefusal,
        registry::{self, Command},
        target::{Object, Target},
    },
    windows,
};

impl Ui {
    /// Runs a command of the menu of a tab.
    fn on_tab(&self, cx: &mut TestAppContext, command: &'static Command, repo: &TestRepo) {
        let target = Target::outside(Object::Project(repo.path().to_owned()));
        self.act(cx, |window, cx| {
            crate::actions::perform(command, Some(target), window, cx)
        });
    }

    fn front(&self, cx: &mut TestAppContext) -> PathBuf {
        let state = self.state(cx);
        self.act(cx, |_, cx| state.read(cx).path())
    }

    fn last_refusal(&self, cx: &mut TestAppContext) -> String {
        self.act(cx, |_, cx| {
            cx.try_global::<LastRefusal>()
                .map_or_else(String::new, |refusal| refusal.0.clone())
        })
    }
}

/// Three repositories in one window, the last one in front.
async fn three_tabs(cx: &mut TestAppContext) -> (Ui, [TestRepo; 3]) {
    let repos = [changed_repo(), changed_repo(), changed_repo()];
    let ui = Ui::repo(cx, &repos[0], true).await;
    ui.open_tab(cx, repos[1].path()).await;
    ui.open_tab(cx, repos[2].path()).await;
    (ui, repos)
}

fn paths<const N: usize>(repos: [&TestRepo; N]) -> Vec<PathBuf> {
    repos.iter().map(|repo| repo.path().to_owned()).collect()
}

#[gpui_kit::test]
async fn pinned_tabs_come_first_and_are_not_closed_by_accident(cx: &mut TestAppContext) {
    let (ui, [a, b, c]) = three_tabs(cx).await;
    ui.on_tab(cx, &registry::PIN_TAB, &b);
    assert_eq!(ui.tab_paths(cx), [paths([&b, &a, &c])]);
    ui.on_tab(cx, &registry::PIN_TAB, &c);
    assert_eq!(ui.tab_paths(cx), [paths([&b, &c, &a])]);
    // The same tab is still in front, and new ones go behind the pinned ones
    assert_eq!(ui.front(cx), c.path());
    // Smaller than the others, and without a button to close it
    ui.act(cx, |window, _| {
        let pinned = window.find(("tab", 0usize)).bounds().size.width;
        assert!(pinned < window.find(("tab", 2usize)).bounds().size.width);
        assert!(window.within(("tab", 0usize)).try_find("close-tab").is_none());
        assert!(window.within(("tab", 2usize)).try_find("close-tab").is_some());
    });

    ui.press(cx, primary!("w"));
    let reason = ui.last_refusal(cx);
    assert!(reason.contains("pinned"), "{reason}");
    ui.on_tab(cx, &registry::CLOSE_OTHERS, &a);
    ui.settle(cx).await;
    assert_eq!(ui.tab_paths(cx), [paths([&b, &c, &a])]);
    ui.on_tab(cx, &registry::CLOSE_OTHERS, &b);
    ui.wait(cx, |_, cx| windows::all(cx)[0].tabs.len() == 2).await;
    assert_eq!(ui.tab_paths(cx), [paths([&b, &c])]);

    // Unpinned, it is a tab like any other
    ui.on_tab(cx, &registry::PIN_TAB, &c);
    ui.on_tab(cx, &registry::CLOSE_PROJECT, &c);
    ui.wait(cx, |_, cx| windows::all(cx)[0].tabs.len() == 1).await;
    assert_eq!(ui.tab_paths(cx), [paths([&b])]);
}

#[gpui_kit::test]
async fn the_menu_names_what_pinning_does_now(cx: &mut TestAppContext) {
    let (ui, [a, b, c]) = three_tabs(cx).await;
    let label = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            let object = Object::Project(a.path().to_owned());
            registry::PIN_TAB.label_for(Some(&object), &ui.shell.read(cx).scene(cx))
        })
    };
    assert_eq!(label(&ui, cx), "Pin tab");
    ui.on_tab(cx, &registry::PIN_TAB, &a);
    assert_eq!(label(&ui, cx), "Unpin tab");
    ui.on_tab(cx, &registry::PIN_TAB, &b);
    ui.act(cx, |_, cx| {
        let scene = ui.shell.read(cx).scene(cx);
        let check = |command: &Command, repo: &TestRepo| {
            command.check(&scene, Some(&Object::Project(repo.path().to_owned())))
        };
        assert!(check(&registry::CLOSE_PROJECT, &a).is_err());
        assert!(check(&registry::CLOSE_OTHERS, &a).is_ok());
        // All the others are pinned, so there is nothing to close
        assert!(check(&registry::CLOSE_OTHERS, &c).is_err());
    });
}

#[gpui_kit::test]
async fn pinned_tabs_survive_a_restart_and_a_move(cx: &mut TestAppContext) {
    let (mut ui, [a, b, c]) = three_tabs(cx).await;
    ui.on_tab(cx, &registry::PIN_TAB, &c);
    ui.wait_saved(cx, |saved| {
        let tabs = saved.windows.first().map(|window| window.tabs.as_slice());
        tabs.is_some_and(|tabs| {
            tabs.len() == 3 && tabs[0].pinned && tabs[0].path == c.path() && !tabs[1].pinned
        })
    })
    .await;
    ui.restart(cx, Vec::new()).await;
    assert_eq!(ui.tab_paths(cx), [paths([&c, &a, &b])]);
    ui.wait_for(cx, "workspace").await;
    assert_eq!(ui.front(cx), c.path());

    ui.on_tab(cx, &registry::MOVE_TO_NEW_WINDOW, &c);
    ui.wait(cx, |_, cx| {
        windows::all(cx)
            .get(1)
            .is_some_and(|window| window.tabs.len() == 1)
    })
    .await;
    assert!(cx.update(|cx| windows::all(cx)[1].tabs[0].pinned));
    // Back among the others it is first again
    ui.look_at(cx, 1);
    ui.on_tab(cx, &registry::MOVE_TO_WINDOW, &c);
    ui.look_at(cx, 0);
    ui.wait_windows(cx, 1).await;
    assert_eq!(ui.tab_paths(cx), [paths([&c, &a, &b])]);
}

// ---- Order and dragging ----

/// The middle of a tab, moved a little to one side of it.
fn beside_tab(window: &Window, ix: usize, right: bool) -> Point<Pixels> {
    let bounds = window.find(("tab", ix)).bounds();
    bounds.center() + point(bounds.size.width * if right { 0.3 } else { -0.3 }, px(0.))
}

impl Ui {
    /// Drags a tab of this window to a point given in its coordinates.
    fn drag_tab(&self, cx: &mut TestAppContext, ix: usize, to: impl FnOnce(&Window) -> Point<Pixels>) {
        self.act(cx, |window, cx| {
            let from = window.find(("tab", ix)).bounds().center();
            let to = to(window);
            window.drag(from, to, cx);
        });
    }

    /// Makes this window so low that it covers nothing below its title bar.
    fn uncover(&self, cx: &mut TestAppContext) {
        cx.simulate_window_resize(self.handle, gpui_kit::size(px(1536.), px(28.)));
    }

    /// A point of another window in the coordinates of this one.
    fn seen_from_here(
        &self,
        cx: &mut TestAppContext,
        other: AnyWindowHandle,
        at: impl FnOnce(&Window) -> Point<Pixels>,
    ) -> Point<Pixels> {
        let there = cx
            .update_window(other, |_, window, cx| {
                window.render_frame(cx);
                window.bounds().origin + at(window)
            })
            .unwrap();
        self.act(cx, |window, _| there - window.bounds().origin)
    }
}

#[gpui_kit::test]
async fn tabs_are_reordered_by_keyboard_within_their_group(cx: &mut TestAppContext) {
    let (ui, [a, b, c]) = three_tabs(cx).await;
    ui.press(cx, "ctrl-shift-pageup");
    assert_eq!(ui.tab_paths(cx), [paths([&a, &c, &b])]);
    assert_eq!(ui.front(cx), c.path());
    ui.press(cx, "ctrl-shift-pagedown");
    assert_eq!(ui.tab_paths(cx), [paths([&a, &b, &c])]);
    ui.press(cx, "ctrl-shift-pagedown");
    let reason = ui.last_refusal(cx);
    assert!(reason.contains("already at this end"), "{reason}");
    // A pinned tab ends the way for the others
    ui.on_tab(cx, &registry::PIN_TAB, &a);
    ui.on_tab(cx, &registry::MOVE_TAB_LEFT, &b);
    ui.on_tab(cx, &registry::MOVE_TAB_RIGHT, &a);
    assert_eq!(ui.tab_paths(cx), [paths([&a, &b, &c])]);
}

#[gpui_kit::test]
async fn dragging_reorders_tabs_and_keeps_the_one_in_front(cx: &mut TestAppContext) {
    let (ui, [a, b, c]) = three_tabs(cx).await;
    ui.drag_tab(cx, 0, |window| beside_tab(window, 1, true));
    assert_eq!(ui.tab_paths(cx), [paths([&b, &a, &c])]);
    assert_eq!(ui.front(cx), c.path());
    ui.drag_tab(cx, 2, |window| beside_tab(window, 0, false));
    assert_eq!(ui.tab_paths(cx), [paths([&c, &b, &a])]);
    assert_eq!(ui.front(cx), c.path());
    // Back to its own place, or anywhere else in the window: nothing happens
    ui.drag_tab(cx, 0, |window| beside_tab(window, 1, false));
    ui.drag_tab(cx, 0, |_| point(px(600.), px(500.)));
    assert_eq!(ui.tab_paths(cx), [paths([&c, &b, &a])]);
    // Neither kind of tab gets among the other
    ui.on_tab(cx, &registry::PIN_TAB, &c);
    ui.drag_tab(cx, 0, |window| beside_tab(window, 2, true));
    ui.drag_tab(cx, 2, |window| beside_tab(window, 0, false));
    assert_eq!(ui.tab_paths(cx), [paths([&c, &a, &b])]);
    assert_eq!(ui.window_count(cx), 1);
}

#[gpui_kit::test]
async fn escape_ends_a_drag(cx: &mut TestAppContext) {
    let (ui, [a, b, c]) = three_tabs(cx).await;
    let send = |ui: &Ui, cx: &mut TestAppContext, event: PlatformInput| {
        ui.act(cx, |window, cx| {
            window.dispatch_event(event, cx);
        });
    };
    let (from, to) = ui.act(cx, |window, _| {
        (
            window.find(("tab", 0usize)).bounds().center(),
            beside_tab(window, 2, true),
        )
    });
    let pointer = |position, pressed_button| {
        PlatformInput::MouseMove(MouseMoveEvent {
            position,
            pressed_button,
            ..MouseMoveEvent::default()
        })
    };
    send(&ui, cx, pointer(from, None));
    send(
        &ui,
        cx,
        PlatformInput::MouseDown(MouseDownEvent {
            position: from,
            click_count: 1,
            ..MouseDownEvent::default()
        }),
    );
    for _ in 0..2 {
        send(&ui, cx, pointer(to, Some(MouseButton::Left)));
    }
    assert!(ui.act(cx, |_, cx| cx.has_active_drag()));
    ui.press(cx, "escape");
    assert!(!ui.act(cx, |_, cx| cx.has_active_drag()));
    send(
        &ui,
        cx,
        PlatformInput::MouseUp(MouseUpEvent {
            position: to,
            click_count: 1,
            ..MouseUpEvent::default()
        }),
    );
    assert_eq!(ui.tab_paths(cx), [paths([&a, &b, &c])]);
    // The next drag works as usual
    ui.drag_tab(cx, 0, |window| beside_tab(window, 2, true));
    assert_eq!(ui.tab_paths(cx), [paths([&b, &c, &a])]);
}

#[gpui_kit::test]
async fn a_tab_dragged_onto_another_window_brings_its_draft(cx: &mut TestAppContext) {
    let (a, b, c) = (changed_repo(), changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &c).await;
    let other = ui.handle;
    ui.look_at(cx, 0);
    ui.open_tab(cx, b.path()).await;
    ui.wait_for(cx, "change:two.txt").await;
    ui.click_in(cx, "change:two.txt", "include");
    ui.type_message(cx, "Half a thought");
    ui.act(cx, |window, _| window.activate_window());
    let state = ui.state(cx);

    ui.uncover(cx);
    // Before the tab that is there
    let to = ui.seen_from_here(cx, other, |window| beside_tab(window, 0, false));
    ui.drag_tab(cx, 1, |_| to);
    ui.wait(cx, |_, cx| windows::all(cx)[1].tabs.len() == 2).await;
    assert_eq!(ui.tab_paths(cx), [paths([&a]), paths([&b, &c])]);
    ui.look_at(cx, 1);
    ui.wait_for(cx, "change:two.txt").await;
    assert_eq!(ui.state(cx), state, "the repository was opened again");
    assert_eq!(ui.message(cx), "Half a thought");
    assert!(!ui.is_ticked(cx, "change:two.txt") && ui.is_ticked(cx, "change:one.txt"));

    // The last tab takes its window along
    ui.look_at(cx, 0);
    let to = ui.seen_from_here(cx, other, |window| beside_tab(window, 1, true));
    ui.drag_tab(cx, 0, |_| to);
    let last = ui.window_count(cx) - 1;
    ui.look_at(cx, last);
    ui.wait_windows(cx, 1).await;
    assert_eq!(ui.tab_paths(cx), [paths([&b, &c, &a])]);
}

#[gpui_kit::test]
async fn a_tab_dragged_out_gets_a_window_where_it_is_dropped(cx: &mut TestAppContext) {
    let (mut ui, [a, b, c]) = three_tabs(cx).await;
    ui.uncover(cx);
    let start = ui.act(cx, |window, _| window.bounds().origin);
    let to = point(px(400.), px(300.)) - start;
    ui.drag_tab(cx, 1, |_| to);
    ui.wait(cx, |_, cx| {
        windows::all(cx)
            .get(1)
            .is_some_and(|window| window.tabs.len() == 1)
    })
    .await;
    assert_eq!(ui.tab_paths(cx), [paths([&a, &c]), paths([&b])]);
    ui.look_at(cx, 1);
    ui.wait_for(cx, "workspace").await;
    let bounds = ui.act(cx, |window, _| window.bounds());
    assert_eq!(bounds.origin, point(px(280.), px(280.)));

    // Alone in its window it is there already
    let below = point(px(300.), bounds.size.height + px(100.));
    ui.drag_tab(cx, 0, |_| below);
    let reason = ui.last_refusal(cx);
    assert!(reason.contains("only tab"), "{reason}");
    ui.settle(cx).await;
    assert_eq!(ui.window_count(cx), 2);
}

#[gpui_kit::test]
async fn a_tab_that_has_to_stay_is_not_dragged_away(cx: &mut TestAppContext) {
    let (ui, [a, b, c]) = three_tabs(cx).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Being saved");
    ui.uncover(cx);
    ui.press(cx, primary!("enter"));
    ui.drag_tab(cx, 2, |_| point(px(300.), px(500.)));
    let reason = ui.last_refusal(cx);
    assert!(reason.contains("still saving"), "{reason}");
    ui.wait_subject(cx, &c, "Being saved").await;
    ui.settle(cx).await;
    assert_eq!(ui.tab_paths(cx), [paths([&a, &b, &c])]);
}

// ---- More tabs than fit ----

/// Left and right edge of a tab, and of what lies behind all tabs.
fn edges(ui: &Ui, cx: &mut TestAppContext, tab: usize) -> (f32, f32, f32) {
    ui.act(cx, |window, _| {
        let (tab, end) = (
            window.find(("tab", tab)).bounds(),
            window.find("new-tab").bounds().right(),
        );
        (tab.left().into(), tab.right().into(), end.into())
    })
}

#[gpui_kit::test]
async fn tabs_that_do_not_fit_can_be_scrolled(cx: &mut TestAppContext) {
    let repos: Vec<TestRepo> = (0..14).map(|_| TestRepo::new()).collect();
    let ui = Ui::repo(cx, &repos[0], false).await;
    for repo in &repos[1..] {
        ui.open_tab(cx, repo.path()).await;
    }
    let widths = |cx: &mut TestAppContext| -> Vec<f32> {
        ui.act(cx, |window, _| {
            let width = |tab: usize| window.find(("tab", tab)).bounds().size.width;
            (0..repos.len()).map(|tab| width(tab).into()).collect()
        })
    };
    // Wide enough for all of them
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(6000.), px(700.)));
    ui.rest(cx);
    let whole = widths(cx);
    cx.simulate_window_resize(ui.handle, crate::windows::MIN_SIZE);
    ui.settle(cx).await;
    ui.press(cx, "ctrl-tab");
    ui.press(cx, "ctrl-shift-tab");
    // A tab is followed until it has grown
    ui.rest(cx);
    // Names are not cut to make room, which is what scrolling is for
    assert_eq!(widths(cx), whole);

    // The tabs give way, not what is beside them, and the one in front is in view
    let last = repos.len() - 1;
    let (left, right, end) = edges(&ui, cx, last);
    let width = f32::from(crate::windows::MIN_SIZE.width);
    assert!(end < width, "the button ends at {end}");
    assert!(left > 0. && right < end, "{left} {right} {end}");
    let first = edges(&ui, cx, 0).0;

    // A plain wheel is enough, and both ends can be reached
    let wheel = |cx: &mut TestAppContext, y: f32| {
        ui.act(cx, |window, cx| {
            window.scroll("tabs", ScrollDelta::Pixels(point(px(0.), px(y))), cx);
        });
    };
    wheel(cx, 5000.);
    let start = edges(&ui, cx, 0).0;
    let home = ui.act(cx, |window, _| window.find("home-tab").bounds().right());
    assert!(start > first && start >= f32::from(home), "{first} {start}");
    wheel(cx, -5000.);
    let (back, right, _) = edges(&ui, cx, last);
    assert!(back > start && right < end, "{back} {right} {end}");
}
