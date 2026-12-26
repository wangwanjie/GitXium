//! The tour, the page about the application, the ways to a terminal, and formatted texts.

use super::{preview::label, *};
use crate::actions::registry;

#[gpui_kit::test]
async fn whoever_is_new_is_shown_around_once(cx: &mut TestAppContext) {
    let ui = Ui::fresh(cx).await;
    ui.wait_for(cx, "guide").await;
    assert_eq!(
        ui.act(cx, |window, _| label(window, "guide-progress")),
        "Step 1 of 7"
    );
    // The first choices apply at once
    ui.act(cx, |window, cx| window.click(("setting-mode", 1usize), cx));
    assert!(!cx.update(|cx| settings(cx).simple));
    for step in 2..=7 {
        ui.click(cx, "guide-next");
        let progress = ui.act(cx, |window, _| label(window, "guide-progress"));
        assert_eq!(progress, format!("Step {step} of 7"));
    }
    ui.click(cx, "guide-back");
    ui.act(cx, |window, cx| window.click(("guide-step", 6usize), cx));
    ui.click(cx, "guide-next");
    ui.wait_gone(cx, "guide").await;
    assert!(!cx.update(|cx| cx.global_mut::<crate::settings::AppSettings>().take_new()));
}

#[gpui_kit::test]
async fn others_find_the_tour_and_leave_it_for_the_real_thing(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |_, _| {});
    assert!(ui.act(cx, |window, _| window.try_find("guide").is_none()));
    ui.perform(cx, &registry::GUIDE);
    ui.wait_for(cx, "guide").await;
    ui.press(cx, "right");
    assert_eq!(
        ui.act(cx, |window, _| label(window, "guide-progress")),
        "Step 2 of 7"
    );
    ui.act(cx, |window, cx| window.click(("guide-step", 4usize), cx));
    ui.act(cx, |window, cx| window.click(("guide-try", 0usize), cx));
    ui.wait_gone(cx, "guide").await;
    ui.wait(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).page == Page::Journal
    })
    .await;
}

#[gpui_kit::test]
async fn the_page_about_the_application_can_be_copied(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-open").await;
    ui.perform(cx, &registry::ABOUT);
    ui.wait_for(cx, "about").await;
    let version = env!("CARGO_PKG_VERSION");
    assert_eq!(
        ui.act(cx, |window, _| label(window, "about-version")),
        format!("Version {version}")
    );
    ui.click(cx, "about-copy");
    let copied = cx.read_from_clipboard().and_then(|item| item.text()).unwrap();
    assert!(
        copied.starts_with(&format!("GitXium {version}\nSystem: ")),
        "{copied}"
    );
}

#[cfg(unix)]
#[gpui_kit::test]
async fn the_toolbar_opens_and_hides_the_terminal(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "terminal").await;
    ui.click(cx, "terminal");
    ui.wait_for(cx, "terminal-panel").await;
    // Wherever the keyboard is
    ui.click(cx, "terminal");
    ui.wait_gone(cx, "terminal-panel").await;
}

#[gpui_kit::test]
async fn markdown_files_are_formatted_until_the_source_is_asked_for(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.write("a.md", "# Title\n\nSome *text*\n");
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:a.md").await;
    ui.click(cx, "change:a.md");
    ui.toggle_preview(cx);
    ui.wait_for(cx, "content-formatted").await;
    let has_lines = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            window.try_find(("content-line", 0usize)).is_some()
        })
    };
    assert!(!has_lines(&ui, cx));
    ui.click(cx, "content-source");
    ui.wait_gone(cx, "content-formatted").await;
    assert!(has_lines(&ui, cx));
    ui.click(cx, "content-source");
    ui.wait_for(cx, "content-formatted").await;
    // Any other file has lines and nothing to choose
    ui.press(cx, "down");
    ui.wait(cx, |window, _| {
        window.try_find(("content-line", 0usize)).is_some()
    })
    .await;
    assert!(ui.act(cx, |window, _| window.try_find("content-source").is_none()));
}
