//! Updating the application itself, against releases on this computer and a file that stands for the application.

use gitxium_core::{
    testing::{Answer, Asked, TestServer, updates as releases},
    update::install::Installation,
};

use super::*;
use crate::{
    actions::registry,
    desktop::{Motion, Updates},
    updates,
};

struct Installed {
    server: TestServer,
    folder: TempDir,
}

impl Installed {
    /// An installation from a package, or one that cannot update itself.
    fn new(cx: &mut TestAppContext, packaged: bool, answer: fn(&Asked) -> Answer) -> Self {
        let this = Self {
            server: TestServer::start(answer),
            folder: tempfile::tempdir().unwrap(),
        };
        std::fs::write(this.program(), "old").unwrap();
        let installation = packaged.then(|| Installation::for_tests(&this.program()));
        cx.update(|cx| {
            updates::updater(cx).update(cx, |updater, _| {
                updater.pretend(releases::source(&this.server), installation);
            });
        });
        this
    }

    fn program(&self) -> PathBuf {
        self.folder.path().join("GitXium.AppImage")
    }

    fn content(&self) -> String {
        std::fs::read_to_string(self.program()).unwrap()
    }
}

fn look(cx: &mut TestAppContext) {
    cx.update(|cx| updates::updater(cx).update(cx, |updater, cx| updater.check(false, cx)));
}

fn state(ui: &Ui, cx: &mut TestAppContext) -> String {
    ui.act(cx, |window, _| {
        window.find("update-state").label().unwrap().to_string()
    })
}

#[gpui_kit::test]
async fn an_update_arrives_by_itself_and_is_installed_with_a_restart(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let app = Installed::new(cx, true, releases::answer);
    let restarted = cx.expect_restart();
    look(cx);
    ui.wait_for(cx, "notice-update").await;
    // Nothing happens to the application before the user agrees
    assert_eq!(app.content(), "old");
    ui.click(cx, "notice-update");
    let (path, _) = restarted.await.unwrap();
    assert_eq!(path, Some(app.program()));
    assert_eq!(app.content(), releases::PACKAGE);
}

#[gpui_kit::test]
async fn what_is_not_saved_is_asked_about_before_updating(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let app = Installed::new(cx, true, releases::answer);
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Not saved yet");
    look(cx);
    ui.wait_for(cx, "notice-update").await;
    ui.click(cx, "notice-update");
    ui.wait_for(cx, "discard-and-close").await;
    ui.click(cx, "keep-open");
    ui.wait_gone(cx, "closing").await;
    assert_eq!(app.content(), "old");

    // The download is still there, and nothing is fetched twice
    let restarted = cx.expect_restart();
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-install").await;
    ui.click(cx, "update-install");
    ui.wait_for(cx, "discard-and-close").await;
    ui.click(cx, "discard-and-close");
    // Not asked again about the same message once the new version is in place
    assert_eq!(restarted.await.unwrap().0, Some(app.program()));
    assert_eq!(app.content(), releases::PACKAGE);
    let asked = app.server.asked();
    assert_eq!(
        asked
            .iter()
            .filter(|asked| asked.path.ends_with(".AppImage"))
            .count(),
        1
    );
}

#[gpui_kit::test]
async fn whoever_only_wants_to_be_told_downloads_from_the_dialog(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.desktop.updates = Updates::Notify
    })
    .await;
    let app = Installed::new(cx, true, releases::answer);
    look(cx);
    ui.wait_for(cx, "notice-update").await;
    let packages = |app: &Installed| {
        let asked = app.server.asked();
        asked
            .iter()
            .filter(|asked| asked.path.ends_with(".AppImage"))
            .count()
    };
    assert_eq!(packages(&app), 0);
    ui.click(cx, "notice-update");
    ui.wait_for(cx, "update-download").await;
    assert_eq!(state(&ui, cx), "Version 9.0.0 is available.");
    ui.click(cx, "update-download");
    ui.wait_for(cx, "update-install").await;
    assert_eq!(packages(&app), 1);
    assert_eq!(app.content(), "old");
}

#[gpui_kit::test]
async fn an_installation_that_cannot_update_itself_leads_to_the_page(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let app = Installed::new(cx, false, releases::answer);
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-page").await;
    ui.click(cx, "update-page");
    assert_eq!(cx.opened_url(), Some(format!("{}/tag/v9.0.0", app.server.url)));
}

#[gpui_kit::test]
async fn a_failure_is_explained_and_leaves_the_application_alone(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let app = Installed::new(cx, true, |asked| {
        if asked.path.ends_with(".AppImage") {
            return Answer::new(200, "something else!\n");
        }
        releases::answer(asked)
    });
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-page").await;
    assert!(state(&ui, cx).contains("did not pass the security check"));
    assert_eq!(app.content(), "old");
    ui.click(cx, "update-check");
    ui.wait_for(cx, "update-page").await;
}

#[gpui_kit::test]
async fn nothing_is_looked_for_once_updates_are_off(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| settings.desktop.updates = Updates::Off).await;
    let app = Installed::new(cx, true, releases::answer);
    cx.update(updates::start);
    cx.executor().advance_clock(Duration::from_secs(60));
    cx.run_until_parked();
    assert!(app.server.asked().is_empty());
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.updates = Updates::Download);
    });
    cx.executor().advance_clock(Duration::from_secs(6 * 60 * 60));
    ui.wait_for(cx, "notice-update").await;
}

fn notices(ui: &Ui, cx: &mut TestAppContext) -> bool {
    ui.act(cx, |window, _| window.try_find("notice-update").is_some())
}

#[gpui_kit::test]
async fn what_is_new_is_shown_before_deciding(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let app = Installed::new(cx, true, releases::answer);
    look(cx);
    ui.wait_for(cx, "notice-news").await;
    // It slides in
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    ui.click(cx, "notice-news");
    ui.wait_for(cx, "update-notes").await;
    ui.wait_for(cx, "update-install").await;
    ui.click(cx, "update-news");
    assert_eq!(cx.opened_url(), Some(format!("{}/tag/v9.0.0", app.server.url)));
    assert_eq!(app.content(), "old");
}

#[gpui_kit::test]
async fn a_skipped_version_is_only_shown_to_whoever_asks(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.desktop.updates = Updates::Notify
    })
    .await;
    let _app = Installed::new(cx, true, releases::answer);
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-skip").await;
    ui.click(cx, "update-skip");
    ui.wait_gone(cx, "updates").await;
    let skipped = |cx: &mut TestAppContext| cx.update(|cx| settings(cx).desktop.skipped_update.clone());
    assert_eq!(skipped(cx).as_deref(), Some("9.0.0"));

    look(cx);
    ui.wait(cx, |_, cx| {
        matches!(updates::updater(cx).read(cx).stage, updates::Stage::Available(_))
    })
    .await;
    cx.run_until_parked();
    assert!(!notices(&ui, cx));

    // Whoever looks finds it, and downloading it ends the skipping
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-download").await;
    ui.act(cx, |window, _| assert!(window.try_find("update-skip").is_none()));
    ui.click(cx, "update-download");
    ui.wait_for(cx, "update-install").await;
    assert_eq!(skipped(cx), None);
}

#[gpui_kit::test]
async fn an_update_that_was_put_off_is_mentioned_a_day_later(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let _app = Installed::new(cx, true, releases::answer);
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-later").await;
    ui.wait_for(cx, "update-install").await;
    ui.click(cx, "update-later");
    ui.wait_gone(cx, "updates").await;
    cx.executor().advance_clock(Duration::from_secs(23 * 60 * 60));
    cx.run_until_parked();
    assert!(!notices(&ui, cx));
    cx.executor().advance_clock(Duration::from_secs(60 * 60));
    ui.wait_for(cx, "notice-update").await;
}

#[gpui_kit::test]
async fn the_dialog_decides_about_later_downloads_and_remembers_the_look(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let _app = Installed::new(cx, true, releases::answer);
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-install").await;
    ui.click(cx, "update-automatic");
    cx.update(|cx| {
        assert_eq!(settings(cx).desktop.updates, Updates::Notify);
        assert!(settings(cx).desktop.updates_checked.is_some());
    });
    ui.click(cx, "update-automatic");
    cx.update(|cx| assert_eq!(settings(cx).desktop.updates, Updates::Download));
}

#[gpui_kit::test]
async fn the_dialog_can_be_resized_and_keeps_its_size(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.desktop.motion = Motion::Reduced;
    })
    .await;
    let _app = Installed::new(cx, true, releases::answer);
    let resize = |cx: &mut TestAppContext, width: f32, height: f32| {
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(width), px(height)));
        ui.act(cx, |_, _| {});
    };
    resize(cx, 1280., 900.);
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-install").await;
    let drag = |cx: &mut TestAppContext, edge: &str, x: f32, y: f32| {
        let from = ui.area(cx, edge).center();
        ui.act(cx, |window, cx| window.drag(from, from + point(px(x), px(y)), cx));
        ui.act(cx, |_, _| {});
        let to = ui.area(cx, edge).center();
        (f32::from(to.x - from.x), f32::from(to.y - from.y))
    };
    let near = |moved: (f32, f32), wanted: (f32, f32)| {
        let is_near = (moved.0 - wanted.0).abs() < 3. && (moved.1 - wanted.1).abs() < 3.;
        assert!(is_near, "{moved:?} {wanted:?}");
    };
    let usual = ui.area(cx, "updates").size;
    // The edge stays below the pointer although the dialog is centered
    // Only sideways, as wider text takes fewer lines
    let right = drag(cx, "update-edge-right", 60., 0.);
    near((right.0, 0.), (60., 0.));
    let left = drag(cx, "update-edge-left", -40., 0.);
    near((left.0, 0.), (-40., 0.));
    near(drag(cx, "update-edge-bottom", 0., 70.), (0., 70.));
    near(drag(cx, "update-corner-right", 20., 30.), (20., 30.));
    near(drag(cx, "update-corner-left", 10., -20.), (10., -20.));
    let chosen = ui.area(cx, "updates").size;
    assert!(
        (chosen.width - usual.width - px(220.)).abs() < px(3.),
        "{chosen:?}"
    );
    assert!(chosen.height > usual.height, "{usual:?} {chosen:?}");

    ui.click(cx, "update-later");
    ui.wait_gone(cx, "updates").await;
    ui.perform(cx, &registry::CHECK_UPDATES);
    ui.wait_for(cx, "update-install").await;
    assert_eq!(ui.area(cx, "updates").size, chosen);

    // However far it is pulled and however small the window gets, everything stays within reach
    for (width, height) in [(1280., 900.), (880., 560.)] {
        resize(cx, width, height);
        for pull in [3000., -3000.] {
            drag(cx, "update-corner-right", pull, pull);
            let notes = ui.area(cx, "update-notes");
            assert!(notes.size.height > px(60.), "{pull} {notes:?}");
            let (skip, install) = (ui.area(cx, "update-skip"), ui.area(cx, "update-install"));
            assert!(skip.right() < install.left(), "{pull} {skip:?} {install:?}");
            let whole = ui.area(cx, "updates");
            assert!(whole.left() > px(0.) && whole.right() < px(width), "{whole:?}");
            assert!(whole.bottom() <= px(height), "{pull} {whole:?}");
            assert!(install.bottom() < whole.bottom(), "{pull} {install:?}");
        }
    }

    resize(cx, 1280., 900.);
    ui.double_click_on(cx, "update-corner-right");
    assert_eq!(ui.area(cx, "updates").size, usual);
    cx.update(|cx| {
        assert_eq!(settings(cx).desktop.updates_width, None);
        assert_eq!(settings(cx).desktop.updates_height, None);
    });
}

#[test]
fn the_version_in_use_has_notes_of_its_own() {
    let changelog = include_str!("../../../../CHANGELOG.md");
    let version = env!("CARGO_PKG_VERSION").parse().unwrap();
    assert!(gitxium_core::update::note_in(changelog, &version).is_some());
}
