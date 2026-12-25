//! What a repository with many commits and branches must not cause: work on everything for a change of one thing. The
//! amount of work is counted, since times say little on a busy machine.

use std::sync::Arc;

use super::*;
use crate::{
    state::{CommitList, RepoState, ScopeRefs},
    views::history::scope::toggle_current,
};

fn state(ui: &Ui, cx: &App) -> Entity<RepoState> {
    ui.shell.read(cx).workspace().unwrap().read(cx).state.clone()
}

fn count(ui: &Ui, cx: &App) -> usize {
    state(ui, cx)
        .read(cx)
        .history
        .value
        .as_ref()
        .map_or(0, CommitList::len)
}

impl Ui {
    /// What the application does by itself when it notices a change.
    fn refresh(&self, cx: &mut TestAppContext) {
        self.act(cx, |_, cx| {
            state(self, cx).update(cx, |state, cx| state.refresh_all(cx));
        });
    }

    /// How often the sidebar has worked out its rows.
    fn rebuilds(&self, cx: &mut TestAppContext) -> usize {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            workspace.read(cx).sidebar().unwrap().read(cx).rebuilds
        })
    }

    fn commits(&self, cx: &mut TestAppContext) -> CommitList {
        self.act(cx, |_, cx| {
            state(self, cx).read(cx).history.value.clone().unwrap()
        })
    }

    /// Waits until everything that was asked for has been read.
    async fn settled(&self, cx: &mut TestAppContext) {
        self.wait(cx, |_, cx| {
            let state = state(self, cx);
            let state = state.read(cx);
            state.running.is_empty()
                && state.history.value.is_some()
                && state.refs.value.is_some()
                && state.sync.value.is_some()
                && !(state.history.is_loading()
                    || state.status.is_loading()
                    || state.refs.is_loading()
                    || state.recent.is_loading()
                    || state.remotes.is_loading()
                    || state.stashes.is_loading()
                    || state.worktrees.is_loading()
                    || state.submodules.is_loading()
                    || state.sync.is_loading())
        })
        .await;
    }
}

/// `main` with 600 commits, so that the history arrives in several batches, and `side` with one of its own.
fn long_repo() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let mut input = String::new();
    for ix in 0..600 {
        input.push_str(&format!(
            "commit refs/heads/main\ncommitter A <a@example.com> {} +0000\ndata 1\nx\n",
            1_700_000_000 + ix
        ));
        if ix == 0 {
            input.push_str("from refs/heads/main^0\n");
        }
        input.push('\n');
    }
    let git = repo.repo.git().args(["fast-import", "--quiet", "--force"]);
    git.stdin(input).run().unwrap();
    repo.git(&["branch", "side"]);
    repo.git(&["checkout", "-q", "side"]);
    repo.commit("b", "b", "Only on side");
    repo.git(&["checkout", "-q", "main"]);
    repo
}

#[gpui_kit::test]
async fn reading_the_history_leaves_the_sidebar_alone(cx: &mut TestAppContext) {
    let repo = long_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, "refs/heads/side").await;
    ui.settled(cx).await;
    assert_eq!(ui.commits(cx).len(), 602);
    let rebuilds = ui.rebuilds(cx);
    ui.click(cx, "scope-current");
    ui.settled(cx).await;
    assert_eq!(ui.commits(cx).len(), 601);
    ui.click(cx, "scope-current");
    ui.settled(cx).await;
    assert_eq!(ui.commits(cx).len(), 602);
    assert_eq!(ui.rebuilds(cx), rebuilds);
}

#[gpui_kit::test]
async fn switching_back_and_forth_ends_the_earlier_reading(cx: &mut TestAppContext) {
    let repo = long_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.settled(cx).await;
    // All within one moment, so that none of them can finish
    let earlier = ui.act(cx, |_, cx| {
        let state = state(&ui, cx);
        let mut earlier = vec![];
        for _ in 0..5 {
            toggle_current(&state, cx);
            earlier.push(state.read(cx).history_cancel());
        }
        assert_eq!(state.read(cx).scope().refs, ScopeRefs::Current);
        earlier
    });
    let (last, before) = earlier.split_last().unwrap();
    assert!(!last.is_cancelled() && before.iter().all(|cancel| cancel.is_cancelled()));
    ui.settled(cx).await;
    assert_eq!(ui.commits(cx).len(), 601, "the last choice counts");
}

#[gpui_kit::test]
async fn a_refresh_without_news_changes_nothing(cx: &mut TestAppContext) {
    let repo = long_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/side").await;
    ui.settled(cx).await;
    let refs =
        |cx: &mut TestAppContext| ui.act(cx, |_, cx| state(&ui, cx).read(cx).refs.value.clone().unwrap());
    let (before, rebuilds, commits) = (refs(cx), ui.rebuilds(cx), ui.commits(cx));
    ui.refresh(cx);
    ui.settled(cx).await;
    assert!(Arc::ptr_eq(&before, &refs(cx)));
    assert_eq!(ui.rebuilds(cx), rebuilds);
    assert!(commits.is_same_load(&ui.commits(cx)));
}

#[gpui_kit::test]
async fn only_a_branch_with_commits_of_its_own_changes_the_history(cx: &mut TestAppContext) {
    let repo = long_repo();
    let side = repo.git(&["rev-parse", "side"]);
    repo.git(&["branch", "copy", "side"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/copy").await;
    ui.settled(cx).await;
    let before = ui.commits(cx);
    // `side` still leads to the same commits
    repo.git(&["branch", "-D", "copy"]);
    ui.refresh(cx);
    ui.wait_gone(cx, "refs/heads/copy").await;
    ui.settled(cx).await;
    assert!(before.is_same_load(&ui.commits(cx)));

    // Now nothing does, until the branch is brought back
    repo.git(&["branch", "-D", "side"]);
    ui.refresh(cx);
    ui.wait(cx, |_, cx| count(&ui, cx) == 601).await;
    repo.git(&["branch", "side", &side]);
    ui.refresh(cx);
    ui.wait(cx, |_, cx| count(&ui, cx) == 602).await;
}
