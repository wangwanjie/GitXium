//! What comes back after a restart, and what never reaches the disk.

use super::*;
use crate::{
    actions::registry,
    session::{self, Session, TabSession, WindowSession},
    windows,
};

impl Ui {
    pub(super) fn saved(&self) -> Session {
        let bytes = std::fs::read(self.config.path().join("session.json")).unwrap_or_default();
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    pub(super) async fn wait_saved(&self, cx: &mut TestAppContext, ready: impl Fn(&Session) -> bool) {
        self.wait(cx, |_, _| ready(&self.saved())).await;
    }

    /// The same without a window to look at.
    async fn wait_saved_after_closing(&self, cx: &mut TestAppContext, expected: &Session) {
        for _ in 0..200 {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
            if self.saved() == *expected {
                return;
            }
        }
        panic!("the session was not saved");
    }

    /// Ends the session without closing its windows one by one, and starts again from what is on disk.
    pub(super) async fn restart(&mut self, cx: &mut TestAppContext, paths: Vec<PathBuf>) {
        let dir = self.config.path().to_owned();
        let old: Vec<AnyWindowHandle> =
            cx.update(|cx| windows::all(cx).iter().map(|window| window.handle).collect());
        cx.update(|cx| cx.set_global(session::load(&dir, None).0));
        for handle in old {
            cx.update_window(handle, |_, window, _| window.remove_window())
                .unwrap();
        }
        // Closing them above belongs to the test, not to the session
        cx.update(|cx| {
            cx.set_global(session::load(&dir, None).0);
            windows::restore(paths, cx)
        })
        .await;
        let last = cx.update(|cx| windows::all(cx).len() - 1);
        self.look_at(cx, last);
    }
}

fn tab(repo: &TestRepo) -> TabSession {
    TabSession {
        path: repo.path().to_owned(),
        ..TabSession::default()
    }
}

fn write_session(ui: &tempfile::TempDir, session: &Session) {
    let bytes = serde_json::to_vec(session).unwrap();
    std::fs::write(ui.path().join("session.json"), bytes).unwrap();
}

#[gpui_kit::test]
async fn tabs_of_an_older_version_become_one_window(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.open_tabs = vec![a.path().to_owned(), b.path().to_owned()];
        settings.active_tab = 1;
    })
    .await;
    ui.wait_for(cx, "workspace").await;
    assert_eq!(ui.tab_paths(cx), [vec![a.path().to_owned(), b.path().to_owned()]]);
    let state = ui.state(cx);
    assert_eq!(ui.act(cx, |_, cx| state.read(cx).path()), b.path());
    ui.wait_saved(cx, |saved| {
        saved.windows.len() == 1 && saved.windows[0].tabs.len() == 2 && saved.windows[0].active == Some(1)
    })
    .await;
    // The settings give them up, so that they cannot come back later
    ui.wait(cx, |_, _| {
        let settings = std::fs::read_to_string(ui.config.path().join("settings.json")).unwrap();
        !settings.contains("open_tabs")
    })
    .await;
}

#[gpui_kit::test]
async fn windows_come_back_with_their_tabs_and_pages(cx: &mut TestAppContext) {
    let (a, b, c) = (changed_repo(), changed_repo(), changed_repo());
    let first = b.git(&["rev-parse", "HEAD~"]);
    let mut ui = Ui::repo(cx, &a, false).await;
    ui.open_beside(cx, &c).await;
    ui.open_tab(cx, b.path()).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &first).await;
    ui.click(cx, &first);
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        window.activate_window();
        state.update(cx, |state, cx| {
            state.set_widths(cx, |widths| widths.detail = Some(300.), |_| {});
        });
    });
    ui.wait_saved(cx, |saved| {
        let window = saved.windows.get(1);
        window.is_some_and(|window| {
            window.active == Some(1)
                && window.tabs[1].view.commit.as_ref() == Some(&first)
                && window.tabs[1].view.widths.detail == Some(300.)
        })
    })
    .await;
    let before = ui.tab_paths(cx);
    let places: Vec<_> = ui
        .saved()
        .windows
        .iter()
        .map(|window| window.place.clone())
        .collect();

    ui.restart(cx, Vec::new()).await;
    assert_eq!(ui.tab_paths(cx), before);
    ui.wait_for(cx, &first).await;
    assert_eq!(ui.page(cx), Page::History);
    let view = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            ui.shell.read(cx).workspace().unwrap().read(cx).view(cx)
        })
    };
    let shown = view(&ui, cx);
    assert_eq!((shown.commit, shown.widths.detail), (Some(first), Some(300.)));
    ui.wait_saved(cx, |saved| saved.windows.len() == 2).await;
    for (window, place) in ui.saved().windows.iter().zip(places) {
        let (now, then) = (window.place.as_ref().unwrap(), place.unwrap());
        assert_eq!((now.width, now.height), (then.width, then.height));
    }
}

#[gpui_kit::test]
async fn drafts_never_reach_the_disk(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Confidential plan");
    ui.act(cx, |window, cx| {
        ui.shell.update(cx, |shell, cx| shell.close_active(window, cx));
    });
    ui.wait_for(cx, "discard-and-close").await;
    ui.click(cx, "discard-and-close");
    ui.wait_saved(cx, |saved| !saved.closed.is_empty()).await;
    ui.wait(cx, |_, cx| settings(cx).recent.len() == 1).await;
    for entry in std::fs::read_dir(ui.config.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            assert!(!text.contains("Confidential"), "{}", path.display());
        }
    }
}

#[gpui_kit::test]
async fn closing_one_window_leaves_the_session_of_the_other(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &b).await;
    ui.wait_saved(cx, |saved| {
        saved.windows.len() == 2 && saved.windows[1].tabs.len() == 1
    })
    .await;
    ui.act(cx, |window, _| window.remove_window());
    ui.look_at(cx, 0);
    ui.wait_saved(cx, |saved| saved.windows.len() == 1).await;
    assert_eq!(ui.saved().windows[0].tabs[0].path, a.path());

    // It can be opened again with everything in it
    ui.perform(cx, &registry::REOPEN_TAB);
    ui.wait_windows(cx, 2).await;
    assert_eq!(
        ui.tab_paths(cx),
        [vec![a.path().to_owned()], vec![b.path().to_owned()]]
    );

    // Closed long before the other one, it was not meant to come back by itself
    let snapshot = |cx: &mut TestAppContext| cx.update(|cx| cx.global::<session::SessionStore>().snapshot());
    ui.look_at(cx, 0);
    ui.act(cx, |window, _| window.remove_window());
    cx.executor().advance_clock(Duration::from_secs(60));
    ui.look_at(cx, 0);
    ui.act(cx, |window, _| window.remove_window());
    let left = snapshot(cx);
    assert_eq!(left.windows.len(), 1);
    assert_eq!(left.windows[0].tabs[0].path, b.path());
    assert_eq!(left.closed.len(), 1);
}

#[gpui_kit::test]
async fn windows_closed_one_after_the_other_come_back_together(cx: &mut TestAppContext) {
    let (a, b, c) = (changed_repo(), changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &b).await;
    ui.open_beside(cx, &c).await;
    let close = |ui: &mut Ui, cx: &mut TestAppContext, ix: usize| {
        ui.look_at(cx, ix);
        ui.act(cx, |window, _| window.remove_window());
    };
    // This one was closed and opened again, which is not leaving
    close(&mut ui, cx, 1);
    ui.look_at(cx, 0);
    ui.perform(cx, &registry::REOPEN_TAB);
    ui.wait_windows(cx, 3).await;
    // Now they are A, C and B
    close(&mut ui, cx, 0);
    close(&mut ui, cx, 1);
    close(&mut ui, cx, 0);
    let left = cx.update(|cx| cx.global::<session::SessionStore>().snapshot());
    let shown: Vec<_> = left.windows.iter().map(|window| &window.tabs[0].path).collect();
    assert_eq!(shown, [a.path(), b.path(), c.path()]);
    assert_eq!(left.front, 2);
    // Listed only once, or opening the last closed one would show it twice
    assert!(left.closed.is_empty());
    ui.wait_saved_after_closing(cx, &left).await;

    // On macOS the application is still there, and its icon brings them back as well
    cx.update(|cx| windows::restore(Vec::new(), cx)).await;
    assert_eq!(
        ui.tab_paths(cx),
        [&a, &b, &c].map(|repo| vec![repo.path().to_owned()])
    );
}

#[gpui_kit::test]
async fn a_missing_folder_does_not_take_the_other_tabs_along(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    let gone = TabSession {
        path: a.sibling("gone"),
        ..tab(&a)
    };
    ui.wait_saved(cx, |saved| !saved.windows.is_empty()).await;
    ui.settle(cx).await;
    write_session(
        &ui.config,
        &Session {
            windows: vec![
                WindowSession {
                    tabs: vec![gone.clone(), tab(&a)],
                    active: Some(0),
                    ..WindowSession::default()
                },
                WindowSession {
                    // The same repository twice, as after a crash while a tab moved
                    tabs: vec![tab(&b), tab(&a)],
                    active: Some(0),
                    ..WindowSession::default()
                },
            ],
            ..Session::default()
        },
    );
    ui.restart(cx, Vec::new()).await;
    // The first window was in front, so it comes last. Its missing tab says so and can be tried again
    ui.wait(cx, |window, _| window.try_find(("open-error", 0usize)).is_some())
        .await;
    // The other tab gives way to the one that is open in the other window already
    ui.press(cx, "ctrl-tab");
    ui.wait(cx, |_, cx| windows::all(cx)[1].tabs.len() == 1).await;
    ui.look_at(cx, 0);
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace();
        workspace.is_some_and(|workspace| workspace.read(cx).state.read(cx).path() == a.path())
    })
    .await;
    assert_eq!(ui.tab_paths(cx)[0], [b.path().to_owned(), a.path().to_owned()]);
}

#[gpui_kit::test]
async fn a_path_from_the_command_line_opens_in_front(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.wait_saved(cx, |saved| {
        saved.windows.first().is_some_and(|window| window.tabs.len() == 1)
    })
    .await;
    ui.restart(cx, vec![b.path().to_owned()]).await;
    ui.wait_for(cx, "workspace").await;
    assert_eq!(ui.tab_paths(cx), [vec![a.path().to_owned(), b.path().to_owned()]]);
    let state = ui.state(cx);
    assert_eq!(ui.act(cx, |_, cx| state.read(cx).path()), b.path());
}

#[gpui_kit::test]
async fn starting_afresh_leaves_the_last_windows_to_be_reopened(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let mut ui = Ui::repo(cx, &repo, true).await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.restore_windows = false)
    });
    ui.wait_saved(cx, |session| {
        session.windows.iter().any(|window| window.tabs.len() == 1)
    })
    .await;
    ui.restart(cx, Vec::new()).await;
    ui.wait_for(cx, "home-open").await;
    assert_eq!(ui.tab_paths(cx), [Vec::<PathBuf>::new()]);
    ui.wait_saved(cx, |session| !session.closed.is_empty()).await;
}
