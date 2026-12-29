//! A window that is closed and opened again looks as it did before.

use super::*;
use crate::{
    actions::registry,
    session::{Session, TabSession, WindowSession},
    views::luggage::TabView,
    windows,
};

/// With folders among the branches, a tag and a stash.
fn furnished() -> TestRepo {
    let repo = changed_repo();
    for name in ["topic/a", "topic/b", "other/a", "other/b"] {
        repo.git(&["branch", name]);
    }
    repo.git(&["tag", "v1"]);
    repo.write("one.txt", "put away\n");
    repo.git(&["stash", "push", "-q", "-m", "Put away"]);
    repo.write("one.txt", "changed again\n");
    repo
}

impl Ui {
    /// Closes the only window and brings it back, as a click on the icon in the Dock does.
    async fn close_and_reopen(&mut self, cx: &mut TestAppContext) {
        self.act(cx, |window, _| window.remove_window());
        cx.run_until_parked();
        assert!(cx.update(|cx| windows::all(cx).is_empty()));
        cx.update(|cx| windows::restore(Vec::new(), cx)).await;
        self.look_at(cx, 0);
    }

    fn holds(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.try_find(name).is_some())
    }

    fn view(&self, cx: &mut TestAppContext) -> TabView {
        self.act(cx, |_, cx| {
            self.shell.read(cx).workspace().unwrap().read(cx).view(cx)
        })
    }

    /// Starts with a tab that was left like this, and returns what was asked for and what is there.
    async fn begin_with(
        &mut self,
        cx: &mut TestAppContext,
        repo: &TestRepo,
        view: serde_json::Value,
    ) -> TabView {
        let view: TabView = serde_json::from_value(view).unwrap();
        self.settle(cx).await;
        let session = Session {
            windows: vec![WindowSession {
                tabs: vec![TabSession {
                    path: repo.path().to_owned(),
                    view: view.clone(),
                    ..TabSession::default()
                }],
                active: Some(0),
                ..WindowSession::default()
            }],
            ..Session::default()
        };
        let bytes = serde_json::to_vec(&session).unwrap();
        std::fs::write(self.config.path().join("session.json"), bytes).unwrap();
        self.restart(cx, Vec::new()).await;
        self.wait_for(cx, "workspace").await;
        self.settle(cx).await;
        view
    }
}

#[gpui_kit::test]
async fn the_sidebar_stays_folded_as_it_was(cx: &mut TestAppContext) {
    let repo = furnished();
    let mut ui = Ui::repo(cx, &repo, false).await;
    let (tag, folder, other) = ("refs/tags/v1", "folder:heads:topic/", "refs/heads/other/a");
    let branch = "refs/heads/topic/a";
    ui.wait_for(cx, branch).await;
    let stash = format!("stash:{}", repo.git(&["rev-parse", "stash@{0}"]));
    ui.wait_for(cx, &stash).await;
    assert!(!ui.holds(cx, tag), "tags are closed at first");
    ui.click(cx, "section:Tags");
    ui.click(cx, "section:Stashes");
    ui.click(cx, "section:Remotes");
    ui.click(cx, folder);
    ui.wait_for(cx, tag).await;
    ui.wait_gone(cx, branch).await;
    ui.wait_gone(cx, &stash).await;
    let before = ui.view(cx);

    ui.close_and_reopen(cx).await;
    ui.wait_for(cx, tag).await;
    ui.settle(cx).await;
    assert!(ui.holds(cx, folder) && ui.holds(cx, other));
    assert!(!ui.holds(cx, branch) && !ui.holds(cx, &stash));
    assert_eq!(ui.view(cx).sidebar, before.sidebar);

    // Also when it is closed right after a click, before the rows are worked out
    ui.act(cx, |window, cx| {
        window.click(id("section:Stashes"), cx);
    });
    ui.close_and_reopen(cx).await;
    ui.wait_for(cx, &stash).await;

    // And in another run
    ui.wait_saved(cx, |saved| {
        saved.windows.first().is_some_and(|window| {
            window
                .tabs
                .first()
                .is_some_and(|tab| tab.view.sidebar != before.sidebar)
        })
    })
    .await;
    ui.restart(cx, Vec::new()).await;
    ui.wait_for(cx, &stash).await;
    ui.wait_for(cx, tag).await;
    assert!(!ui.holds(cx, branch));
}

#[gpui_kit::test]
async fn everything_chosen_in_professional_mode_comes_back(cx: &mut TestAppContext) {
    let repo = furnished();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let file = repo.git(&["show", "--format=", "--name-only", "HEAD"]);
    let file = file.lines().next().unwrap();
    let mut ui = Ui::repo(cx, &repo, false).await;
    let wanted = ui
        .begin_with(
            cx,
            &repo,
            serde_json::json!({
                "page": "history",
                "commit": head,
                "commit_file": file,
                "file": "one.txt",
                "sidebar": {
                    "collapsed": ["branches", "stashes"],
                    "folded": true,
                    "toggled": ["heads:topic/"],
                    "query": "topic",
                },
                "over": {"path": file, "subject": {"blame": {"commit": null, "line": 1}}},
                "journal": {
                    "filter": {"by": "agent"}, "period": "week", "tasks": false, "tasks_period": "month",
                },
                "rescue": {"section": "worktrees", "commits": {"source": "reflog", "lost_only": false}},
                "hosting": {
                    "kind": "issues", "state": "closed", "search": "crash", "remote": "origin",
                    "chosen": {"issue": "7"}, "part": "files", "source": true,
                },
                "changes_diff": {"unfolded": true, "whitespace": "all"},
                "history_diff": {"unfolded": true, "whitespace": "amount"},
            }),
        )
        .await;
    assert_eq!(ui.view(cx), wanted);
    ui.wait_for(cx, "blame").await;
    // What is searched for can be seen, and taken away
    let query = ui.act(cx, |window, _| {
        window.find("sidebar-filter").value().map(ToString::to_string)
    });
    assert_eq!(query.as_deref(), Some("topic"));

    ui.close_and_reopen(cx).await;
    ui.wait_for(cx, "blame").await;
    ui.settle(cx).await;
    assert_eq!(ui.view(cx), wanted);
}

#[gpui_kit::test]
async fn everything_chosen_in_simple_mode_comes_back(cx: &mut TestAppContext) {
    let repo = furnished();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let file = repo.git(&["show", "--format=", "--name-only", "HEAD"]);
    let file = file.lines().next().unwrap();
    let mut ui = Ui::repo(cx, &repo, true).await;
    for version in [
        serde_json::json!({"changes": {"id": head, "file": file}}),
        serde_json::json!({"compared": {"id": head, "subject": "Some version"}}),
    ] {
        let wanted = ui
            .begin_with(
                cx,
                &repo,
                serde_json::json!({
                    "page": "history",
                    "file": "one.txt",
                    "closed_folders": ["src", "src/deep"],
                    "version": version,
                    "changes_diff": {"unfolded": true},
                    "history_diff": {"whitespace": "all"},
                    // Kept for the other mode, whose views were never made
                    "sidebar": {"collapsed": [], "folded": true},
                }),
            )
            .await;
        assert_eq!(ui.view(cx), wanted);
    }
}

#[gpui_kit::test]
async fn a_task_that_was_open_is_read_again(cx: &mut TestAppContext) {
    let repo = furnished();
    let mut ui = Ui::repo(cx, &repo, false).await;
    ui.begin_with(
        cx,
        &repo,
        serde_json::json!({"page": "journal", "journal": {"tasks": true}}),
    )
    .await;
    // Without the page being told that it is on screen, the list would never be read
    ui.wait_for(cx, "handover-view").await;
}

#[cfg(unix)]
#[gpui_kit::test]
async fn the_terminal_below_the_page_comes_back(cx: &mut TestAppContext) {
    let repo = furnished();
    let mut ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::TOGGLE_TERMINAL);
    ui.wait_for(cx, "terminal-screen").await;
    assert!(ui.view(cx).terminal_panel);
    ui.close_and_reopen(cx).await;
    ui.wait_for(cx, "terminal-screen").await;
    let view = ui.view(cx);
    assert!(view.terminal_panel && !view.terminal);
}

#[gpui_kit::test]
async fn a_repository_opened_anew_keeps_its_folds_but_not_its_search(cx: &mut TestAppContext) {
    let repo = furnished();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic/a").await;
    ui.click(cx, "section:Tags");
    ui.click(cx, "folder:heads:topic/");
    ui.wait_for(cx, "refs/tags/v1").await;
    let folds = ui.view(cx).sidebar;
    ui.click(cx, "sidebar-filter");
    ui.act(cx, |window, cx| window.input("v1", cx));
    ui.act(cx, |window, cx| {
        ui.shell.update(cx, |shell, cx| shell.close_active(window, cx));
    });
    ui.wait_gone(cx, "workspace").await;
    ui.open_tab(cx, repo.path()).await;
    ui.wait_for(cx, "refs/tags/v1").await;
    assert_eq!(ui.view(cx).sidebar, folds);
}

#[gpui_kit::test]
async fn the_home_page_is_still_searched(cx: &mut TestAppContext) {
    let mut ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-filter").await;
    ui.click(cx, "home-filter");
    ui.act(cx, |window, cx| window.input("website", cx));
    ui.close_and_reopen(cx).await;
    let filter = ui.act(cx, |_, cx| ui.shell.read(cx).home().read(cx).filter(cx));
    assert_eq!(filter, "website");
}

#[gpui_kit::test]
async fn sessions_of_earlier_versions_begin_as_before(_cx: &mut TestAppContext) {
    let view: TabView = serde_json::from_str(r#"{"page": "history"}"#).unwrap();
    assert_eq!(
        view,
        TabView {
            page: Page::History,
            ..TabView::default()
        }
    );
    let sidebar = serde_json::to_value(&view.sidebar).unwrap();
    assert_eq!(sidebar["collapsed"], serde_json::json!(["tags"]));
}

#[gpui_kit::test]
async fn a_dragged_divider_stays_where_it_was_put(cx: &mut TestAppContext) {
    let repo = furnished();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let mut ui = Ui::repo(cx, &repo, true).await;
    ui.begin_with(
        cx,
        &repo,
        serde_json::json!({"page": "history", "version": {"changes": {"id": head, "file": null}}}),
    )
    .await;
    ui.wait_for(cx, "commit-files-list").await;
    let edge = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            window.find("commit-files-list").bounds().top_right()
        })
    };
    let before = edge(&ui, cx);
    let grip = before + gpui_kit::point(px(0.), px(20.));
    ui.act(cx, |window, cx| {
        window.drag(grip, grip + gpui_kit::point(px(150.), px(0.)), cx);
    });
    ui.settle(cx).await;
    let after = edge(&ui, cx);
    assert!(after.x > before.x + px(100.), "{before:?} {after:?}");

    ui.close_and_reopen(cx).await;
    ui.wait_for(cx, "commit-files-list").await;
    ui.settle(cx).await;
    let again = edge(&ui, cx);
    assert!((again.x - after.x).abs() < px(3.), "{after:?} {again:?}");
}
