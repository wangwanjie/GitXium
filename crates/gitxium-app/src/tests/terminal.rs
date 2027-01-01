//! The terminal panel with real shells.
#![cfg(unix)]

use gitxium_terminal::Session;
use gpui_kit::{ClipboardItem, EntityInputHandler as _};

use super::*;
use crate::{
    actions::registry,
    terminal::Terminals,
    views::terminal::{PaneView, TerminalPanel},
};

/// The key that closes the terminal it is pressed in. Plain Ctrl with a letter belongs to the shell.
pub(super) const CLOSE: &str = if cfg!(target_os = "macos") {
    "cmd-w"
} else {
    "ctrl-shift-w"
};

impl Ui {
    pub(super) fn terminals(&self, cx: &mut TestAppContext) -> Entity<Terminals> {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            let state = workspace.read(cx).state.clone();
            state.read(cx).terminals.clone()
        })
    }

    fn panel(&self, cx: &mut TestAppContext) -> Entity<TerminalPanel> {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            workspace.read(cx).terminal_panel().unwrap()
        })
    }

    pub(super) fn session(&self, cx: &mut TestAppContext) -> Option<std::rc::Rc<Session>> {
        let terminals = self.terminals(cx);
        cx.update(|cx| terminals.read(cx).active_pane()?.session().cloned())
    }

    /// Opens the terminal with its key and waits for the shell.
    pub(super) async fn open_terminal(&self, cx: &mut TestAppContext) -> std::rc::Rc<Session> {
        self.press(cx, "ctrl-`");
        self.wait_for(cx, "terminal-screen").await;
        self.shell_in_front(cx).await
    }

    /// Waits until the shell of the pane in front has started.
    pub(super) async fn shell_in_front(&self, cx: &mut TestAppContext) -> std::rc::Rc<Session> {
        let terminals = self.terminals(cx);
        self.wait(cx, |_, cx| {
            let pane = terminals.read(cx).active_pane();
            pane.is_some_and(|pane| pane.session().is_some())
        })
        .await;
        self.session(cx).unwrap()
    }

    /// The screen of the shell in front.
    pub(super) fn pane(&self, cx: &mut TestAppContext) -> Entity<PaneView> {
        let panel = self.panel(cx);
        cx.update(|cx| panel.read(cx).front(cx).unwrap())
    }

    /// Copying may take long, so it happens in the background.
    async fn wait_copied(&self, cx: &mut TestAppContext, wanted: &str) {
        self.wait(cx, |_, cx| {
            let copied = cx.read_from_clipboard().and_then(|item| item.text());
            copied.is_some_and(|text| text.trim() == wanted)
        })
        .await;
    }

    /// Lets the shell work in real time while the test's clock stands still.
    pub(super) async fn until(&self, cx: &mut TestAppContext, what: &str, mut ready: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ready() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out: {what}");
            std::thread::sleep(Duration::from_millis(10));
            self.act(cx, |_, _| {});
        }
    }

    pub(super) fn type_line(&self, cx: &mut TestAppContext, line: &str) {
        self.act(cx, |window, cx| window.input(line, cx));
        self.press(cx, "enter");
    }
}

pub(super) fn shows(session: &Session, line: &str) -> bool {
    session.frame().screen().lines().any(|shown| shown.trim() == line)
}

#[gpui_kit::test]
async fn a_terminal_opens_in_the_worktree_and_its_changes_appear(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    let session = ui.open_terminal(cx).await;
    ui.type_line(cx, "pwd -P > .git/where; echo hi > made-here.txt");
    ui.until(cx, "the file", || repo.path().join("made-here.txt").exists())
        .await;
    let place = std::fs::read_to_string(repo.path().join(".git/where")).unwrap();
    assert_eq!(
        std::path::Path::new(place.trim()),
        repo.path().canonicalize().unwrap()
    );
    // The file watcher reports it like a change by any other program
    ui.wait_for(cx, "change:made-here.txt").await;

    // The number of cells follows the size of the panel
    let size = session.size();
    assert!(size.columns > 80 && size.rows > 5, "{size:?}");
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(900.), px(1000.)));
    ui.act(cx, |_, _| {});
    assert!(session.size().columns < size.columns);
    ui.type_line(cx, "stty size > .git/size");
    let file = repo.path().join(".git/size");
    let wanted = format!("{} {}", session.size().rows, session.size().columns);
    ui.until(cx, "the size", || {
        std::fs::read_to_string(&file).is_ok_and(|size| size.trim() == wanted)
    })
    .await;
}

#[gpui_kit::test]
async fn keys_belong_to_the_shell_while_it_has_the_keyboard(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    let session = ui.open_terminal(cx).await;
    ui.act(cx, |window, cx| window.input("echo twox", cx));
    ui.press(cx, "backspace");
    ui.press(cx, "enter");
    ui.until(cx, "the output", || shows(&session, "two")).await;
    ui.type_line(cx, "cat");
    ui.until(cx, "cat", || session.job().as_deref() == Some("cat"))
        .await;
    // Not "back" and not the next field
    ui.press(cx, "escape");
    ui.press(cx, "tab");
    ui.wait_for(cx, "terminal-screen").await;
    ui.press(cx, "ctrl-c");
    ui.until(cx, "the interrupt", || session.job().is_none()).await;
    // Nothing was staged by the letters typed
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");

    // The key that opened it gives the keyboard back; the shell goes on
    ui.press(cx, "ctrl-`");
    ui.wait_gone(cx, "terminal-screen").await;
    assert!(!session.has_exited());
    ui.press(cx, "ctrl-`");
    ui.wait_for(cx, "terminal-screen").await;
    assert!(std::rc::Rc::ptr_eq(&session, &ui.session(cx).unwrap()));
}

#[gpui_kit::test]
async fn a_terminal_never_opens_behind_something_else(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    ui.click(cx, "unstaged:one.txt");
    ui.wait_for(cx, "diff-body").await;
    ui.press(cx, "shift-f11");
    ui.wait_for(cx, "full-diff").await;
    let diff = ui.act(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.read(cx).shown_diff(cx).unwrap()
    });
    ui.open_terminal(cx).await;
    ui.wait_gone(cx, "full-diff").await;
    assert!(cx.update(|cx| !diff.read(cx).is_full()));
    let panel = ui.panel(cx);
    assert!(ui.act(cx, |window, cx| panel.read(cx).has_focus(window, cx)));

    ui.click(cx, "unstaged:one.txt");
    ui.toggle_preview(cx);
    ui.wait_for(cx, "quick-preview").await;
    ui.press(cx, "ctrl-`");
    ui.wait_gone(cx, "quick-preview").await;
    assert!(ui.act(cx, |window, cx| panel.read(cx).has_focus(window, cx)));
}

#[gpui_kit::test]
async fn composed_text_reaches_the_shell_only_when_it_is_done(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    let panel = ui.pane(cx);
    ui.act(cx, |window, cx| {
        panel.update(cx, |panel, cx| {
            panel.replace_and_mark_text_in_range(None, "zhong wen", None, window, cx);
            assert_eq!(panel.marked_text_range(window, cx), Some(0..9));
        });
    });
    // Enter belongs to the input method now
    ui.press(cx, "enter");
    ui.act(cx, |window, cx| {
        panel.update(cx, |panel, cx| {
            panel.replace_text_in_range(None, "printf '中文\\n'", window, cx);
            assert_eq!(panel.marked_text_range(window, cx), None);
        });
    });
    ui.press(cx, "enter");
    ui.until(cx, "the text", || shows(&session, "中文")).await;
    assert!(!session.frame().screen().contains("zhong"));
}

#[gpui_kit::test]
async fn text_is_selected_copied_and_pasted(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    ui.type_line(cx, "clear; echo copy-me");
    ui.until(cx, "the output", || shows(&session, "copy-me")).await;
    let row = (0..10)
        .find(|row| session.frame().text(*row) == "copy-me")
        .unwrap();
    let area = ui.act(cx, |window, _| window.find("terminal-screen").bounds());
    let height = f32::from(area.size.height) / f32::from(session.size().rows + 1);
    let line = area.origin + point(px(9.), px(4. + height * (row as f32 + 0.5)));
    ui.act(cx, |window, cx| {
        window.drag(line, line + point(px(400.), px(0.)), cx)
    });
    let selected = session.background().selected_text();
    assert_eq!(selected.as_deref().map(str::trim), Some("copy-me"));
    let (copy, paste) = if cfg!(target_os = "macos") {
        ("cmd-c", "cmd-v")
    } else {
        ("ctrl-shift-c", "ctrl-shift-v")
    };
    ui.press(cx, copy);
    ui.wait_copied(cx, "copy-me").await;
    cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("echo pasted".into())));
    ui.press(cx, paste);
    ui.press(cx, "enter");
    ui.until(cx, "the pasted command", || shows(&session, "pasted"))
        .await;
}

#[gpui_kit::test]
async fn closing_asks_only_while_something_runs_and_leaves_no_process(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let first = ui.open_terminal(cx).await;
    ui.act(cx, |window, cx| {
        crate::actions::perform(&registry::NEW_TERMINAL, None, window, cx)
    });
    let terminals = ui.terminals(cx);
    ui.wait(cx, |_, cx| terminals.read(cx).tabs().len() == 2).await;
    let second = ui.shell_in_front(cx).await;
    ui.type_line(cx, "sleep 303");
    ui.until(cx, "sleep", || second.job().is_some()).await;
    let ids: Vec<u64> = cx.update(|cx| terminals.read(cx).tabs().iter().map(|tab| tab.id).collect());

    // An idle shell goes at once
    let idle = gpui_kit::ElementId::from(("terminal-tab", ids[0]));
    ui.act(cx, |window, cx| window.within(idle).click("close-terminal", cx));
    ui.until(cx, "the first shell", || first.wait_gone(Duration::ZERO))
        .await;
    let busy = gpui_kit::ElementId::from(("terminal-tab", ids[1]));
    ui.act(cx, |window, cx| window.within(busy).click("close-terminal", cx));
    ui.wait_for(cx, "dialog").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    assert!(second.job().is_some());

    // The key is about the terminal, and asks the same question
    ui.press(cx, CLOSE);
    ui.wait_for(cx, "dialog").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    assert!(second.job().is_some());

    // Closing the tab of the repository names the program and can end it
    ui.perform(cx, &registry::CLOSE_TAB);
    ui.wait_for(cx, "stop-work").await;
    ui.click(cx, "stop-work");
    ui.until(cx, "the second shell", || second.wait_gone(Duration::ZERO))
        .await;
    ui.wait_for(cx, "home-open").await;
}

#[gpui_kit::test]
async fn a_shell_moves_to_another_window_with_its_tab(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let paths = vec![b.path().to_owned(), a.path().to_owned()];
    let mut ui = Ui::open(cx, paths, |_| {}).await;
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 2)
        .await;
    ui.wait_for(cx, "workspace").await;
    let session = ui.open_terminal(cx).await;
    ui.type_line(cx, "sleep 306");
    ui.until(cx, "sleep", || session.job().is_some()).await;
    // Nothing is lost by moving, so nothing is asked
    ui.perform(cx, &registry::MOVE_TO_NEW_WINDOW);
    ui.wait_windows(cx, 2).await;
    ui.look_at(cx, 1);
    ui.wait_for(cx, "terminal-screen").await;
    assert!(std::rc::Rc::ptr_eq(&session, &ui.session(cx).unwrap()));
    assert!(session.job().is_some());
}

#[gpui_kit::test]
async fn quitting_ends_every_shell(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    let session = ui.open_terminal(cx).await;
    ui.type_line(cx, "sleep 304");
    ui.until(cx, "sleep", || session.job().is_some()).await;
    cx.quit();
    assert!(session.wait_gone(Duration::ZERO));
}
