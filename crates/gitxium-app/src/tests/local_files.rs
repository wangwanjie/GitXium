//! Files that should not bother anybody: kept on this computer, no longer tracked, without a visible change, or locked.

use std::time::{Duration, SystemTime};

use gitxium_core::local_files::LocalState;

use super::*;
use crate::actions::registry;

const BASE: &str = "url=prod\n\n\n\n\nlast=1\n";
const LOCAL: &str = "url=mine\n\n\n\n\nlast=1\n";

/// `cfg` has a local change, and `side` a new version of it.
fn with_config(theirs: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("cfg", BASE, "Base");
    repo.commit("other", "1\n", "Other");
    repo.git(&["checkout", "-qb", "side"]);
    repo.commit("cfg", theirs, "Theirs");
    repo.git(&["checkout", "-q", "main"]);
    repo.write("cfg", LOCAL);
    repo
}

impl Ui {
    fn local_states(&self, cx: &mut TestAppContext) -> Vec<LocalState> {
        self.act(cx, |_, cx| {
            let state = self.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            let files = state.read(cx).local_files();
            files.iter().map(|file| file.state).collect()
        })
    }
}

#[gpui_kit::test]
async fn a_change_is_kept_here_and_makes_way_for_a_new_version(cx: &mut TestAppContext) {
    let repo = with_config(&BASE.replace("last=1", "last=2"));
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:cfg").await;
    ui.act(cx, |window, cx| window.right_click(id("unstaged:cfg"), cx));
    ui.choose(cx, "Keep my changes on this computer only");
    ui.wait_gone(cx, "unstaged:cfg").await;
    ui.wait_for(cx, "local-bar").await;
    ui.settle(cx).await;
    assert_eq!(ui.local_states(cx), [LocalState::Kept]);

    // What differs is a click away
    ui.click(cx, "local-bar");
    ui.wait_for(cx, "local:cfg").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "local-files").await;

    ui.act(cx, |window, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let refs = state.read(cx).refs.value.clone().unwrap();
        let side = refs.find("refs/heads/side").unwrap().clone();
        crate::commands::switch_to(&state, &side, window, cx);
    });
    ui.wait_visible(cx, "error-way-on").await;
    assert_eq!(repo.read("cfg"), LOCAL);
    ui.click(cx, "error-way-on");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    let both = LOCAL.replace("last=1", "last=2");
    ui.wait(cx, |_, _| repo.read("cfg") == both).await;
    ui.settle(cx).await;
    assert_eq!(repo.git(&["branch", "--show-current"]), "side");
    assert_eq!(ui.local_states(cx), [LocalState::Kept]);
}

#[gpui_kit::test]
async fn an_overlap_is_told_and_settled_in_the_list(cx: &mut TestAppContext) {
    let repo = with_config(&BASE.replace("prod", "theirs"));
    repo.repo.keep_local(&["cfg".into()]).unwrap();
    repo.repo.setting_local_files_aside(&[]).switch("side").unwrap();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "local-bar").await;
    assert_eq!(ui.local_states(cx), [LocalState::Overlaps]);
    ui.perform(cx, &registry::LOCAL_FILES);
    ui.wait_for(cx, "local-confirm").await;
    ui.settle(cx).await;
    ui.click(cx, "local-confirm");
    ui.wait_gone(cx, "local-confirm").await;
    ui.settle(cx).await;
    assert_eq!(ui.local_states(cx), [LocalState::Kept]);
    ui.click(cx, "local-track");
    ui.wait_for(cx, "unstaged:cfg").await;
    assert_eq!(repo.read("cfg"), LOCAL);
}

#[gpui_kit::test]
async fn simple_mode_offers_it_as_well(cx: &mut TestAppContext) {
    let repo = with_config(BASE.trim_end());
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:cfg").await;
    ui.act(cx, |window, cx| window.right_click(id("change:cfg"), cx));
    ui.choose(cx, "Keep my changes on this computer only");
    ui.wait_gone(cx, "change:cfg").await;
    ui.wait_for(cx, "local-bar").await;
}

#[gpui_kit::test]
async fn files_that_should_not_be_tracked_are_listed_and_taken_out(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.git(&["config", "core.excludesFile", ""]);
    repo.commit(".env", "A=1\n", "Secrets");
    repo.commit("a.log", "1\n", "Log");
    repo.write("b.log", "2\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:b.log").await;
    // A rule that matches tracked files offers to stop tracking them
    ui.act(cx, |window, cx| window.right_click(id("unstaged:b.log"), cx));
    ui.choose(cx, "Ignore…");
    ui.wait(cx, |window, _| window.try_find(("choice", 1usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.click(("choice", 1usize), cx));
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "staged:a.log").await;
    assert_eq!(repo.read("a.log"), "1\n");
    assert_eq!(repo.read(".gitignore"), "*.log\n");

    ui.perform(cx, &registry::UNTRACK);
    ui.wait(cx, |window, cx| {
        use gpui_kit::component::WindowExt as _;
        window.has_active_dialog(cx)
    })
    .await;
    ui.press(cx, "escape");
    ui.settle(cx).await;
    assert_eq!(repo.git(&["ls-files"]), ".env\n.gitignore");
}

#[gpui_kit::test]
async fn line_endings_are_marked_and_brought_back_in_one_step(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    for name in ["a.txt", "b.txt"] {
        repo.commit(name, "one\ntwo\n", name);
        repo.write(name, "one\r\ntwo\r\n");
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "phantom-bar").await;
    ui.click(cx, "phantom-bar");
    ui.wait_for(cx, "restore-line-endings").await;
    ui.settle(cx).await;
    ui.click(cx, "restore-line-endings");
    ui.wait_gone(cx, "phantom-bar").await;
    assert_eq!(repo.read("a.txt"), "one\ntwo\n");
    assert!(repo.repo.status().unwrap().is_clean());
}

/// Elsewhere processes of other tests are in the way of a clear answer.
#[cfg(unix)]
#[gpui_kit::test]
async fn a_leftover_lock_is_removed_and_the_operation_repeated(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let lock = repo.path().join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    let file = std::fs::File::options().write(true).open(&lock).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(600))
        .unwrap();
    drop(file);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state.read(cx).status().is_some()
    })
    .await;
    ui.perform(cx, &registry::STAGE_ALL);
    ui.wait_visible(cx, "error-way-on").await;
    ui.click(cx, "error-way-on");
    ui.wait_for(cx, "ok").await;
    assert!(lock.exists());
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| !lock.exists()).await;
    ui.wait(cx, |_, _| {
        !repo.git(&["diff", "--cached", "--name-only"]).is_empty()
    })
    .await;
}
