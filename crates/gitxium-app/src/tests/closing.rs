//! Nothing that runs or exists only in a window disappears without a question, however it is closed.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use gitxium_core::{ErrorCode, GitError};
use gpui_kit::VisualTestContext;

use super::*;
use crate::{actions::registry, closing, commands, state::Op, windows};

impl Ui {
    /// Presses the close button the system draws. Returns whether the window went away.
    fn system_close(&self, cx: &mut TestAppContext) -> bool {
        let closes = VisualTestContext::from_window(self.handle, cx).simulate_close();
        if closes {
            // Which is what the system does next
            self.act(cx, |window, _| window.remove_window());
        }
        closes
    }

    pub(super) fn shown_text(&self, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            let work = windows::all(cx).iter().flat_map(|window| {
                let shell = windows::shell_of(window.id(), cx).unwrap();
                shell.read(cx).at_stake(None, cx)
            });
            work.map(|work| work.text).collect()
        })
    }
}

#[gpui_kit::test]
async fn changed_files_alone_never_ask(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &b).await;
    ui.wait_for(cx, "change:one.txt").await;
    assert!(ui.system_close(cx));
    ui.look_at(cx, 0);
    ui.wait_windows(cx, 1).await;
    ui.press(cx, primary!("w"));
    ui.wait_for(cx, "home-open").await;
}

#[gpui_kit::test]
async fn a_written_message_is_asked_about_in_every_way_of_closing(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.open_beside(cx, &b).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Not yet");
    for way in [&registry::CLOSE_TAB, &registry::CLOSE_WINDOW, &registry::QUIT] {
        ui.perform(cx, way);
        ui.wait_for(cx, "discard-and-close").await;
        // The safe answer has the keyboard
        assert!(ui.is_focused(cx, "keep-open"), "{way:?}");
        ui.press(cx, "enter");
        ui.wait_gone(cx, "dialog").await;
        assert_eq!(ui.message(cx), "Not yet");
    }
    assert!(!ui.system_close(cx));
    ui.wait_for(cx, "discard-and-close").await;
    // Asking again while the question is open changes nothing
    cx.update(|cx| closing::request(closing::What::App, cx));
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    assert_eq!(ui.window_count(cx), 2);

    ui.perform(cx, &registry::CLOSE_WINDOW);
    ui.wait_for(cx, "discard-and-close").await;
    ui.click(cx, "discard-and-close");
    ui.look_at(cx, 0);
    ui.wait_windows(cx, 1).await;
    assert_eq!(ui.tab_paths(cx), [vec![a.path().to_owned()]]);
}

#[gpui_kit::test]
async fn quitting_looks_into_every_window(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "In the first window");
    ui.open_beside(cx, &b).await;
    let stake = ui.shown_text(cx);
    assert_eq!(stake.len(), 1, "{stake:?}");
    // The question appears in the window in front although the other one holds the text
    ui.act(cx, |window, _| window.activate_window());
    ui.perform(cx, &registry::QUIT);
    ui.wait_for(cx, "discard-and-close").await;
    ui.click(cx, "keep-open");
    ui.look_at(cx, 0);
    assert_eq!(ui.message(cx), "In the first window");
}

#[gpui_kit::test]
async fn closing_waits_for_running_work_and_then_goes_on(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let ui = Ui::repo(cx, &a, true).await;
    ui.open_tab(cx, b.path()).await;
    let state = ui.state(cx);
    // Nothing runs in the background until the test waits, so the work is still pending when closing is asked for
    ui.act(cx, |window, cx| {
        commands::run(&state, Op::new("tag.create"), cx, |repo| {
            repo.create_tag("finished", "HEAD", None)
        });
        ui.shell.update(cx, |shell, cx| shell.close_active(window, cx));
    });
    assert_eq!(ui.tab_paths(cx)[0].len(), 2);
    assert!(ui.has_dialog(cx));
    ui.wait(cx, |_, cx| windows::all(cx)[0].tabs.len() == 1).await;
    assert_eq!(b.git(&["tag", "--list"]), "finished");
    assert_eq!(ui.tab_paths(cx), [vec![a.path().to_owned()]]);
    ui.wait_gone(cx, "dialog").await;
}

#[gpui_kit::test]
async fn long_work_can_be_stopped_before_closing(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.open_tab(cx, repo.path()).await;
    let state = ui.state(cx);
    let stopped = Arc::new(AtomicBool::new(false));
    let seen = stopped.clone();
    ui.act(cx, |window, cx| {
        state.update(cx, |state, cx| {
            let work = state.run(Op::network("push"), cx, move |_, cancel, _| {
                seen.store(cancel.is_cancelled(), Ordering::SeqCst);
                Err::<(), _>(GitError::new(ErrorCode::Cancelled, "stopped"))
            });
            work.detach();
        });
        ui.shell.update(cx, |shell, cx| shell.close_active(window, cx));
    });
    ui.click(cx, "stop-work");
    ui.wait_for(cx, "home-open").await;
    assert!(stopped.load(Ordering::SeqCst));
}

#[gpui_kit::test]
async fn an_unsaved_conflict_result_moves_and_is_asked_about(cx: &mut TestAppContext) {
    let (a, b) = (conflicted_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, false).await;
    ui.open_tab(cx, b.path()).await;
    ui.press(cx, "ctrl-tab");
    ui.wait_for(cx, "conflict-result").await;
    ui.click(cx, "conflict-result");
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("by hand", cx));
    ui.perform(cx, &registry::MOVE_TO_NEW_WINDOW);
    ui.wait_windows(cx, 2).await;
    ui.wait(cx, |_, cx| windows::all(cx)[1].tabs.len() == 1).await;
    // The window it was typed in is gone, and the result can still be edited and saved
    ui.look_at(cx, 0);
    ui.act(cx, |window, _| window.remove_window());
    ui.look_at(cx, 0);
    ui.wait_for(cx, "conflict-result").await;
    assert_eq!(ui.result(cx, "note.txt"), "by hand");
    assert!(!ui.system_close(cx));
    ui.wait_for(cx, "keep-open").await;
    ui.click(cx, "keep-open");
    ui.wait_gone(cx, "dialog").await;
    ui.click(cx, "conflict-result");
    ui.press(cx, primary!("a"));
    ui.act(cx, |window, cx| window.input("in the new window", cx));
    ui.click(cx, "save-resolution");
    ui.wait_gone(cx, "conflict-view").await;
    assert_eq!(a.read("note.txt").trim_end(), "in the new window");
    // Saved, so there is nothing left to ask about
    ui.wait(cx, |_, cx| ui.shell.read(cx).at_stake(None, cx).is_empty())
        .await;
}

#[gpui_kit::test]
async fn a_rearrangement_in_an_open_dialog_counts_as_unsaved(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    for (text, subject) in [("1\n", "First"), ("2\n", "Second"), ("3\n", "Third")] {
        repo.commit("one.txt", text, subject);
    }
    let base = repo.git(&["rev-parse", "HEAD~2"]);
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::organize_history(&state, base, window, cx);
    });
    ui.wait_for(cx, "draft:0").await;
    assert_eq!(ui.shown_text(cx), Vec::<String>::new());
    ui.press(cx, "alt-down");
    assert_eq!(ui.shown_text(cx).len(), 1);
    assert!(!ui.system_close(cx));
    ui.wait_for(cx, "keep-open").await;
    ui.click(cx, "keep-open");
    // Back in the plan, as it was
    ui.wait_gone(cx, "keep-open").await;
    ui.wait_for(cx, "draft:0").await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Third");
}

#[gpui_kit::test]
async fn a_closed_tab_lets_go_of_its_repository(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.click(cx, "change:one.txt");
    ui.settle(cx).await;
    let state = ui.state(cx).downgrade();
    ui.press(cx, primary!("w"));
    ui.wait_for(cx, "home-open").await;
    // Watching it would otherwise go on, and the system only allows so many
    ui.wait(cx, |_, _| state.upgrade().is_none()).await;
}

#[gpui_kit::test]
async fn an_open_question_comes_back_to_the_front(cx: &mut TestAppContext) {
    let (a, b) = (changed_repo(), changed_repo());
    let mut ui = Ui::repo(cx, &a, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "In the first window");
    let first = ui.handle;
    ui.act(cx, |window, _| window.activate_window());
    ui.perform(cx, &registry::QUIT);
    ui.wait_for(cx, "discard-and-close").await;
    ui.open_beside(cx, &b).await;
    ui.act(cx, |window, _| window.activate_window());
    assert!(cx.update(|cx| cx.active_window()) != Some(first));
    ui.perform(cx, &registry::QUIT);
    ui.settle(cx).await;
    assert!(cx.update(|cx| cx.active_window()) == Some(first));
}
