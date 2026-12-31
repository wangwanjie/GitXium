//! What a slow operation shows, and what the next one does until it is through.

use gitxium_core::{ErrorCode, GitError, runner::Cancel, watch::RepoChange};
use gpui_kit::component::WindowExt as _;

use super::*;
use crate::{
    actions::{
        perform, registry,
        target::{Object, Target},
    },
    commands,
    state::Op,
};

/// A clean repository on `main`, with the branches `one` and `two`.
fn branches() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "First");
    repo.git(&["branch", "one"]);
    repo.git(&["branch", "two"]);
    repo
}

impl Ui {
    /// Double-clicks a branch, as far as the command is concerned.
    fn switch_to(&self, cx: &mut TestAppContext, name: &str) {
        let state = self.state(cx);
        self.act(cx, |window, cx| {
            let refs = state.read(cx).refs.value.clone().unwrap();
            let info = refs.find(&format!("refs/heads/{name}")).unwrap();
            let target = Target::new(&state, Object::of_ref(info));
            perform(&registry::SWITCH, Some(target), window, cx);
        });
    }

    async fn known(&self, cx: &mut TestAppContext) {
        let state = self.state(cx);
        self.wait(cx, |_, cx| {
            let state = state.read(cx);
            state.refs.value.is_some() && state.status().is_some() && !state.status.is_loading()
        })
        .await;
    }

    /// Lists an operation as running until it is released. Work that really blocks would stop the test as well, which
    /// runs everything on one thread.
    fn block(&self, cx: &mut TestAppContext, op: Op) -> u64 {
        let state = self.state(cx);
        self.act(cx, |_, cx| {
            state.update(cx, |state, cx| state.hold(op, Cancel::new(), cx))
        })
    }

    fn unblock(&self, cx: &mut TestAppContext, id: u64) {
        let state = self.state(cx);
        self.act(cx, |_, cx| state.update(cx, |state, cx| state.release(id, cx)));
    }

    fn running(&self, cx: &mut TestAppContext) -> String {
        self.act(cx, |window, _| {
            window.find("running-operation").label().unwrap().to_string()
        })
    }

    async fn idle(&self, cx: &mut TestAppContext) {
        let state = self.state(cx);
        self.wait(cx, |_, cx| state.read(cx).running.is_empty()).await;
    }
}

#[gpui_kit::test]
async fn impatient_clicks_switch_only_once(cx: &mut TestAppContext) {
    let repo = branches();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.known(cx).await;
    ui.switch_to(cx, "one");
    for name in ["two", "one", "two"] {
        ui.switch_to(cx, name);
        assert_eq!(ui.refusal(cx), "Wait until this is done: Switch branch · one");
    }
    ui.idle(cx).await;
    assert_eq!(repo.git(&["branch", "--show-current"]), "one");
    let entries = repo.repo.journal(20).unwrap();
    assert_eq!(entries.iter().filter(|entry| entry.action == "switch").count(), 1);
    // The way is free again
    ui.known(cx).await;
    ui.switch_to(cx, "two");
    ui.idle(cx).await;
    assert_eq!(repo.git(&["branch", "--show-current"]), "two");
}

#[gpui_kit::test]
async fn looking_for_changes_in_the_way_counts_as_switching(cx: &mut TestAppContext) {
    let repo = branches();
    repo.write("a.txt", "changed\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.known(cx).await;
    ui.switch_to(cx, "one");
    ui.switch_to(cx, "two");
    assert!(ui.refusal(cx).ends_with("· one"));
    ui.wait(cx, |_, _| repo.git(&["branch", "--show-current"]) == "one")
        .await;
    ui.idle(cx).await;
    assert_eq!(repo.git(&["branch", "--show-current"]), "one");
}

#[gpui_kit::test]
async fn a_slow_operation_is_shown_and_holds_others_back(cx: &mut TestAppContext) {
    let repo = branches();
    repo.write("a.txt", "changed\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.known(cx).await;
    ui.wait_for(cx, "unstaged:a.txt").await;
    let state = ui.state(cx);
    let done = ui.block(cx, Op::new("switch").on("one"));
    // Most are over before anyone could read it
    assert!(ui.act(cx, |window, _| window.try_find("running-operation").is_none()));
    ui.wait_for(cx, "running-operation").await;
    assert_eq!(ui.running(cx), "Switch branch · one");
    ui.act(cx, |window, cx| {
        assert_eq!(state.read(cx).switching_to(), Some("one"));
        // Nobody listens to a cancellation
        assert!(window.try_find("cancel-operation").is_none());
    });
    assert!(!ui.enabled(cx, &registry::CREATE_BRANCH));
    // Reading goes on, and so does staging, which waits in line
    assert!(ui.enabled(cx, &registry::REFRESH));
    assert!(ui.enabled(cx, &registry::STAGE_ALL));
    ui.perform(cx, &registry::CREATE_BRANCH);
    assert!(ui.refusal(cx).contains("Switch branch"));
    assert!(!ui.has_dialog(cx));
    ui.unblock(cx, done);
    ui.idle(cx).await;
    ui.wait_gone(cx, "running-operation").await;
    assert!(ui.enabled(cx, &registry::CREATE_BRANCH));
}

#[gpui_kit::test]
async fn nothing_is_committed_in_the_middle_of_a_switch(cx: &mut TestAppContext) {
    let repo = branches();
    repo.write("a.txt", "changed\n");
    repo.git(&["add", "-A"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:a.txt").await;
    ui.type_message(cx, "Too early");
    let done = ui.block(cx, Op::new("switch").on("one"));
    ui.press(cx, primary!("enter"));
    assert_eq!(ui.refusal(cx), "Wait until this is done: Switch branch · one");
    ui.unblock(cx, done);
    ui.idle(cx).await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "First");
    // The message is still there
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Too early").await;
}

#[gpui_kit::test]
async fn a_transfer_leaves_local_work_possible(cx: &mut TestAppContext) {
    let repo = branches();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.known(cx).await;
    let done = ui.block(cx, Op::network("fetch"));
    ui.wait_for(cx, "cancel-operation").await;
    ui.switch_to(cx, "one");
    assert_eq!(ui.refusal(cx), "");
    ui.wait(cx, |_, _| repo.git(&["branch", "--show-current"]) == "one")
        .await;
    ui.unblock(cx, done);
    ui.idle(cx).await;
}

#[gpui_kit::test]
async fn changes_noticed_during_an_operation_are_read_once(cx: &mut TestAppContext) {
    let repo = branches();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.known(cx).await;
    let state = ui.state(cx);
    let done = ui.block(cx, Op::new("switch").on("one"));
    let files = RepoChange {
        files: true,
        ..RepoChange::default()
    };
    let loading = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            state.update(cx, |state, cx| {
                state.notice(files, cx);
                state.status.is_loading()
            })
        })
    };
    assert!(!loading(&ui, cx));
    let before = ui.act(cx, |_, cx| state.read(cx).status_revision);
    // Hooks may take minutes, so it does not wait for the end forever
    cx.executor().advance_clock(Duration::from_secs(4));
    ui.wait(cx, |_, cx| state.read(cx).status_revision > before).await;
    // The end catches up at once
    ui.known(cx).await;
    assert!(!loading(&ui, cx));
    ui.unblock(cx, done);
    assert!(ui.act(cx, |_, cx| state.read(cx).status.is_loading()));
    // Without an operation there is nothing to wait for
    ui.known(cx).await;
    assert!(loading(&ui, cx));
}

#[gpui_kit::test]
async fn the_same_failure_is_shown_once(cx: &mut TestAppContext) {
    let repo = branches();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.known(cx).await;
    let state = ui.state(cx);
    for message in ["same", "same", "same", "other"] {
        ui.act(cx, |_, cx| {
            commands::run(&state, Op::new("branch.create").on("x"), cx, move |_| {
                Err(GitError::new(ErrorCode::AlreadyExists, message))
            });
        });
        ui.idle(cx).await;
    }
    assert_eq!(ui.act(cx, |window, cx| window.notifications(cx).len()), 2);
}

#[gpui_kit::test]
async fn nothing_is_repeated_while_something_else_runs(cx: &mut TestAppContext) {
    let repo = branches();
    repo.write("a.txt", "changed\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.known(cx).await;
    let lock = repo.path().join(".git/index.lock");
    std::fs::write(&lock, "").unwrap();
    ui.perform(cx, &registry::STAGE_ALL);
    ui.wait_visible(cx, "error-way-on").await;
    ui.settle(cx).await;
    std::fs::remove_file(&lock).unwrap();

    let id = ui.block(cx, Op::new("switch"));
    ui.click(cx, "error-way-on");
    ui.wait(cx, |_, cx| {
        cx.default_global::<crate::actions::LastRefusal>()
            .0
            .starts_with("Another operation is running")
    })
    .await;
    ui.unblock(cx, id);
    ui.settle(cx).await;
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");
}
