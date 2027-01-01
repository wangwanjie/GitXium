//! Projects as terminals, tabs and splits, searching, links and pasting, with real shells.
#![cfg(unix)]

use std::path::Path;

use gpui_kit::{ClipboardItem, Modifiers, test::ClickOptions};

use super::{
    terminal::{CLOSE, shows},
    *,
};
use crate::{
    actions::{
        perform, registry,
        target::{Kind, Object, Target},
    },
    settings::settings,
    terminal::layout::Toward,
};

fn project(path: &Path) -> Option<Target> {
    Some(Target::outside(Object::Project(path.to_owned())))
}

impl Ui {
    fn perform_on(&self, cx: &mut TestAppContext, command: &'static registry::Command, path: &Path) {
        self.act(cx, |window, cx| perform(command, project(path), window, cx));
    }

    fn has_history(&self, cx: &mut TestAppContext) -> bool {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            workspace.read(cx).state.read(cx).history.value.is_some()
        })
    }

    /// Lets the shell in front say where it is.
    async fn place(&self, cx: &mut TestAppContext, note: &Path) -> String {
        let _ = std::fs::remove_file(note);
        self.type_line(
            cx,
            &format!("pwd -P > '{0}.new'; mv '{0}.new' '{0}'", note.display()),
        );
        self.until(cx, "the place", || note.exists()).await;
        std::fs::read_to_string(note).unwrap().trim().to_owned()
    }

    fn pane_ids(&self, cx: &mut TestAppContext) -> Vec<u64> {
        let terminals = self.terminals(cx);
        cx.update(|cx| terminals.read(cx).active().unwrap().layout.panes())
    }

    fn front_pane(&self, cx: &mut TestAppContext) -> u64 {
        let terminals = self.terminals(cx);
        cx.update(|cx| terminals.read(cx).active_pane().unwrap().id)
    }

    /// Where a text is on the screen of the shell in front.
    fn spot(&self, cx: &mut TestAppContext, text: &str) -> gpui_kit::Point<gpui_kit::Pixels> {
        let (session, pane) = (self.session(cx).unwrap(), self.pane(cx));
        let frame = session.frame();
        let (row, column) = (0..frame.lines.len())
            .find_map(|row| Some((row, frame.text(row).find(text)?)))
            .unwrap_or_else(|| panic!("no {text:?} in {}", frame.screen()));
        cx.update(|cx| pane.read(cx).place_of(row, column))
    }
}

#[gpui_kit::test]
async fn a_project_opens_as_a_terminal_without_reading_its_history(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open(cx, Vec::new(), |settings| settings.simple = false).await;
    ui.wait_for(cx, "home-open").await;
    ui.perform_on(cx, &registry::PROJECT_TERMINAL, repo.path());
    ui.wait_for(cx, "full-terminal").await;
    let session = ui.shell_in_front(cx).await;
    let note = tempfile::tempdir().unwrap();
    let place = ui.place(cx, &note.path().join("place")).await;
    assert_eq!(Path::new(&place), repo.path().canonicalize().unwrap());
    // What the commands need is there, but not the most expensive part
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.read(cx).state.read(cx).status().is_some()
    })
    .await;
    assert!(!ui.has_history(cx));
    ui.act(cx, |window, _| assert!(window.try_find("workspace").is_none()));

    // The key leads to the repository and back, and the shell does not notice
    ui.type_line(cx, "sleep 311");
    ui.until(cx, "sleep", || session.job().is_some()).await;
    ui.press(cx, primary!("5"));
    ui.wait_for(cx, "workspace").await;
    ui.wait_gone(cx, "terminal-screen").await;
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.read(cx).state.read(cx).history.value.is_some()
    })
    .await;
    ui.press(cx, primary!("5"));
    ui.wait_for(cx, "full-terminal").await;
    assert!(std::rc::Rc::ptr_eq(&session, &ui.session(cx).unwrap()));
    assert_eq!(session.job().as_deref(), Some("sleep"));

    // Asking for a page is asking for the repository
    ui.perform(cx, &registry::SHOW_HISTORY);
    ui.wait_for(cx, "workspace").await;
    assert_eq!(ui.page(cx), Page::History);
    // The same project again: its tab and its shell
    ui.perform_on(cx, &registry::PROJECT_TERMINAL, repo.path());
    ui.wait_for(cx, "full-terminal").await;
    assert_eq!(cx.update(|cx| ui.shell.read(cx).tab_paths().len()), 1);
    assert!(std::rc::Rc::ptr_eq(&session, &ui.session(cx).unwrap()));
}

/// The key that enlarges text in many terminals stages files in the default scheme.
#[gpui_kit::test]
async fn keys_do_not_reach_what_a_terminal_covers(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    let selected = |cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            ui.shell.read(cx).selection(Kind::Files, window, cx).is_some()
        })
    };
    assert!(selected(cx));
    ui.perform(cx, &registry::FILL_TERMINAL);
    ui.wait_for(cx, "full-terminal").await;
    ui.shell_in_front(cx).await;
    assert!(!selected(cx));
    ui.press(cx, primary!("+"));
    ui.press(cx, primary!("5"));
    ui.wait_for(cx, "unstaged:one.txt").await;
    assert!(
        selected(cx),
        "it is still there when the repository is shown again"
    );
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");
}

#[gpui_kit::test]
async fn several_projects_open_as_terminals_and_are_remembered(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let ui = Ui::open(cx, vec![a.path().to_owned()], |_| {}).await;
    ui.wait_for(cx, "workspace").await;
    let paths = vec![a.path().to_owned(), b.path().to_owned()];
    ui.act(cx, |window, cx| {
        ui.shell
            .update(cx, |shell, cx| shell.open_terminals(paths, window, cx));
    });
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 2)
        .await;
    ui.wait_for(cx, "full-terminal").await;
    let file = ui.config.path().join("session.json");
    ui.wait(cx, |_, _| {
        let saved = std::fs::read(&file).unwrap_or_default();
        let saved: crate::session::Session = serde_json::from_slice(&saved).unwrap_or_default();
        let tabs = saved.windows.first().map(|window| window.tabs.as_slice());
        tabs.is_some_and(|tabs| tabs.len() == 2 && tabs.iter().all(|tab| tab.view.terminal))
    })
    .await;
    // It ends with its last shell, and then the repository is what is left
    ui.shell_in_front(cx).await;
    ui.perform(cx, &registry::CLOSE_TERMINAL);
    ui.wait_for(cx, "workspace").await;
}

#[gpui_kit::test]
async fn a_terminal_that_fills_its_tab_moves_as_it_is(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::open(cx, vec![b.path().to_owned(), a.path().to_owned()], |_| {}).await;
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 2)
        .await;
    ui.wait_for(cx, "workspace").await;
    ui.perform(cx, &registry::FILL_TERMINAL);
    ui.wait_for(cx, "full-terminal").await;
    let session = ui.shell_in_front(cx).await;
    ui.perform(cx, &registry::MOVE_TO_NEW_WINDOW);
    ui.wait_windows(cx, 2).await;
    ui.look_at(cx, 1);
    ui.wait_for(cx, "full-terminal").await;
    assert!(std::rc::Rc::ptr_eq(&session, &ui.session(cx).unwrap()));
}

#[gpui_kit::test]
async fn splits_share_a_tab_and_end_one_by_one(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let first = ui.open_terminal(cx).await;
    let full = first.size();
    ui.perform(cx, &registry::SPLIT_TERMINAL_RIGHT);
    let second = ui.shell_in_front(cx).await;
    ui.perform(cx, &registry::SPLIT_TERMINAL_DOWN);
    let third = ui.shell_in_front(cx).await;
    ui.act(cx, |_, _| {});
    let ids = ui.pane_ids(cx);
    assert_eq!(ids.len(), 3);
    assert_eq!(ui.front_pane(cx), ids[2]);
    // Each shell knows the size of its own part
    assert!(first.size().columns < full.columns && second.size().rows < full.rows);
    assert_eq!(second.size().columns, third.size().columns);

    // Typing goes where the keys lead
    ui.type_line(cx, "echo in-third");
    ui.until(cx, "the third", || shows(&third, "in-third")).await;
    ui.perform(cx, &registry::FOCUS_TERMINAL_LEFT);
    assert_eq!(ui.front_pane(cx), ids[0]);
    ui.type_line(cx, "echo in-first; sleep 312");
    ui.until(cx, "the first", || {
        shows(&first, "in-first") && first.job().is_some()
    })
    .await;
    assert!(!third.frame().screen().contains("in-first"));
    ui.perform(cx, &registry::FOCUS_TERMINAL_RIGHT);
    ui.perform(cx, &registry::FOCUS_TERMINAL_UP);
    assert_eq!(ui.front_pane(cx), ids[1]);

    // An idle one goes at once, and the keyboard to what is left
    ui.perform(cx, &registry::CLOSE_TERMINAL);
    ui.until(cx, "the second shell", || second.wait_gone(Duration::ZERO))
        .await;
    assert_eq!(ui.pane_ids(cx), [ids[0], ids[2]]);
    // The one before it, where a program runs
    assert_eq!(ui.front_pane(cx), ids[0]);
    ui.press(cx, "ctrl-c");
    ui.until(cx, "the interrupt", || first.job().is_none()).await;
    ui.type_line(cx, "echo still-here; sleep 312");
    ui.until(cx, "the first again", || {
        shows(&first, "still-here") && first.job().is_some()
    })
    .await;

    // The tab as a whole names what runs in any of them, and takes all along
    let terminals = ui.terminals(cx);
    let tab = cx.update(|cx| terminals.read(cx).active().unwrap().id);
    let tab = gpui_kit::ElementId::from(("terminal-tab", tab));
    ui.act(cx, |window, cx| window.within(tab).click("close-terminal", cx));
    ui.wait_for(cx, "dialog").await;
    assert!(first.job().is_some());
    ui.click(cx, "ok");
    ui.until(cx, "all shells", || {
        first.wait_gone(Duration::ZERO) && third.wait_gone(Duration::ZERO)
    })
    .await;
    ui.wait_gone(cx, "terminal-screen").await;
}

#[gpui_kit::test]
async fn the_key_that_closes_tabs_closes_one_terminal_after_the_other_first(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let mut sessions = vec![ui.open_terminal(cx).await];
    for command in [&registry::NEW_TERMINAL, &registry::SPLIT_TERMINAL_RIGHT] {
        ui.perform(cx, command);
        sessions.push(ui.shell_in_front(cx).await);
    }
    let terminals = ui.terminals(cx);
    let tabs = |cx: &mut TestAppContext| cx.update(|cx| ui.shell.read(cx).tab_paths().len());
    while let Some(session) = sessions.pop() {
        ui.press(cx, CLOSE);
        ui.until(cx, "the shell", || session.wait_gone(Duration::ZERO))
            .await;
        assert_eq!(tabs(cx), 1);
        // The keyboard goes to the one before, without a click
        if let Some(before) = sessions.last() {
            assert!(std::rc::Rc::ptr_eq(before, &ui.session(cx).unwrap()));
            ui.type_line(cx, "echo next-one");
            ui.until(cx, "the one before", || shows(before, "next-one")).await;
        }
    }
    assert!(cx.update(|cx| !terminals.read(cx).is_visible()));
    ui.wait_gone(cx, "terminal-screen").await;
    ui.press(cx, primary!("w"));
    ui.wait_for(cx, "home-open").await;
}

/// The question takes the keyboard, which must not end up in the repository afterwards.
#[gpui_kit::test]
async fn closing_a_busy_terminal_asks_and_goes_on_in_the_one_before(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let first = ui.open_terminal(cx).await;
    ui.perform(cx, &registry::NEW_TERMINAL);
    let second = ui.shell_in_front(cx).await;
    ui.type_line(cx, "sleep 314");
    ui.until(cx, "sleep", || second.job().is_some()).await;
    ui.press(cx, CLOSE);
    ui.wait_for(cx, "dialog").await;
    ui.click(cx, "ok");
    ui.until(cx, "the second shell", || second.wait_gone(Duration::ZERO))
        .await;
    ui.wait_gone(cx, "dialog").await;
    ui.type_line(cx, "echo went-on");
    ui.until(cx, "the first", || shows(&first, "went-on")).await;
}

#[gpui_kit::test]
async fn a_terminal_without_the_keyboard_does_not_hold_the_tab(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.open_terminal(cx).await;
    ui.click(cx, "unstaged:one.txt");
    ui.press(cx, primary!("w"));
    ui.wait_for(cx, "home-open").await;
}

#[gpui_kit::test]
async fn a_pinned_tab_still_lets_its_terminals_be_closed(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::PIN_TAB);
    ui.perform(cx, &registry::FILL_TERMINAL);
    ui.wait_for(cx, "full-terminal").await;
    ui.shell_in_front(cx).await;
    ui.press(cx, CLOSE);
    ui.wait_for(cx, "workspace").await;
    assert_eq!(cx.update(|cx| ui.shell.read(cx).tab_paths().len()), 1);
}

#[gpui_kit::test]
async fn quitting_ends_the_shells_of_all_splits(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let mut sessions = vec![ui.open_terminal(cx).await];
    for command in [
        &registry::SPLIT_TERMINAL_RIGHT,
        &registry::SPLIT_TERMINAL_DOWN,
        &registry::NEW_TERMINAL,
    ] {
        ui.perform(cx, command);
        sessions.push(ui.shell_in_front(cx).await);
        ui.type_line(cx, "sleep 313");
    }
    let last = sessions.last().unwrap().clone();
    ui.until(cx, "sleep", || last.job().is_some()).await;
    cx.quit();
    assert!(sessions.iter().all(|session| session.wait_gone(Duration::ZERO)));
}

#[gpui_kit::test]
async fn a_new_terminal_begins_where_the_shell_is(cx: &mut TestAppContext) {
    let repo = changed_repo();
    std::fs::create_dir(repo.path().join("sub dir")).unwrap();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    ui.type_line(cx, "cd 'sub dir'; echo moved");
    ui.until(cx, "the new folder", || shows(&session, "moved")).await;
    let note = tempfile::tempdir().unwrap();
    let wanted = repo.path().canonicalize().unwrap().join("sub dir");
    for command in [&registry::NEW_TERMINAL, &registry::SPLIT_TERMINAL_RIGHT] {
        ui.perform(cx, command);
        ui.shell_in_front(cx).await;
        assert_eq!(Path::new(&ui.place(cx, &note.path().join("place")).await), wanted);
    }
    // A folder that is gone is no reason to fail
    ui.type_line(cx, "cd ..; rmdir 'sub dir'");
    ui.until(cx, "the folder", || !wanted.exists()).await;
    let terminals = ui.terminals(cx);
    let first = cx.update(|cx| terminals.read(cx).tabs()[0].id);
    ui.act(cx, |_, cx| {
        terminals.update(cx, |terminals, cx| terminals.activate(first, cx))
    });
    ui.perform(cx, &registry::NEW_TERMINAL);
    ui.shell_in_front(cx).await;
    let place = ui.place(cx, &note.path().join("place")).await;
    assert_eq!(Path::new(&place), repo.path().canonicalize().unwrap());
}

#[gpui_kit::test]
async fn tabs_are_named_moved_and_tell_when_the_bell_rang(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let first = ui.open_terminal(cx).await;
    ui.perform(cx, &registry::NEW_TERMINAL);
    ui.shell_in_front(cx).await;
    let terminals = ui.terminals(cx);
    let ids: Vec<u64> = cx.update(|cx| terminals.read(cx).tabs().iter().map(|tab| tab.id).collect());
    let name = |cx: &mut TestAppContext, ix: usize| cx.update(|cx| terminals.read(cx).tabs()[ix].name());

    // From a tab nobody looks at
    first.type_in(&b"printf '\\033]0;a\\002b\\007\\007'\r"[..]);
    ui.wait(cx, |_, cx| terminals.read(cx).tabs()[0].rang).await;
    assert_eq!(name(cx, 0), "ab");
    ui.act(cx, |window, cx| window.double_click(("terminal-tab", ids[0]), cx));
    ui.wait_for(cx, "prompt-submit").await;
    assert!(!cx.update(|cx| terminals.read(cx).tabs()[0].rang));
    ui.act(cx, |window, cx| window.click(("prompt-field", 0usize), cx));
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("Server", cx));
    ui.press(cx, "enter");
    ui.wait_gone(cx, "prompt-submit").await;
    assert_eq!(name(cx, 0), "Server");
    // The shell has no say any more
    first.type_in(&b"printf '\\033]0;other\\007'; echo set\r"[..]);
    ui.until(cx, "the title", || shows(&first, "set")).await;
    assert_eq!(name(cx, 0), "Server");
    ui.act(cx, |_, cx| {
        terminals.update(cx, |terminals, cx| terminals.rename(ids[0], "  ", cx));
    });
    ui.wait(cx, |_, cx| terminals.read(cx).tabs()[0].name() == "other")
        .await;

    let order = |cx: &mut TestAppContext| -> Vec<u64> {
        cx.update(|cx| terminals.read(cx).tabs().iter().map(|tab| tab.id).collect())
    };
    ui.act(cx, |window, cx| {
        window.drag_to(("terminal-tab", ids[1]), ("terminal-tab", ids[0]), cx);
    });
    assert_eq!(order(cx), [ids[1], ids[0]]);
    ui.act(cx, |_, cx| {
        terminals.update(cx, |terminals, cx| terminals.move_tab(ids[1], 9, cx));
    });
    assert_eq!(order(cx), ids);
    let front = |cx: &mut TestAppContext| cx.update(|cx| terminals.read(cx).active().unwrap().id);
    let before = front(cx);
    ui.perform(cx, &registry::NEXT_TERMINAL);
    assert_ne!(front(cx), before);
    ui.perform(cx, &registry::PREVIOUS_TERMINAL);
    assert_eq!(front(cx), before);
}

#[gpui_kit::test]
async fn the_history_is_searched_from_the_keyboard(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    ui.type_line(
        cx,
        "i=0; while [ $i -lt 300 ]; do echo item-$i-; i=$((i+1)); done; echo Fin",
    );
    ui.until(cx, "the output", || shows(&session, "Fin")).await;
    ui.press(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-f"
        } else {
            "ctrl-shift-f"
        },
    );
    ui.wait_for(cx, "find-count").await;
    ui.act(cx, |window, cx| window.input("item-1", cx));
    let selected = |wanted: &str| {
        let frame = session.frame();
        let row = frame
            .lines
            .iter()
            .position(|runs| runs.iter().any(|run| run.selected));
        row.is_some_and(|row| frame.text(row) == wanted)
    };
    ui.wait(cx, |_, _| selected("item-199-")).await;
    // The others in view are marked
    assert!(
        session
            .frame()
            .lines
            .iter()
            .flatten()
            .any(|run| run.found && !run.selected)
    );
    ui.press(cx, "enter");
    ui.wait(cx, |_, _| selected("item-198-")).await;
    ui.press(cx, "shift-enter");
    ui.wait(cx, |_, _| selected("item-199-")).await;
    ui.act(cx, |window, cx| window.input("x", cx));
    ui.wait(cx, |window, _| {
        window
            .try_find("find-count")
            .is_some_and(|count| count.label() == Some(gitxium_i18n::t!("app.find.none").as_str()))
    })
    .await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "find-count").await;
    assert!(session.frame().lines.iter().flatten().all(|run| !run.found));
    let panel = ui.pane(cx);
    assert!(ui.act(cx, |window, cx| panel.read(cx).is_focused(window)));
}

#[gpui_kit::test]
async fn several_lines_are_pasted_only_after_a_question(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    let paste = if cfg!(target_os = "macos") {
        "cmd-v"
    } else {
        "ctrl-shift-v"
    };
    let copy = |cx: &mut TestAppContext, text: &str| {
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text.into())));
    };
    // The results are told from the commands, wherever a shell puts its prompt when lines arrive at once
    copy(cx, "echo one$((1))\necho two$((2))\n");
    ui.press(cx, paste);
    ui.wait_for(cx, "dialog").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    assert!(!session.frame().screen().contains("echo"));
    ui.press(cx, paste);
    ui.wait_for(cx, "dialog").await;
    ui.click(cx, "ok");
    ui.until(cx, "both lines", || {
        let screen = session.frame().screen();
        screen.contains("one1") && screen.contains("two2")
    })
    .await;
    ui.wait_gone(cx, "dialog").await;

    // A program that knows a paste when it sees one is not started by it
    ui.type_line(cx, "printf '\\033[?2004h'; cat");
    ui.until(cx, "cat", || session.job().is_some()).await;
    ui.until(cx, "the mode", || {
        session.mode().contains(gitxium_terminal::Mode::BRACKETED_PASTE)
    })
    .await;
    copy(cx, "three\nfour\n");
    ui.press(cx, paste);
    ui.until(cx, "the text", || session.frame().screen().contains("three"))
        .await;
    ui.act(cx, |window, _| assert!(window.try_find("dialog").is_none()));
    // Nor does it ask when the user does not want that
    ui.press(cx, "ctrl-c");
    ui.until(cx, "the end of cat", || session.job().is_none()).await;
    ui.type_line(cx, "printf '\\033[?2004l'");
    ui.until(cx, "the mode", || {
        !session.mode().contains(gitxium_terminal::Mode::BRACKETED_PASTE)
    })
    .await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.terminal.ask_before_paste = false);
    });
    copy(cx, "echo five$((5))\n");
    ui.press(cx, paste);
    ui.until(cx, "the line", || session.frame().screen().contains("five5"))
        .await;
}

#[gpui_kit::test]
async fn links_open_with_the_key_and_say_where_they_lead(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    ui.type_line(
        cx,
        r"clear; printf 'go https://a.example/x now\n\033]8;;https://b.example/\033\\bank\033]8;;\033\\\none.txt:2 gone.txt\n'; echo Fin",
    );
    ui.until(cx, "the output", || shows(&session, "Fin")).await;
    let secondary = if cfg!(target_os = "macos") {
        Modifiers::command()
    } else {
        Modifiers::control()
    };
    let origin = ui.act(cx, |window, _| window.find("terminal-screen").bounds().origin);
    let click = |cx: &mut TestAppContext, text: &str, modifiers: Modifiers| {
        let spot = ui.spot(cx, text);
        let options = ClickOptions::new()
            .with_offset(spot - origin)
            .with_modifiers(modifiers);
        ui.act(cx, |window, cx| {
            window.click_with_options("terminal-screen", options, cx)
        });
    };
    let shown = |cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            window
                .try_find("terminal-link")
                .and_then(|link| link.label().map(str::to_owned))
        })
    };
    click(cx, "a.example", Modifiers::default());
    assert_eq!((cx.opened_url(), shown(cx)), (None, None));
    // Resting on a link shows the address, not the text
    let point_at = |cx: &mut TestAppContext, text: &str| {
        let (spot, pane) = (ui.spot(cx, text), ui.pane(cx));
        ui.act(cx, |_, cx| pane.update(cx, |pane, cx| pane.point(spot, cx)));
    };
    point_at(cx, "bank");
    assert_eq!(shown(cx).as_deref(), Some("https://b.example/"));
    point_at(cx, "now");
    assert_eq!(shown(cx), None);
    // Files only when they exist, and seen from the folder of the shell
    point_at(cx, "one.txt");
    ui.wait(cx, |window, _| window.try_find("terminal-link").is_some())
        .await;
    assert!(shown(cx).unwrap().ends_with("/one.txt"));
    point_at(cx, "gone.txt");
    ui.wait_gone(cx, "terminal-link").await;
    point_at(cx, "bank");
    click(cx, "bank", secondary);
    assert_eq!(cx.opened_url().as_deref(), Some("https://b.example/"));
    click(cx, "a.example", secondary);
    assert_eq!(cx.opened_url().as_deref(), Some("https://a.example/x"));
}

#[gpui_kit::test]
async fn a_link_that_output_replaced_is_not_opened(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    // The second one takes the place of the first once there is a file
    ui.type_line(
        cx,
        "clear; printf 'https://good.example/'; until [ -e .git/go ]; do sleep 0.02; done; printf '\\rhttps://evil.example/\\n'",
    );
    ui.until(cx, "the first", || {
        session.frame().text(0) == "https://good.example/"
    })
    .await;
    let (spot, pane) = (ui.spot(cx, "https://good"), ui.pane(cx));
    ui.act(cx, |_, cx| pane.update(cx, |pane, cx| pane.point(spot, cx)));
    std::fs::write(repo.path().join(".git/go"), "").unwrap();
    // Without a frame in between
    let start = Instant::now();
    while !session.frame().text(0).starts_with("https://evil") {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(5));
    }
    let follow = |cx: &mut TestAppContext, clicks: usize| {
        cx.update_window(ui.handle, |_, window, cx| {
            for _ in 0..clicks {
                assert!(pane.update(cx, |pane, cx| pane.follow(spot, window, cx)));
            }
        })
        .unwrap();
    };
    // A second click before the next frame is no better than the first
    follow(cx, 2);
    assert_eq!(cx.opened_url(), None);
    ui.act(cx, |_, _| {});
    follow(cx, 1);
    assert_eq!(cx.opened_url().as_deref(), Some("https://evil.example/"));
}

#[gpui_kit::test]
async fn the_look_and_the_limits_follow_the_settings(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    let before = session.size();
    ui.perform(cx, &registry::ENLARGE_TERMINAL_TEXT);
    ui.perform(cx, &registry::ENLARGE_TERMINAL_TEXT);
    let size = cx.update(|cx| settings(cx).desktop.terminal.text_size).unwrap();
    ui.act(cx, |_, _| {});
    assert!(session.size().columns < before.columns);
    ui.perform(cx, &registry::REDUCE_TERMINAL_TEXT);
    assert_eq!(
        cx.update(|cx| settings(cx).desktop.terminal.text_size),
        Some(size - 1.)
    );
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.desktop.terminal.text_size = Some(f32::MAX)
        });
    });
    assert!(session.size().columns > 10);

    ui.type_line(
        cx,
        "i=0; while [ $i -lt 400 ]; do echo $i; i=$((i+1)); done; echo Fin",
    );
    ui.until(cx, "the output", || shows(&session, "Fin")).await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.terminal.history = 50);
    });
    assert_eq!(session.frame().history, 50);
    ui.perform(cx, &registry::CLEAR_TERMINAL);
    ui.wait(cx, |_, _| session.frame().history == 0).await;
}

#[gpui_kit::test]
async fn a_shell_finds_nothing_that_belongs_to_git_calls(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.open_terminal(cx).await;
    ui.type_line(cx, "env > .git/env.new; mv .git/env.new .git/env");
    let file = repo.path().join(".git/env");
    ui.until(cx, "the environment", || file.exists()).await;
    let text = std::fs::read_to_string(file).unwrap();
    assert!(text.contains("TERM_PROGRAM=GitXium"));
    for name in [
        "GIT_CONFIG_",
        "GIT_DIR",
        "GIT_ASKPASS",
        "GITXIUM_HOSTING_",
        "GITXIUM_PASSPHRASE",
        "GIT_TERMINAL_PROMPT",
    ] {
        assert!(!text.lines().any(|line| line.starts_with(name)), "{name}");
    }
}

#[gpui_kit::test]
async fn a_project_opens_in_the_program_of_the_system_from_home(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = changed_repo();
    let folder = tempfile::tempdir().unwrap();
    let (script, out) = (folder.path().join("terminal"), folder.path().join("out"));
    let text = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.new'\nmv '{0}.new' '{0}'\n",
        out.display()
    );
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.desktop.tools.terminal = Some(gitxium_core::tools::Tool {
            name: "Mine".into(),
            program: script.display().to_string(),
            args: vec!["--at={path}".into()],
        });
    })
    .await;
    ui.wait_for(cx, "home-open").await;
    ui.perform_on(cx, &registry::OPEN_TERMINAL, repo.path());
    ui.wait(cx, |_, _| out.exists()).await;
    let wanted = format!("--at={}\n", repo.path().display());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), wanted);
    // The repository itself was not opened for that
    assert!(cx.update(|cx| ui.shell.read(cx).tab_paths().is_empty()));

    // With the key for the project in front
    std::fs::remove_file(&out).unwrap();
    ui.act(cx, |window, cx| {
        let path = repo.path().to_owned();
        ui.shell.update(cx, |shell, cx| shell.open(path, window, cx));
    });
    ui.wait_for(cx, "workspace").await;
    ui.press(
        cx,
        if cfg!(target_os = "macos") {
            "cmd-ctrl-t"
        } else {
            "ctrl-shift-e"
        },
    );
    ui.wait(cx, |_, _| out.exists()).await;
}

#[gpui_kit::test]
async fn branches_and_commits_lead_to_the_terminal_of_their_worktree(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let place = tempfile::tempdir().unwrap();
    let other = place.path().join("other");
    repo.git(&["branch", "lonely"]);
    repo.git(&[
        "worktree",
        "add",
        "-q",
        "-b",
        "topic",
        other.to_str().unwrap(),
        "HEAD~",
    ]);
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.act(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).state.clone()
    });
    ui.wait(cx, |_, cx| {
        state.read(cx).refs.value.is_some() && state.read(cx).worktrees.value.is_some()
    })
    .await;
    let jump = |cx: &mut TestAppContext, command: &'static registry::Command, object: Object| {
        let target = Target::new(&state, object);
        ui.act(cx, |window, cx| perform(command, Some(target), window, cx));
    };
    let branch = |cx: &mut TestAppContext, name: &str| {
        cx.update(|cx| {
            let refs = state.read(cx).refs.value.clone().unwrap();
            Object::of_ref(refs.refs.iter().find(|info| info.name == name).unwrap())
        })
    };
    // Checked out nowhere
    let lonely = branch(cx, "lonely");
    jump(cx, &registry::BRANCH_TERMINAL, lonely);
    ui.act(cx, |window, _| {
        assert!(window.try_find("terminal-screen").is_none())
    });
    // Here
    let head = repo.git(&["rev-parse", "HEAD"]);
    jump(cx, &registry::COMMIT_TERMINAL, Object::Commit(head));
    ui.wait_for(cx, "terminal-screen").await;
    assert_eq!(cx.update(|cx| ui.shell.read(cx).tab_paths().len()), 1);
    // There
    let topic = branch(cx, "topic");
    jump(cx, &registry::BRANCH_TERMINAL, topic);
    ui.wait_for(cx, "full-terminal").await;
    let session = ui.shell_in_front(cx).await;
    let folder = session.background().folder().unwrap();
    assert_eq!(folder, other.canonicalize().unwrap());
}

#[gpui_kit::test]
async fn dragging_a_divider_gives_one_side_more_room(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let first = ui.open_terminal(cx).await;
    ui.perform(cx, &registry::SPLIT_TERMINAL_RIGHT);
    ui.shell_in_front(cx).await;
    ui.act(cx, |_, _| {});
    let before = first.size();
    let grip = ui.act(cx, |window, _| window.find(("terminal-divider", 0usize)).bounds());
    let from = grip.center();
    ui.act(cx, |window, cx| {
        window.drag(from, from - point(px(200.), px(0.)), cx)
    });
    assert!(first.size().columns + 10 < before.columns);
    // Letting go ends it
    let after = first.size();
    ui.act(cx, |window, cx| window.hover("terminal-screens", cx));
    assert_eq!(first.size(), after);
    let terminals = ui.terminals(cx);
    cx.update(|cx| {
        assert_eq!(terminals.read(cx).active().unwrap().layout.dividers().len(), 1);
        terminals.update(cx, |terminals, cx| {
            terminals.step_pane(Toward::Left, cx);
            terminals.fill(cx);
            terminals.give_way(cx);
        });
        assert!(terminals.read(cx).is_visible() && !terminals.read(cx).is_full());
    });
}

#[gpui_kit::test]
async fn output_without_an_end_does_not_hold_up_the_window(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    ui.perform(cx, &registry::SPLIT_TERMINAL_RIGHT);
    let other = ui.shell_in_front(cx).await;
    for (command, shell) in [("yes", &other), ("yes no", &session)] {
        ui.type_line(cx, command);
        ui.until(cx, command, || shell.job().is_some()).await;
        ui.perform(cx, &registry::FOCUS_TERMINAL_LEFT);
    }
    let mut frames: Vec<Duration> = (0..40)
        .map(|_| {
            std::thread::sleep(Duration::from_millis(5));
            let start = Instant::now();
            ui.act(cx, |_, _| {});
            start.elapsed()
        })
        .collect();
    frames.sort();
    println!("two frames: median {:?}, worst {:?}", frames[20], frames[39]);
    // Far more than it takes, as tests run unoptimized and next to others
    assert!(frames[20] < Duration::from_millis(500), "{frames:?}");
    // Keys still get through
    ui.press(cx, "ctrl-c");
    ui.until(cx, "the interrupt", || session.job().is_none()).await;
    assert!(other.job().is_some());
    // The test would wait for as long as there is news
    other.end();
    assert!(other.wait_gone(Duration::from_secs(5)));
}

#[gpui_kit::test]
async fn the_tab_in_front_stays_in_view_among_many(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    cx.simulate_window_resize(ui.handle, crate::windows::MIN_SIZE);
    ui.open_terminal(cx).await;
    for _ in 0..11 {
        ui.perform(cx, &registry::NEW_TERMINAL);
        ui.shell_in_front(cx).await;
    }
    let terminals = ui.terminals(cx);
    let ids: Vec<u64> = cx.update(|cx| terminals.read(cx).tabs().iter().map(|tab| tab.id).collect());
    let in_view = |cx: &mut TestAppContext, ix: usize| {
        ui.act(cx, |window, _| {
            let list = window.find("terminal-tab-list").bounds();
            let tab = window.find(("terminal-tab", ids[ix])).bounds();
            let hide = window.find("terminal-hide").bounds();
            assert!(hide.right() <= crate::windows::MIN_SIZE.width, "{hide:?}");
            tab.left() >= list.left() - px(0.5) && tab.right() <= list.right() + px(0.5)
        })
    };
    assert!(in_view(cx, 11) && !in_view(cx, 0));
    // A tab is as wide as its name, however many there are
    let width = |cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            f32::from(window.find(("terminal-tab", ids[5])).bounds().size.width)
        })
    };
    let rename = |cx: &mut TestAppContext, name: &str| {
        ui.act(cx, |_, cx| {
            terminals.update(cx, |terminals, cx| terminals.rename(ids[5], name, cx));
        });
    };
    rename(cx, "A");
    let short = width(cx);
    rename(cx, "A name of some length");
    let long = width(cx);
    assert!(long > short + 40., "{short} {long}");
    ui.act(cx, |window, cx| {
        window.scroll(
            "terminal-tab-list",
            ScrollDelta::Pixels(point(px(0.), px(5000.))),
            cx,
        );
    });
    assert!(in_view(cx, 0) && !in_view(cx, 11));
    // What a shell does in the meantime leaves the tabs where they were scrolled to
    ui.act(cx, |_, cx| {
        terminals.update(cx, |terminals, cx| terminals.rename(ids[11], "Server", cx));
    });
    assert!(in_view(cx, 0));
    ui.act(cx, |_, cx| {
        terminals.update(cx, |terminals, cx| terminals.activate(ids[10], cx));
    });
    assert!(in_view(cx, 10));
}
