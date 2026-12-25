//! Updating the application itself, against releases on this computer and a file that stands for the application.

use gitxium_core::{
    testing::{Answer, Asked, TestServer, updates as releases},
    update::install::Installation,
};

use super::*;
use crate::{actions::registry, desktop::Updates, updates};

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
    cx.update(|cx| updates::updater(cx).update(cx, |updater, cx| updater.check(cx)));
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
