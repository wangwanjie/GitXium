//! The menu bar and the palette in every situation of a repository.

use gitxium_core::model::Actor;
use gpui_kit::component::WindowExt as _;

use super::*;
use crate::actions::{
    menus::{Entry, resolve},
    registry::{self, Command},
};

/// The whole menu bar as it is now.
fn menus(ui: &Ui, cx: &mut TestAppContext) -> Vec<(String, Vec<Entry>)> {
    ui.act(cx, |window, cx| {
        let shell = ui.shell.read(cx);
        let now = resolve(&shell.scene(cx), cfg!(target_os = "macos"), &|kind| {
            shell.selection(kind, window, cx)
        });
        if cfg!(target_os = "macos") {
            // What the system shows must not lag behind
            assert_eq!(shell.system_menus(), now);
        }
        now
    })
}

fn find(entries: &[Entry], wanted: &Command) -> Option<(String, bool)> {
    entries.iter().find_map(|entry| match entry {
        Entry::Command {
            command,
            label,
            enabled,
            ..
        } if *command == wanted => Some((label.clone(), *enabled)),
        Entry::Group(_, entries) => find(entries, wanted),
        _ => None,
    })
}

impl Ui {
    pub(super) fn state_of(&self, cx: &mut TestAppContext, command: &Command) -> (String, bool) {
        let menus = menus(self, cx);
        let found = menus.iter().find_map(|(_, entries)| find(entries, command));
        found.unwrap_or_else(|| panic!("{command:?} is not in the menu bar"))
    }

    pub(super) fn enabled(&self, cx: &mut TestAppContext, command: &Command) -> bool {
        self.state_of(cx, command).1
    }

    /// The first Escape only clears what was typed.
    async fn close_palette(&self, cx: &mut TestAppContext) {
        self.press(cx, "escape");
        self.press(cx, "escape");
        assert!(!self.act(cx, |window, cx| window.has_active_dialog(cx)));
        // It fades out
        self.wait_gone(cx, "dialog").await;
    }

    /// Labels of the palette rows, with whether each can be chosen.
    fn rows(&self, cx: &mut TestAppContext) -> Vec<(String, bool)> {
        self.act(cx, |window, _| {
            use gpui_kit::component::IndexPath;
            (0..6)
                .flat_map(|section| (0..120).map(move |row| (section, row)))
                .filter_map(|(section, row)| {
                    let item = window.try_find(IndexPath::new(row).section(section))?;
                    Some((item.label()?.to_owned(), item.disabled() != Some(true)))
                })
                .collect()
        })
    }
}

#[gpui_kit::test]
async fn menus_without_a_repository_offer_only_what_works(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-open").await;
    for command in [
        &registry::OPEN,
        &registry::CLONE,
        &registry::SETTINGS,
        &registry::PALETTE,
    ] {
        assert!(ui.enabled(cx, command), "{command:?}");
    }
    for command in [
        &registry::SYNC,
        &registry::COMMIT,
        &registry::CHERRY_PICK,
        &registry::UNDO,
    ] {
        assert!(!ui.enabled(cx, command), "{command:?}");
    }
}

#[gpui_kit::test]
async fn menus_follow_the_state_of_the_repository(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("one.txt", "1\n", "First");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state.read(cx).status().is_some()
    })
    .await;
    // Clean, without an upstream
    assert!(!ui.enabled(cx, &registry::STASH));
    let (label, enabled) = ui.state_of(cx, &registry::PULL);
    assert!(!enabled && label.ends_with("has no upstream yet"), "{label}");
    assert!(ui.enabled(cx, &registry::CREATE_TAG));

    repo.write("one.txt", "2\n");
    ui.perform(cx, &registry::REFRESH);
    ui.wait_for(cx, "unstaged:one.txt").await;
    assert!(ui.enabled(cx, &registry::STASH) && ui.enabled(cx, &registry::STAGE_ALL));
    assert!(!ui.enabled(cx, &registry::UNSTAGE_ALL));

    // The number of files is part of the name, so that a menu says how much it touches
    ui.click(cx, "unstaged:one.txt");
    let (label, enabled) = ui.state_of(cx, &registry::STAGE_FILES);
    assert!(enabled && label.contains('1'), "{label}");

    repo.git(&["checkout", "-q", "--detach"]);
    ui.perform(cx, &registry::REFRESH);
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state
            .read(cx)
            .status()
            .is_some_and(|status| status.branch.is_none())
    })
    .await;
    assert!(!ui.enabled(cx, &registry::PUSH));
    assert!(ui.enabled(cx, &registry::CREATE_BRANCH));
}

#[gpui_kit::test]
async fn menus_name_conflicts_as_the_reason(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "ongoing").await;
    let (label, enabled) = ui.state_of(cx, &registry::CONTINUE);
    assert!(
        !enabled && label.contains("Resolve conflicts first: 1"),
        "{label}"
    );
    assert!(ui.enabled(cx, &registry::ABORT));
}

#[gpui_kit::test]
async fn menus_follow_language_mode_and_tab_at_once(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    assert!(ui.enabled(cx, &registry::STAGE_ALL));
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.simple = true);
    });
    assert!(!ui.enabled(cx, &registry::STAGE_ALL));
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.language = Some("zh-Hans".into()));
    });
    let titles: Vec<String> = menus(&ui, cx).into_iter().map(|(title, _)| title).collect();
    assert!(titles.contains(&"分支".to_owned()), "{titles:?}");
    ui.click(cx, "new-tab");
    assert!(!ui.enabled(cx, &registry::SYNC));
}

#[gpui_kit::test]
async fn the_window_menu_works_with_the_keyboard_alone(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.act(cx, |_, cx| {
        ui.shell.update(cx, |shell, cx| shell.use_own_menu_bar(cx));
    });
    let focus = ui.act(cx, |window, cx| window.focused(cx));
    ui.press(cx, "f10");
    ui.wait_for(cx, "popup-menu").await;
    // The first menu is "File"; one step to the right is "Edit", then "View"
    ui.menu_entry(cx, "Open");
    ui.press(cx, "right");
    ui.press(cx, "right");
    ui.menu_entry(cx, "Side-by-side diff");
    ui.press(cx, "left");
    ui.menu_entry(cx, "Select All");
    ui.press(cx, "right");
    ui.press(cx, "down");
    ui.press(cx, "down");
    ui.press(cx, "enter");
    assert_eq!(ui.page(cx), Page::History);
    ui.wait_gone(cx, "popup-menu").await;

    ui.press(cx, primary!("1"));
    ui.press(cx, "f10");
    ui.wait_for(cx, "popup-menu").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "popup-menu").await;
    assert_eq!(ui.act(cx, |window, cx| window.focused(cx)), focus);
}

#[gpui_kit::test]
async fn coming_to_the_front_does_not_open_the_window_menu(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |_, cx| {
        ui.shell.update(cx, |shell, cx| shell.use_own_menu_bar(cx));
    });
    let alt = |cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            window.dispatch_action(Box::new(crate::actions::AltAlone), cx)
        });
        cx.run_until_parked();
    };
    ui.act(cx, |window, cx| crate::windows::activate(window, cx));
    alt(cx);
    assert!(!ui.shows(cx, "popup-menu"));
    // The next one is the user's
    alt(cx);
    ui.wait_for(cx, "popup-menu").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "popup-menu").await;
}

#[gpui_kit::test]
async fn the_window_menu_leaves_room_for_the_tabs(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |_, cx| {
        ui.shell.update(cx, |shell, cx| shell.use_own_menu_bar(cx));
    });
    let has_titles =
        |cx: &mut TestAppContext| ui.act(cx, |window, _| window.try_find(("menu-title", 1usize)).is_some());
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(1600.), px(900.)));
    assert!(has_titles(cx));
    cx.simulate_window_resize(ui.handle, crate::windows::MIN_SIZE);
    assert!(!has_titles(cx));
    ui.act(cx, |window, _| {
        let (tab, strip) = (
            window.find(("tab", 0usize)).bounds(),
            window.find("tabs").bounds(),
        );
        assert!(tab.right() <= strip.right(), "{tab:?} {strip:?}");
    });
    // The titles come with the first menu and leave with the last
    ui.act(cx, |window, cx| window.click(("menu-title", 0usize), cx));
    ui.wait_for(cx, "popup-menu").await;
    assert!(has_titles(cx));
    ui.press(cx, "right");
    ui.menu_entry(cx, "Select All");
    ui.press(cx, "escape");
    ui.wait_gone(cx, "popup-menu").await;
    assert!(!has_titles(cx));
}

#[gpui_kit::test]
async fn text_commands_of_the_window_menu_act_on_the_text(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.act(cx, |_, cx| {
        ui.shell.update(cx, |shell, cx| shell.use_own_menu_bar(cx));
    });
    ui.press(cx, "f10");
    ui.press(cx, "right");
    assert!(!ui.menu_entry(cx, "Paste").1, "nothing to type into");
    ui.press(cx, "escape");
    ui.type_message(cx, "Copied text");
    ui.press(cx, "f10");
    ui.press(cx, "right");
    ui.choose(cx, "Select All");
    ui.press(cx, "f10");
    ui.press(cx, "right");
    ui.choose(cx, "Copy");
    assert_eq!(
        ui.act(cx, |_, cx| cx.read_from_clipboard()?.text()).as_deref(),
        Some("Copied text")
    );
}

#[gpui_kit::test]
async fn the_palette_finds_a_branch_beyond_two_thousand(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let mut packed = String::from("# pack-refs with: peeled fully-peeled sorted \n");
    for ix in 1..=2005 {
        packed += &format!("{head} refs/heads/topic-{ix:05}\n");
    }
    repo.write(".git/packed-refs", packed);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let refs = state.read(cx).refs.value.clone();
        refs.is_some_and(|refs| refs.refs.len() > 2005)
    })
    .await;
    ui.palette(cx, "topic");
    ui.wait(cx, |window, _| {
        let more = window.try_find("palette-more");
        more.is_some_and(|more| more.label().is_some_and(|label| label.starts_with("1905 more")))
    })
    .await;
    ui.close_palette(cx).await;
    ui.palette(cx, "topic-02001");
    ui.wait(cx, |window, _| {
        use gpui_kit::component::IndexPath;
        let row = window.try_find(IndexPath::new(0).section(0));
        row.is_some_and(|row| row.label() == Some("topic-02001"))
    })
    .await;
    ui.press(cx, "enter");
    ui.wait(cx, |_, _| {
        repo.git(&["symbolic-ref", "--short", "HEAD"]) == "topic-02001"
    })
    .await;
}

#[gpui_kit::test]
async fn the_palette_understands_intentions_in_every_language(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    for (language, query, expected) in [
        ("zh-Hans", "挑提交", "commit.cherry_pick"),
        ("zh-Hans", "cherry-pick", "commit.cherry_pick"),
        ("zh-Hans", "撤回", "repository.undo"),
        ("en", "stash", "repository.stash"),
        ("ja", "fetch", "repository.fetch"),
    ] {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.language = Some(language.into()));
        });
        let command = registry::ALL
            .iter()
            .find(|command| command.id == expected)
            .unwrap();
        ui.palette(cx, query);
        let label = command.label();
        let label = label.trim_end_matches('…');
        let rows = ui.rows(cx);
        assert!(
            rows.iter().any(|(row, _)| row.starts_with(label)),
            "{query}: no {label} in {rows:?}"
        );
        ui.close_palette(cx).await;
    }
}

#[gpui_kit::test]
async fn the_palette_asks_which_commit_instead_of_guessing(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let first = repo.git(&["rev-parse", "HEAD~"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state.read(cx).history.value.is_some()
    })
    .await;
    ui.palette(cx, "copy commit");
    ui.press(cx, "enter");
    assert_ne!(
        ui.act(cx, |_, cx| cx.read_from_clipboard().and_then(|item| item.text())),
        Some(repo.git(&["rev-parse", "HEAD"]))
    );
    ui.act(cx, |window, cx| window.input("First", cx));
    ui.wait(cx, |window, _| {
        use gpui_kit::component::IndexPath;
        let row = window.try_find(IndexPath::new(0).section(0));
        row.is_some_and(|row| row.label().is_some_and(|label| label.starts_with("First")))
            && window.try_find(IndexPath::new(1).section(0)).is_none()
    })
    .await;
    ui.press(cx, "enter");
    assert_eq!(ui.act(cx, |_, cx| cx.read_from_clipboard()?.text()), Some(first));
}

#[gpui_kit::test]
async fn the_palette_only_leads_to_professional_mode(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.palette(cx, "stage add index");
    let rows = ui.rows(cx);
    assert!(rows[0].0.starts_with("Switch to professional mode"), "{rows:?}");
    ui.press(cx, "enter");
    ui.wait_for(cx, "unstaged:one.txt").await;
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");
}

#[gpui_kit::test]
async fn repositories_of_the_same_name_show_their_folder(cx: &mut TestAppContext) {
    use crate::settings::RecentRepo;
    let recent = |path: &str| RecentRepo {
        path: path.into(),
        ..RecentRepo::default()
    };
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.recent = vec![recent("/work/app"), recent("/home/app"), recent("/work/site")];
    })
    .await;
    ui.palette(cx, "app —");
    let rows: Vec<String> = ui.rows(cx).into_iter().map(|(label, _)| label).collect();
    assert!(!rows.iter().any(|row| row == "app"), "{rows:?}");
    for name in ["app — /work", "app — /home"] {
        assert!(rows.iter().any(|row| row == name), "no {name} in {rows:?}");
    }
}

#[gpui_kit::test]
async fn undoing_the_work_of_an_agent_asks_first(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let agent = repo.repo.clone().with_actor(Actor::Agent);
    agent.stage(&[]).unwrap();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:one.txt").await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state
            .read(cx)
            .journal
            .value
            .as_ref()
            .is_some_and(|entries| !entries.is_empty())
    })
    .await;
    ui.perform(cx, &registry::UNDO);
    ui.wait_for(cx, "ok").await;
    assert_ne!(repo.git(&["diff", "--cached", "--name-only"]), "");
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| {
        repo.git(&["diff", "--cached", "--name-only"]).is_empty()
    })
    .await;
}
