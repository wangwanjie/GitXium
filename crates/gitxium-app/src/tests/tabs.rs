//! Order of the tabs: pinned ones, and moving them by keyboard and mouse.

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
