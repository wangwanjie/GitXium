//! What moves, that it can be interrupted, and that nothing is drawn any more once it has arrived.

use gpui_kit::Modifiers;

use super::*;
use crate::{
    actions::registry,
    desktop::Motion,
    surface,
    views::settings_dialog::{self, Section},
};

impl Ui {
    /// Lets one frame pass, and returns how much asked for another one.
    fn frame(&self, cx: &mut TestAppContext, millis: u64) -> usize {
        cx.executor().advance_clock(Duration::from_millis(millis));
        let asked = cx
            .update_window(self.handle, |_, window, cx| window.simulate_next_frame(cx))
            .unwrap();
        cx.run_until_parked();
        self.act(cx, |_, _| {});
        asked
    }

    /// Lets everything arrive, and returns how many frames that took.
    pub(super) fn rest(&self, cx: &mut TestAppContext) -> usize {
        for frames in 0..200 {
            if self.frame(cx, 10) == 0 {
                return frames;
            }
        }
        panic!("never comes to rest");
    }

    fn width(&self, cx: &mut TestAppContext, tab: usize) -> f32 {
        self.act(cx, |window, _| {
            window.find(("tab", tab)).bounds().size.width.into()
        })
    }

    /// The left end of the fill, and of the tab it belongs to.
    fn mark_and_tab(&self, cx: &mut TestAppContext, tab: usize) -> (f32, f32) {
        self.act(cx, |window, cx| {
            let mark = self.shell.read(cx).tab_mark().unwrap();
            (
                mark.left().into(),
                window.find(("tab", tab)).bounds().left().into(),
            )
        })
    }
}

async fn two_tabs(cx: &mut TestAppContext, motion: Motion) -> (Ui, [TestRepo; 2]) {
    let repos = [changed_repo(), changed_repo()];
    let ui = Ui::open(cx, vec![repos[0].path().to_owned()], |settings| {
        settings.simple = false;
        settings.desktop.motion = motion;
    })
    .await;
    ui.wait_for(cx, "workspace").await;
    ui.open_tab(cx, repos[1].path()).await;
    ui.settle(cx).await;
    ui.rest(cx);
    (ui, repos)
}

#[gpui_kit::test]
async fn the_fill_of_the_open_tab_slides_and_turns_around(cx: &mut TestAppContext) {
    let (ui, _repos) = two_tabs(cx, Motion::Full).await;
    let (right, tab) = ui.mark_and_tab(cx, 1);
    assert!((right - tab).abs() <= 1., "{right} {tab}");
    ui.click(cx, "home-tab");
    // What was asked for is there at once, only the fill is on its way
    ui.act(cx, |_, cx| assert!(ui.shell.read(cx).workspace().is_none()));
    ui.frame(cx, 40);
    let (halfway, _) = ui.mark_and_tab(cx, 1);
    assert!(halfway < right, "{halfway} {right}");
    ui.act(cx, |window, cx| window.click(("tab", 1usize), cx));
    ui.rest(cx);
    let (back, tab) = ui.mark_and_tab(cx, 1);
    assert!((back - tab).abs() <= 1., "{back} {tab}");
}

#[gpui_kit::test]
async fn tabs_grow_into_their_place_and_leave_it_slowly(cx: &mut TestAppContext) {
    let (ui, repos) = two_tabs(cx, Motion::Full).await;
    let third = changed_repo();
    ui.open_tab(cx, third.path()).await;
    ui.settle(cx).await;
    ui.rest(cx);
    let full = ui.width(cx, 2);
    assert!(full >= 60., "{full}");
    let left = |cx: &mut TestAppContext, tab: usize| {
        ui.act(cx, |window, _| {
            f32::from(window.find(("tab", tab)).bounds().left())
        })
    };
    let (second, last) = (left(cx, 1), left(cx, 2));
    let path = repos[1].path().to_owned();
    ui.act(cx, |window, cx| {
        ui.shell
            .clone()
            .update(cx, |shell, cx| shell.close_path(&path, window, cx));
    });
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 2)
        .await;
    let moving = left(cx, 1);
    assert!(
        moving > second && moving <= last + 0.5,
        "{second} {moving} {last}"
    );
    ui.rest(cx);
    assert!((left(cx, 1) - second).abs() < 0.5);
}

#[gpui_kit::test]
async fn without_animations_everything_is_in_place_at_once(cx: &mut TestAppContext) {
    let (ui, _repos) = two_tabs(cx, Motion::Reduced).await;
    ui.act(cx, |window, cx| window.click(("tab", 0usize), cx));
    let (mark, tab) = ui.mark_and_tab(cx, 0);
    assert!((mark - tab).abs() <= 1., "{mark} {tab}");
    assert_eq!(ui.rest(cx), 0);
    ui.click(cx, "home-tab");
    assert_eq!(ui.rest(cx), 0);
}

#[gpui_kit::test]
async fn pages_fade_in_and_then_nothing_is_drawn(cx: &mut TestAppContext) {
    let (ui, _repos) = two_tabs(cx, Motion::Full).await;
    ui.press(cx, primary!("2"));
    ui.settle(cx).await;
    assert_eq!(ui.page(cx), Page::History);
    ui.rest(cx);
    for _ in 0..5 {
        assert_eq!(ui.frame(cx, 100), 0);
    }
}

#[gpui_kit::test]
async fn the_highlight_of_a_list_rests_with_the_pointer(cx: &mut TestAppContext) {
    let (ui, _repos) = two_tabs(cx, Motion::Full).await;
    ui.wait_for(cx, "unstaged:two.txt").await;
    ui.rest(cx);
    for name in ["unstaged:one.txt", "unstaged:two.txt"] {
        ui.act(cx, |window, cx| window.hover(id(name), cx));
        ui.rest(cx);
    }
    // Moving within a row draws nothing
    let within = ui.act(cx, |window, _| {
        window.find(id("unstaged:two.txt")).bounds().center() + point(px(3.), px(1.))
    });
    cx.update_window(ui.handle, |_, window, cx| {
        let event = gpui_kit::MouseMoveEvent {
            position: within,
            pressed_button: None,
            modifiers: Modifiers::none(),
        };
        window.dispatch_event(gpui_kit::PlatformInput::MouseMove(event), cx);
    })
    .unwrap();
    assert_eq!(ui.rest(cx), 0);
}

#[gpui_kit::test]
async fn dialogs_come_and_go_within_the_time_of_a_panel(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| settings.desktop.motion = Motion::Full).await;
    ui.wait_for(cx, "home-open").await;
    ui.rest(cx);
    ui.perform(cx, &registry::SETTINGS);
    ui.wait_for(cx, "settings-page").await;
    ui.rest(cx);
    ui.press(cx, "escape");
    for _ in 0..24 {
        ui.frame(cx, 10);
    }
    ui.act(cx, |window, _| {
        assert!(window.try_find("settings-page").is_none())
    });
}

#[gpui_kit::test]
async fn the_transparency_applies_while_it_is_chosen(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let transparency = |cx: &mut TestAppContext| cx.update(|cx| settings(cx).desktop.transparency);
    let sheet = |cx: &mut TestAppContext| cx.update(|cx| surface::sheet_opacity(cx));
    if !surface::CAN_BLUR {
        assert_eq!(sheet(cx), 1.);
        return;
    }
    let before = sheet(cx);
    assert!(before < 1.);
    ui.act(cx, |window, cx| {
        settings_dialog::open(Section::Appearance, window, cx)
    });
    ui.wait_for(cx, "setting-transparency").await;
    // Within reach of the pointer
    ui.act(cx, |window, cx| {
        let below = window.find("setting-transparency").bounds().top() - px(500.);
        window.scroll("settings-page", ScrollDelta::Pixels(point(px(0.), -below)), cx)
    });
    ui.act(cx, |window, cx| {
        window.click_at("setting-transparency", point(px(140.), px(10.)), cx)
    });
    let chosen = transparency(cx);
    assert!(chosen > 80., "{chosen}");
    assert!(sheet(cx) < before);
    ui.act(cx, |window, cx| {
        window.click_at("setting-transparency", point(px(2.), px(10.)), cx)
    });
    assert!(transparency(cx) < 5.);
    assert!(sheet(cx) > before);

    // The system has the last word
    cx.update(|cx| surface::reduce(true, cx));
    assert!(!cx.update(|cx| surface::is_frosted(cx)));
    assert_eq!(sheet(cx), 1.);
    cx.update(|cx| surface::reduce(false, cx));
    assert!(cx.update(|cx| surface::is_frosted(cx)));
}

#[gpui_kit::test]
async fn a_new_tab_is_in_view_once_it_has_grown(cx: &mut TestAppContext) {
    let (ui, _repos) = two_tabs(cx, Motion::Full).await;
    cx.simulate_window_resize(ui.handle, crate::windows::MIN_SIZE);
    let more: Vec<TestRepo> = (0..10).map(|_| TestRepo::new()).collect();
    for repo in &more {
        ui.open_tab(cx, repo.path()).await;
    }
    ui.settle(cx).await;
    ui.rest(cx);
    ui.act(cx, |window, _| {
        let (tab, strip) = (
            window.find(("tab", 11usize)).bounds(),
            window.find("tabs").bounds(),
        );
        assert!(tab.right() <= strip.right() + px(0.5), "{tab:?} {strip:?}");
        assert!(window.find(("tab", 0usize)).bounds().left() < strip.left());
    });
}
