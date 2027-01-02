//! Keys belong to what has the focus: text, a control, a list or a dialog, and never to two of them.

use gpui_kit::{InputEvent as _, KeyDownEvent, KeyUpEvent, component::WindowExt as _};

use super::*;
use crate::{
    actions::{keymap, registry},
    settings::SpaceKey,
};

pub(super) fn staged(repo: &TestRepo) -> String {
    repo.git(&["diff", "--cached", "--name-only"])
}

impl Ui {
    /// The key again while it is still down, as the system repeats it.
    fn hold(&self, cx: &mut TestAppContext, key: &str) {
        self.act(cx, |window, cx| {
            let event = KeyDownEvent {
                keystroke: keymap::parse(key).unwrap(),
                is_held: true,
                prefer_character_input: false,
            };
            for _ in 0..3 {
                window.dispatch_event(event.clone().to_platform_input(), cx);
            }
        });
    }

    pub(super) fn message(&self, cx: &mut TestAppContext) -> String {
        self.act(cx, |_, cx| {
            self.shell
                .read(cx)
                .workspace()
                .unwrap()
                .read(cx)
                .commit_message(cx)
        })
    }

    fn press_down(&self, cx: &mut TestAppContext, key: &str) {
        self.act(cx, |window, cx| {
            let event = KeyDownEvent {
                keystroke: keymap::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            window.dispatch_event(event.to_platform_input(), cx);
        });
    }

    fn release(&self, cx: &mut TestAppContext, key: &str) {
        self.act(cx, |window, cx| {
            let keystroke = keymap::parse(key).unwrap();
            window.dispatch_event(KeyUpEvent { keystroke }.to_platform_input(), cx);
        });
    }

    pub(super) fn shows(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.try_find(name).is_some())
    }

    pub(super) fn selected(&self, cx: &mut TestAppContext, rows: &[&str]) -> Vec<String> {
        let mut selected = Vec::new();
        for row in rows {
            let name = id((*row).to_owned());
            if self.act(cx, |window, _| {
                window.try_find(name).and_then(|row| row.selected()) == Some(true)
            }) {
                selected.push((*row).to_owned());
            }
        }
        selected
    }

    pub(super) fn has_dialog(&self, cx: &mut TestAppContext) -> bool {
        self.act(cx, |window, cx| window.has_active_dialog(cx))
    }
}

/// T05: candidates of an input method, Space, Escape, back to the list, then a menu on several rows.
#[gpui_kit::test]
async fn typing_lists_and_menus_do_not_mix(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    let head = repo.git(&["rev-parse", "HEAD"]);
    ui.type_message(cx, "");
    ui.act(cx, |window, cx| {
        let commit_box = ui
            .shell
            .read(cx)
            .workspace()
            .unwrap()
            .read(cx)
            .commit_box(cx)
            .unwrap();
        commit_box.update(cx, |commit_box, cx| commit_box.compose("ni", window, cx));
    });
    // The candidate is not chosen yet, so there is nothing to commit
    ui.press(cx, primary!("enter"));
    assert!(!ui.has_dialog(cx));
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);

    // Neither does Space, which picks a candidate
    ui.press(cx, "space");
    assert!(!ui.shows(cx, "quick-preview"));
    ui.act(cx, |window, cx| window.input(" s j", cx));
    assert!(ui.message(cx).ends_with(" s j"), "{:?}", ui.message(cx));
    assert!(!ui.shows(cx, "quick-preview"));
    assert_eq!(staged(&repo), "");

    // Leaves the text alone and goes back to the list by the keyboard
    ui.press(cx, "escape");
    assert!(ui.message(cx).ends_with(" s j"));
    ui.click(cx, "unstaged:one.txt");
    assert!(ui.is_focused(cx, "changes-list"));
    // Space looks and stages nothing, however long it is held; Escape leads back to the row
    ui.press_down(cx, "space");
    ui.hold(cx, "space");
    assert!(ui.shows(cx, "quick-preview"));
    ui.release(cx, "space");
    ui.press(cx, "escape");
    assert!(!ui.shows(cx, "quick-preview"));
    assert!(ui.is_focused(cx, "changes-list"));
    ui.press(cx, "space");
    assert!(ui.shows(cx, "quick-preview"));
    ui.press_down(cx, "space");
    ui.hold(cx, "space");
    assert!(!ui.shows(cx, "quick-preview"));
    ui.release(cx, "space");
    assert_eq!(ui.selected(cx, &["unstaged:one.txt"]), ["unstaged:one.txt"]);
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "");
    let rows = ["unstaged:one.txt", "unstaged:two.txt", "unstaged:new.txt"];
    ui.act(cx, |window, cx| {
        let shift = gpui_kit::Modifiers::shift();
        window.click_with_modifiers(id("unstaged:two.txt"), shift, cx);
    });
    assert_eq!(ui.selected(cx, &rows), rows[..2]);

    // The menu of several rows keeps them, and closing it leaves the keyboard in the list
    ui.press(cx, "shift-f10");
    assert!(!ui.menu(cx).is_empty());
    assert_eq!(ui.selected(cx, &rows), rows[..2]);
    ui.press(cx, "escape");
    assert!(ui.is_focused(cx, "changes-list"));
    assert_eq!(staged(&repo), "");
    ui.press(cx, "s");
    ui.wait_for(cx, "staged:one.txt").await;
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "one.txt\ntwo.txt");
    ui.wait_for(cx, "unstaged:new.txt").await;
}

#[gpui_kit::test]
async fn s_stages_and_shift_s_unstages(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.press(cx, "shift-s");
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "");
    ui.press(cx, "s");
    ui.wait_for(cx, "staged:one.txt").await;
    ui.click(cx, "staged:one.txt");
    ui.press(cx, "s");
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "one.txt");
    ui.press(cx, "shift-s");
    ui.wait_gone(cx, "staged:one.txt").await;
    assert_eq!(staged(&repo), "");
}

#[gpui_kit::test]
async fn undo_in_text_never_undoes_git(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.press(cx, "s");
    ui.wait_for(cx, "staged:one.txt").await;
    ui.settle(cx).await;

    // Nothing was typed, so the text has nothing to undo
    ui.press(cx, primary!("enter"));
    for _ in 0..2 {
        ui.press(cx, primary!("z"));
        ui.press(cx, primary!("shift-z"));
    }
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "one.txt");

    ui.click(cx, "staged:one.txt");
    ui.press(cx, primary!("z"));
    ui.wait_gone(cx, "staged:one.txt").await;
    assert_eq!(staged(&repo), "");
}

#[gpui_kit::test]
async fn a_held_key_ticks_once_and_a_check_box_keeps_its_space(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = true;
        settings.space = SpaceKey::Classic;
    })
    .await;
    ui.wait_for(cx, "change:one.txt").await;
    let ticked = |cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            window.within(id("change:one.txt")).find("include").checked()
        })
    };
    ui.click(cx, "change:one.txt");
    assert_eq!(ticked(cx), Some(true));
    for key in ["space", "s"] {
        ui.act(cx, |window, cx| {
            let event = KeyDownEvent {
                keystroke: keymap::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            };
            window.dispatch_event(event.to_platform_input(), cx);
        });
        ui.hold(cx, key);
        assert_eq!(ticked(cx), Some(false), "{key}");
        // Released and pressed again
        ui.press(cx, key);
        ui.press(cx, key);
        assert_eq!(ticked(cx), Some(true), "{key}");
    }
    ui.press(cx, "shift-s");
    assert_eq!(ticked(cx), Some(true));

    // The box itself: one press is one change, not one by the box and one by the list
    ui.click_in(cx, "change:one.txt", "include");
    assert_eq!(ticked(cx), Some(false));
    ui.press(cx, "space");
    assert_eq!(ticked(cx), Some(true));
}

#[gpui_kit::test]
async fn a_dialog_keeps_keys_from_what_is_behind_it(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.perform(cx, &registry::SHORTCUTS);
    ui.wait_for(cx, "shortcut-filter").await;
    ui.press(cx, "space");
    ui.press(cx, "s");
    ui.press(cx, primary!("z"));
    ui.press(cx, primary!("enter"));
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "");
    assert!(ui.has_dialog(cx));
    ui.press(cx, "escape");
    assert!(!ui.has_dialog(cx));
    ui.wait_gone(cx, "dialog").await;
    assert!(ui.is_focused(cx, "changes-list"));
    assert_eq!(ui.page(cx), Page::Changes);
}

#[gpui_kit::test]
async fn the_conflict_editor_is_text(cx: &mut TestAppContext) {
    let repo = conflicted_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait(cx, |window, _| window.try_find(("use-both", 0usize)).is_some())
        .await;
    ui.click(cx, "conflict-result");
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("s j", cx));
    // More often than there is text to take back
    for _ in 0..8 {
        ui.press(cx, primary!("z"));
    }
    ui.settle(cx).await;
    // The merge under way was not undone either
    assert_eq!(repo.repo.status().unwrap().conflicts.len(), 1);
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("s j", cx));
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict-view").await;
    assert_eq!(repo.read("note.txt").trim_end(), "s j");
}

#[gpui_kit::test]
async fn committing_from_another_page_only_leads_to_the_draft(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Draft");
    ui.press(cx, primary!("2"));
    assert_eq!(ui.page(cx), Page::History);
    ui.press(cx, primary!("enter"));
    assert_eq!(ui.page(cx), Page::Changes);
    assert_eq!(ui.message(cx), "Draft");
    ui.settle(cx).await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Second");
    // Now it is on screen and the keyboard is in it
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Draft").await;
}

#[gpui_kit::test]
async fn letters_in_the_history_search_do_not_move_the_list(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let latest = repo.git(&["rev-parse", "HEAD"]);
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &latest).await;
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("jk s", cx));
    ui.wait_gone(cx, &latest).await;
    ui.press(cx, "escape");
    ui.wait_for(cx, &latest).await;
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "");
}

#[gpui_kit::test]
async fn find_stays_on_the_page_and_goes_from_match_to_match(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    let rows = ["change:new.txt", "change:one.txt", "change:two.txt"];
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("O", cx));
    ui.wait(cx, |window, _| {
        window
            .try_find("find-count")
            .and_then(|count| count.label().map(str::to_owned))
            .is_some_and(|label| label == "1 of 2")
    })
    .await;
    assert_eq!(ui.selected(cx, &rows), ["change:one.txt"]);
    ui.press(cx, "enter");
    assert_eq!(ui.selected(cx, &rows), ["change:two.txt"]);
    ui.press(cx, "shift-enter");
    assert_eq!(ui.selected(cx, &rows), ["change:one.txt"]);
    assert_eq!(ui.page(cx), Page::Changes);
    ui.press(cx, "escape");
    ui.wait_gone(cx, "find-bar").await;
    assert!(ui.is_focused(cx, "simple-list"));

    // The open diff has the keyboard, so that is what is searched
    ui.press(cx, "enter");
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("changed", cx));
    ui.wait(cx, |window, _| {
        window
            .try_find("find-count")
            .and_then(|count| count.label().map(str::to_owned))
            .is_some_and(|label| label == "1 of 1")
    })
    .await;
    assert_eq!(ui.selected(cx, &rows), ["change:one.txt"]);
}

#[gpui_kit::test]
async fn the_timeline_and_the_journal_work_without_a_mouse(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.press(cx, primary!("2"));
    let selected = |cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            (0..2usize)
                .find(|ix| window.try_find(("version", *ix)).and_then(|row| row.selected()) == Some(true))
        })
    };
    ui.wait(cx, |window, _| window.try_find(("version", 1usize)).is_some())
        .await;
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("first", cx));
    ui.wait(cx, |window, _| {
        window
            .try_find(("version", 1usize))
            .and_then(|row| row.selected())
            == Some(true)
    })
    .await;
    ui.press(cx, "escape");
    ui.press(cx, "k");
    assert_eq!(selected(cx), Some(0));
    ui.press(cx, "enter");
    ui.wait(cx, |window, _| window.try_find(("version", 0usize)).is_none())
        .await;
    ui.press(cx, "escape");
    ui.wait(cx, |window, _| window.try_find(("version", 0usize)).is_some())
        .await;
    assert_eq!(selected(cx), Some(0));

    repo.repo.checkpoint("Before lunch").unwrap();
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "journal-view").await;
    let entry = repo.repo.journal(1).unwrap().remove(0);
    let row = format!("journal:{}", entry.id);
    ui.wait_for(cx, &row).await;
    ui.press(cx, "down");
    assert_eq!(ui.selected(cx, &[&row]), std::slice::from_ref(&row));
}

#[gpui_kit::test]
async fn the_sidebar_opens_menus_from_the_keyboard(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["branch", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    // Whichever way the regions are walked, the sidebar is one of them and leaves again
    ui.click(cx, "unstaged:one.txt");
    let mut steps = 0;
    while !ui.is_focused(cx, "sidebar") {
        ui.press(cx, "shift-tab");
        steps += 1;
        assert!(steps < 40);
    }
    // Four pages, two headings and the first branch come before it
    for _ in 0..7 {
        ui.press(cx, "down");
    }
    ui.press(cx, "shift-f10");
    ui.wait_for(cx, "popup-menu").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "popup-menu").await;
    assert!(ui.is_focused(cx, "sidebar"));
    ui.press(cx, "menu");
    ui.wait_for(cx, "popup-menu").await;
    ui.choose(cx, "Switch to");
    ui.wait(cx, |_, _| repo.git(&["branch", "--show-current"]) == "topic")
        .await;
    ui.settle(cx).await;
    ui.press(cx, "enter");
    ui.wait(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).page == Page::History
    })
    .await;
}

#[gpui_kit::test]
async fn keys_are_changed_checked_and_reset(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.perform(cx, &registry::SHORTCUTS);
    ui.wait_for(cx, "shortcut-filter").await;
    let row = format!("key:{}", registry::LIST_STAGE.id);
    ui.act(cx, |window, cx| window.input("stage files / tick", cx));
    ui.wait_visible(cx, &row).await;
    // Taken, then reserved, and still waiting for a better one
    ui.click_in(cx, &row, "change-key");
    ui.press(cx, "j");
    ui.wait_for(cx, "key-problem").await;
    ui.press(cx, "tab");
    ui.wait_for(cx, "key-problem").await;
    ui.press(cx, "g");
    ui.wait_gone(cx, "key-problem").await;
    ui.act(cx, |_, cx| {
        assert_eq!(keymap::keys(&registry::LIST_STAGE, settings(cx)), ["g"]);
    });
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;

    ui.click(cx, "unstaged:one.txt");
    ui.press(cx, "s");
    ui.settle(cx).await;
    assert_eq!(staged(&repo), "");
    ui.press(cx, "g");
    ui.wait_for(cx, "staged:one.txt").await;

    let saved = std::fs::read_to_string(ui.config.path().join("settings.json")).unwrap();
    assert!(saved.contains(registry::LIST_STAGE.id), "{saved}");
    ui.perform(cx, &registry::SHORTCUTS);
    ui.wait_visible(cx, "reset-keys").await;
    ui.click(cx, "reset-keys");
    ui.act(cx, |_, cx| assert!(settings(cx).keymap.is_empty()));
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    ui.click(cx, "unstaged:two.txt");
    ui.press(cx, "s");
    ui.wait_for(cx, "staged:two.txt").await;
}

/// Escape leaves layers and is not a command, so no setting can take it away.
#[gpui_kit::test]
async fn an_emptied_keymap_still_lets_the_user_out(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.keymap = registry::ALL
            .iter()
            .map(|command| (command.id.to_owned(), Vec::new()))
            .collect();
    })
    .await;
    ui.wait_for(cx, "workspace").await;
    ui.press(cx, primary!("k"));
    assert!(!ui.has_dialog(cx));
    ui.perform(cx, &registry::SHORTCUTS);
    ui.wait_for(cx, "shortcut-filter").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
}

#[gpui_kit::test]
async fn closed_tabs_come_back_and_the_last_one_leads_home(cx: &mut TestAppContext) {
    let (one, two) = (changed_repo(), changed_repo());
    let paths = vec![one.path().to_owned(), two.path().to_owned()];
    let ui = Ui::open(cx, paths, |_| {}).await;
    ui.wait_for(cx, "workspace").await;
    let open = |cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            let workspace = ui.shell.read(cx).workspace()?.read(cx);
            Some(workspace.state.read(cx).path().to_owned())
        })
    };
    let shown = open(cx).unwrap();
    ui.press(cx, "ctrl-tab");
    assert_ne!(open(cx).unwrap(), shown);
    ui.press(cx, "ctrl-shift-tab");
    assert_eq!(open(cx).unwrap(), shown);
    ui.press(cx, primary!("w"));
    assert_ne!(open(cx).unwrap(), shown);
    ui.press(cx, primary!("w"));
    ui.wait_for(cx, "home-open").await;
    assert_eq!(open(cx), None);
    ui.press(cx, primary!("shift-x"));
    ui.wait_for(cx, "workspace").await;
    assert_ne!(open(cx).unwrap(), shown);
    ui.press(cx, primary!("shift-x"));
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
        workspace.state.read(cx).path() == shown
    })
    .await;
}

#[gpui_kit::test]
async fn arrows_go_through_the_tabs_but_stay_in_text(cx: &mut TestAppContext) {
    let repos = [changed_repo(), changed_repo(), changed_repo()];
    let paths = repos.iter().map(|repo| repo.path().to_owned()).collect();
    let ui = Ui::open(cx, paths, |settings| settings.simple = true).await;
    ui.wait_for(cx, "workspace").await;
    let open = |cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
            let path = workspace.state.read(cx).path().to_owned();
            repos.iter().position(|repo| repo.path() == path).unwrap()
        })
    };
    for scheme in ["sourcetree", "jetbrains", "gitxium"] {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.key_scheme = Some(scheme.into()));
            keymap::apply(cx);
        });
        let start = open(cx);
        // Pressing on goes all the way around, so no page on the way keeps the key
        for step in 1..=3 {
            ui.press(cx, primary!("right"));
            assert_eq!(open(cx), (start + step) % 3, "{scheme}");
        }
        for step in 1..=3 {
            ui.press(cx, primary!("left"));
            assert_eq!(open(cx), (start + 3 - step) % 3, "{scheme}");
        }
    }

    ui.wait_for(cx, "change:one.txt").await;
    let shown = open(cx);
    ui.type_message(cx, "message");
    ui.press(cx, primary!("left"));
    ui.press(cx, primary!("left"));
    assert_eq!(open(cx), shown);
    ui.act(cx, |window, cx| window.input("my ", cx));
    assert_eq!(ui.message(cx), "my message");
    ui.press(cx, primary!("right"));
    ui.press(cx, primary!("right"));
    assert_eq!(open(cx), shown);

    ui.press(cx, "escape");
    ui.click(cx, "change:one.txt");
    ui.press(cx, primary!("right"));
    assert_eq!(open(cx), (shown + 1) % 3);
}

#[gpui_kit::test]
async fn simple_mode_leaves_out_professional_tools(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    for (command, word) in [
        (&registry::BISECT, "bisect"),
        (&registry::WORKTREES, "worktree"),
        (&registry::STORAGE, "storage"),
    ] {
        ui.act(cx, |_, cx| {
            assert!(command.is_hidden(settings(cx)));
            update_settings(cx, |settings| settings.simple = false);
            assert!(!command.is_hidden(settings(cx)), "{word}");
            update_settings(cx, |settings| settings.simple = true);
        });
    }
    ui.act(cx, |_, cx| assert!(!registry::RESCUE.is_hidden(settings(cx))));
}

#[gpui_kit::test]
async fn space_follows_the_chosen_scheme(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.space = SpaceKey::Classic;
    })
    .await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.press(cx, "space");
    ui.wait_for(cx, "staged:one.txt").await;
    assert!(!ui.shows(cx, "quick-preview"));
    // Looking has the key that Space does not have there
    ui.settle(cx).await;
    ui.click(cx, "unstaged:two.txt");
    ui.press(cx, "p");
    assert!(ui.shows(cx, "quick-preview"));
    ui.press(cx, "p");
    assert!(!ui.shows(cx, "quick-preview"));
    assert_eq!(staged(&repo), "one.txt");

    // The choice takes effect at once
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.space = SpaceKey::Preview);
    });
    ui.press(cx, "p");
    assert!(!ui.shows(cx, "quick-preview"));
    ui.press(cx, "space");
    assert!(ui.shows(cx, "quick-preview"));
    assert_eq!(staged(&repo), "one.txt");
}

/// A focused check box keeps Space in the preview scheme too, and simple mode's lists open the preview.
#[gpui_kit::test]
async fn space_looks_in_every_list_but_not_from_a_control(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["branch", "topic"]);
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.click(cx, "change:one.txt");
    let box_state = |cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            let include = window.within(id("change:one.txt")).find("include");
            (include.focused() == Some(true), include.checked())
        })
    };
    let mut steps = 0;
    while !box_state(cx).0 {
        ui.press(cx, "tab");
        steps += 1;
        assert!(steps < 40);
    }
    ui.press(cx, "space");
    assert!(!ui.shows(cx, "quick-preview"));
    assert_eq!(box_state(cx), (true, Some(false)));
    ui.click(cx, "change:one.txt");
    ui.press(cx, "space");
    assert!(ui.shows(cx, "quick-preview"));
    ui.press(cx, "escape");
    ui.press(cx, primary!("2"));
    ui.wait(cx, |window, _| window.try_find(("version", 1usize)).is_some())
        .await;
    ui.press(cx, "down");
    ui.press(cx, "space");
    assert!(ui.shows(cx, "quick-preview"));
    ui.press(cx, "space");

    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.simple = false)
    });
    let head = repo.git(&["rev-parse", "HEAD"]);
    ui.wait_for(cx, &head).await;
    ui.click(cx, &head);
    ui.wait(cx, |window, _| {
        window.try_find(("commit-file-row", 0usize)).is_some()
    })
    .await;
    ui.press(cx, "space");
    assert!(ui.shows(cx, "quick-preview"));
    ui.press(cx, "escape");
    // One file of the commit
    ui.act(cx, |window, cx| {
        window.right_click(("commit-file-row", 0usize), cx)
    });
    ui.press(cx, "escape");
    ui.press(cx, "space");
    ui.wait(cx, |window, _| {
        let title = window.try_find("preview-title");
        title.is_some_and(|title| title.label().is_some_and(|label| label.starts_with("two.txt")))
    })
    .await;

    // Finding works inside, and leaves one layer at a time
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("b", cx));
    ui.wait(cx, |window, _| {
        window
            .try_find("find-count")
            .is_some_and(|count| count.label() == Some("1 of 1"))
    })
    .await;
    ui.press(cx, "space");
    assert!(ui.shows(cx, "quick-preview"));
    ui.press(cx, "escape");
    assert!(!ui.shows(cx, "find-bar") && ui.shows(cx, "quick-preview"));
    ui.press(cx, "escape");
    assert!(!ui.shows(cx, "quick-preview"));
}

/// The key of a command as the palette shows it.
fn shown_key(cx: &mut TestAppContext, ui: &Ui, command: &'static registry::Command) -> Option<String> {
    ui.act(cx, |window, _| {
        let context = gpui_kit::KeyContext::parse(crate::actions::APP_CONTEXT).unwrap();
        let binding = window.highest_precedence_binding_for_action_in_context(&*command.action(), context)?;
        Some(keymap::written(binding.keystrokes().first()?.inner()))
    })
}

#[gpui_kit::test]
async fn the_project_chooser_opens_from_a_repository(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("0"));
    ui.wait_for(cx, "home-filter").await;
    assert!(ui.is_focused(cx, "home-filter"));
    ui.act(cx, |window, cx| window.input("no such project", cx));
    ui.wait(cx, |window, _| window.try_find(("recent", 0usize)).is_none())
        .await;
    // Nothing was found, so there is nothing to open
    ui.press(cx, "enter");
    assert!(cx.update(|cx| ui.shell.read(cx).tab_paths().len()) == 1);
    let name = repo.path().file_name().unwrap().to_string_lossy().into_owned();
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input(&name, cx));
    ui.wait(cx, |window, _| window.try_find(("recent", 0usize)).is_some())
        .await;
    ui.press(cx, "enter");
    ui.wait_for(cx, "workspace").await;
}

#[gpui_kit::test]
async fn the_search_key_leads_to_the_filter_of_the_home_page(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-filter").await;
    assert!(!ui.is_focused(cx, "home-filter"));
    ui.press(cx, primary!("f"));
    assert!(ui.is_focused(cx, "home-filter"));
    // Once more changes nothing, and nothing was refused
    ui.press(cx, primary!("f"));
    assert!(ui.is_focused(cx, "home-filter"));
    assert!(cx.update(|cx| {
        cx.try_global::<crate::actions::LastRefusal>()
            .is_none_or(|last| last.0.is_empty())
    }));

    // The recap has nothing to search, so the key leads back to the repositories
    ui.click(cx, "home-recap");
    ui.wait_for(cx, "recap").await;
    ui.press(cx, primary!("f"));
    ui.wait_gone(cx, "recap").await;
    assert!(ui.is_focused(cx, "home-filter"));
}

#[gpui_kit::test]
async fn the_search_key_finds_nothing_in_a_tab_that_could_not_be_opened(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    // Restored from the last time, while the folder is gone
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.open_tabs = vec![folder.path().join("gone")];
        settings.active_tab = 0;
    })
    .await;
    ui.wait(cx, |window, _| window.try_find(("open-error", 0usize)).is_some())
        .await;
    ui.press(cx, primary!("f"));
    assert!(!ui.shows(cx, "home-filter"));
    let refusal = cx.update(|cx| {
        cx.try_global::<crate::actions::LastRefusal>()
            .map(|last| last.0.clone())
    });
    assert_eq!(refusal, Some(gitxium_i18n::t!("app.reason.no_repository")));
}

#[gpui_kit::test]
async fn a_scheme_is_chosen_in_the_settings_and_counts_at_once(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    let commit = "secondary-shift-c";
    assert_eq!(shown_key(cx, &ui, &registry::COMMIT).as_deref(), Some(commit));
    let before = ui.act(cx, |_, cx| keymap::revision(cx));
    ui.act(cx, |window, cx| {
        crate::views::settings_dialog::open(crate::views::settings_dialog::Section::Keyboard, window, cx);
    });
    ui.wait_for(cx, "setting-key-scheme").await;
    ui.click(cx, "setting-key-scheme");
    ui.choose(cx, "JetBrains");
    ui.act(cx, |_, cx| {
        assert_eq!(settings(cx).key_scheme.as_deref(), Some("jetbrains"));
        // What makes the system menu copy the keys again
        assert!(keymap::revision(cx) > before);
    });
    assert_eq!(
        shown_key(cx, &ui, &registry::COMMIT).as_deref(),
        Some("secondary-k")
    );
    assert_eq!(
        shown_key(cx, &ui, &registry::PALETTE).as_deref(),
        Some("secondary-shift-a")
    );
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    ui.press(cx, primary!("shift-a"));
    assert!(ui.has_dialog(cx));
}

#[gpui_kit::test]
async fn a_key_of_the_user_beats_the_scheme_and_the_overview_says_so(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.key_scheme = Some("gitxium".into());
        settings
            .keymap
            .insert(registry::SHOW_HISTORY.id.into(), vec!["secondary-p".into()]);
    })
    .await;
    ui.wait_for(cx, "workspace").await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.key_scheme = Some("sourcetree".into()));
    });
    ui.press(cx, primary!("p"));
    assert_eq!(ui.page(cx), Page::History);
    assert_eq!(shown_key(cx, &ui, &registry::PUSH), None);
    ui.perform(cx, &registry::SHORTCUTS);
    ui.wait_for(cx, "shortcut-filter").await;
    ui.act(cx, |window, cx| window.input("publish", cx));
    ui.wait_visible(cx, "key-lost:secondary-p").await;
}

/// Whoever knew the old keys hears of the new ones once and can go back with one click.
#[gpui_kit::test]
async fn the_new_scheme_is_explained_once_with_a_way_back(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.scheme_explained = false;
        settings.space = SpaceKey::Classic;
    })
    .await;
    ui.wait_visible(cx, "keep-keys").await;
    // The other explanation waits for its turn
    assert!(!ui.shows(cx, "space-preview"));
    ui.click(cx, "keep-keys");
    ui.wait_gone(cx, "keep-keys").await;
    ui.act(cx, |window, cx| {
        assert_eq!(settings(cx).key_scheme.as_deref(), Some("gitxium"));
        assert!(settings(cx).scheme_explained && !settings(cx).space_explained);
        assert!(keymap::keys(&registry::PUSH, settings(cx)).is_empty());
        crate::views::shortcuts::explain_changes(window, cx);
    });
    ui.wait_visible(cx, "space-preview").await;
    assert!(!ui.shows(cx, "keep-keys"));
}

#[gpui_kit::test]
async fn choosing_a_scheme_elsewhere_ends_the_explanation(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| settings.scheme_explained = false).await;
    ui.wait_visible(cx, "keep-keys").await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.key_scheme = Some("jetbrains".into()));
    });
    ui.wait_gone(cx, "keep-keys").await;
}

/// Dialogs are outside the shell, so the key has to be theirs as well, and it must not reach the tab behind them.
#[gpui_kit::test]
async fn the_key_that_closes_a_tab_closes_a_dialog_first(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "workspace").await;
    let has_tab = |cx: &mut TestAppContext| ui.act(cx, |_, cx| ui.shell.read(cx).workspace().is_some());
    for scheme in ["sourcetree", "jetbrains", "gitxium"] {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.key_scheme = Some(scheme.into()));
            keymap::apply(cx);
        });
        let keys = ui.act(cx, |_, cx| keymap::keys(&registry::CLOSE_TAB, settings(cx)));
        assert!(keys.iter().any(|key| key == "secondary-w"), "{scheme}");
        // The search in the settings and the filter of the shortcuts are text, which must not keep the key either
        for (command, content, text) in [
            (&registry::SETTINGS, "settings-page", Some("settings-search")),
            (&registry::SETTINGS, "settings-page", None),
            (&registry::ABOUT, "about", None),
            (&registry::SHORTCUTS, "shortcut-filter", None),
            (&registry::GUIDE, "guide", None),
        ] {
            for key in &keys {
                let key = key.replace("secondary-", primary!(""));
                ui.perform(cx, command);
                ui.wait_for(cx, content).await;
                if let Some(text) = text {
                    ui.click(cx, text);
                }
                ui.press(cx, &key);
                assert!(!ui.has_dialog(cx), "{scheme}: {key} in {content}");
                ui.wait_gone(cx, "dialog").await;
                assert!(has_tab(cx), "{scheme}: {key} in {content}");
            }
        }
    }
    ui.press(cx, primary!("w"));
    assert!(!has_tab(cx));
}

#[gpui_kit::test]
async fn the_key_that_closes_a_tab_closes_what_covers_it_first(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.wait_for(cx, "diff-body").await;
    ui.press(cx, "shift-f11");
    ui.wait_for(cx, "full-diff").await;
    ui.press(cx, primary!("w"));
    ui.wait_gone(cx, "full-diff").await;
    ui.click(cx, "unstaged:one.txt");
    ui.toggle_preview(cx);
    ui.wait_for(cx, "quick-preview").await;
    ui.press(cx, primary!("w"));
    ui.wait_gone(cx, "quick-preview").await;
    assert!(ui.act(cx, |_, cx| ui.shell.read(cx).workspace().is_some()));
    ui.press(cx, primary!("w"));
    ui.wait_for(cx, "home-open").await;
}

/// Shift+P opens the palette and P alone pushes; the earlier key of the palette stays.
#[gpui_kit::test]
async fn the_palette_has_the_key_known_from_editors(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    assert_eq!(
        shown_key(cx, &ui, &registry::PALETTE).as_deref(),
        Some("secondary-shift-p")
    );
    assert_eq!(
        shown_key(cx, &ui, &registry::PUSH).as_deref(),
        Some("secondary-p")
    );
    for key in [primary!("shift-p"), primary!("k")] {
        ui.press(cx, key);
        assert!(ui.has_dialog(cx), "{key}");
        ui.press(cx, "escape");
        ui.wait_gone(cx, "dialog").await;
    }
}

#[gpui_kit::test]
async fn a_dialog_closes_with_the_key_the_user_chose(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings
            .keymap
            .insert(registry::CLOSE_TAB.id.into(), vec!["secondary-shift-j".into()]);
    })
    .await;
    ui.wait_for(cx, "home-open").await;
    ui.perform(cx, &registry::ABOUT);
    ui.wait_for(cx, "about").await;
    ui.press(cx, primary!("w"));
    assert!(ui.has_dialog(cx));
    ui.press(cx, primary!("shift-j"));
    assert!(!ui.has_dialog(cx));
}

#[gpui_kit::test]
async fn arrows_go_through_the_sections_of_the_settings(cx: &mut TestAppContext) {
    use crate::views::settings_dialog::Section;

    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-open").await;
    ui.perform(cx, &registry::SETTINGS);
    ui.wait_for(cx, "settings-page").await;
    let ids = Section::ALL.map(Section::id);
    let (first, last) = (ids[0], ids[ids.len() - 1]);
    let is_at = |cx: &mut TestAppContext, id: &str| {
        assert_eq!(ui.selected(cx, &ids), [id]);
        assert!(ui.is_focused(cx, id), "{id}");
    };
    // Without a click first
    is_at(cx, first);
    for id in &ids[1..] {
        ui.press(cx, "down");
        is_at(cx, id);
    }
    ui.press(cx, "down");
    is_at(cx, last);
    ui.press(cx, "up");
    is_at(cx, ids[ids.len() - 2]);
    ui.press(cx, "home");
    is_at(cx, first);
    ui.press(cx, "up");
    is_at(cx, first);
    ui.press(cx, "end");
    is_at(cx, last);
    // Goes on from where the mouse was
    ui.click(cx, ids[3]);
    ui.press(cx, "down");
    is_at(cx, ids[4]);
    // Text keeps its keys
    ui.click(cx, "settings-search");
    ui.press(cx, "down");
    assert_eq!(ui.selected(cx, &ids), [ids[4]]);
}
