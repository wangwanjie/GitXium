//! Counts, ages, tags and worktrees in the sidebar of professional mode.

use gitxium_core::runner::Git;

use super::*;
use crate::views::sidebar::Sidebar;

impl Ui {
    fn sidebar(&self, cx: &mut TestAppContext) -> Entity<Sidebar> {
        self.act(cx, |_, cx| {
            let workspace = self.shell.read(cx).workspace().unwrap();
            workspace.read(cx).sidebar().unwrap().clone()
        })
    }

    /// What a mark in a row says.
    fn mark(&self, cx: &mut TestAppContext, row: &str, mark: &'static str) -> Option<String> {
        let row = id(row.to_owned());
        self.act(cx, |window, _| {
            let found = window.within(row).try_find(mark)?;
            Some(found.label()?.to_string())
        })
    }
}

fn dated(repo: &TestRepo, ago: i64, args: &[&str]) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let time = now.unwrap().as_secs().cast_signed() - ago;
    let git = Git::at(repo.path()).writes();
    let git = git.env("GIT_COMMITTER_DATE", format!("{time} +0000"));
    git.args(args).run().unwrap();
}

const HOUR: i64 = 3600;

#[gpui_kit::test]
async fn counts_and_ages_are_shown_at_the_end_of_rows(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    for name in ["claude/a", "claude/b", "claude/deep/c"] {
        repo.git(&["branch", name]);
    }
    dated(&repo, 5 * HOUR + 60, &["switch", "-q", "claude/a"]);
    dated(&repo, 2 * HOUR + 60, &["switch", "-q", "main"]);
    dated(&repo, 3 * HOUR + 60, &["tag", "-a", "-m", "note", "v1.0"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "recent:refs/heads/claude/a").await;
    let mark = |cx: &mut TestAppContext, row: &str, name| ui.mark(cx, row, name).unwrap_or_default();
    assert_eq!(mark(cx, "folder:heads:claude/", "count"), "3");
    assert_eq!(mark(cx, "folder:heads:claude/deep/", "count"), "1");
    assert_eq!(mark(cx, "section:Branches", "count"), "4");
    // When it was checked out, not when it was left
    assert_eq!(mark(cx, "recent:refs/heads/claude/a", "age"), "5 h");
    // Its row in the tree has no time
    assert!(ui.mark(cx, "refs/heads/claude/a", "age").is_none());
    ui.click(cx, "section:Tags");
    ui.wait_for(cx, "refs/tags/v1.0").await;
    assert_eq!(mark(cx, "refs/tags/v1.0", "age"), "3 h");
}

#[gpui_kit::test]
async fn ages_are_drawn_again_only_when_they_read_differently(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    dated(&repo, 5 * HOUR + 60, &["switch", "-q", "-c", "topic"]);
    dated(&repo, 2 * HOUR + 60, &["switch", "-q", "main"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "recent:refs/heads/topic").await;
    ui.settle(cx).await;
    let sidebar = ui.sidebar(cx);
    let notified = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = notified.clone();
    let _watch = cx.update(|cx| cx.observe(&sidebar, move |_, _| count.set(count.get() + 1)));
    let minute = Duration::from_secs(61);
    cx.executor().advance_clock(minute);
    cx.run_until_parked();
    assert_eq!(notified.get(), 0, "nothing reads differently");
    cx.update(|cx| sidebar.read(cx).outdate_ages());
    cx.executor().advance_clock(minute);
    ui.wait(cx, |_, cx| {
        let ages = sidebar.read(cx).shown_ages();
        !ages.is_empty() && ages.iter().all(|age| age == "5 h")
    })
    .await;
    assert!(notified.get() > 0);
}

#[gpui_kit::test]
async fn many_tags_are_shown_on_demand(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    for ix in 0..15 {
        repo.git(&["tag", &format!("v1.{ix}")]);
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "section:Tags").await;
    ui.click(cx, "section:Tags");
    ui.wait_for(cx, "more-tags").await;
    let holds = |cx: &mut TestAppContext, name: &str| {
        let name = id(name.to_owned());
        ui.act(cx, |window, _| window.try_find(name).is_some())
    };
    assert_eq!(ui.label_of(cx, "more-tags"), "Show all 15 tags");
    assert!(holds(cx, "refs/tags/v1.14") && holds(cx, "refs/tags/v1.5"));
    assert!(!holds(cx, "refs/tags/v1.4"));
    // The search covers all of them
    ui.click(cx, "sidebar-filter");
    ui.act(cx, |window, cx| window.input("v1.2", cx));
    ui.wait_for(cx, "refs/tags/v1.2").await;
    ui.press(cx, primary!("a"));
    ui.press(cx, "backspace");
    ui.wait_for(cx, "more-tags").await;

    ui.click(cx, "more-tags");
    ui.wait_for(cx, "refs/tags/v1.0").await;
    // The keyboard goes on where the list does
    ui.press(cx, "down");
    ui.press(cx, "end");
    ui.press(cx, "home");
    ui.click(cx, "more-tags");
    ui.wait_gone(cx, "refs/tags/v1.0").await;
    assert_eq!(ui.label_of(cx, "more-tags"), "Show all 15 tags");
}

#[gpui_kit::test]
async fn a_branch_names_the_worktree_that_has_it(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    let long = "a-long-name-for-a-worktree-that-does-not-fit-anywhere";
    repo.repo
        .add_worktree(&repo.sibling(long), "topic", true)
        .unwrap();
    repo.git(&["branch", "plain"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    assert_eq!(
        ui.mark(cx, "refs/heads/topic", "worktree-mark").as_deref(),
        Some(long)
    );
    assert!(ui.mark(cx, "refs/heads/plain", "worktree-mark").is_none());
    ui.act(cx, |window, _| {
        // The mark is cut off, and the name of the branch is not
        let row = window.find("refs/heads/topic").bounds();
        let mark = window.within("refs/heads/topic").find("worktree-mark").bounds();
        let name = window.within("refs/heads/topic").find("ref-name").bounds();
        let short = window.within("refs/heads/plain").find("ref-name").bounds();
        assert!(mark.right() <= row.right());
        assert!(name.size.width > px(25.), "{name:?} {short:?}");
        assert!(name.right() <= mark.left());
    });
}

#[gpui_kit::test]
async fn opened_rows_come_in_and_the_highlight_follows_the_pointer(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    for name in ["topic/a", "topic/b", "zoo"] {
        repo.git(&["branch", name]);
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic/a").await;
    let sidebar = ui.sidebar(cx);
    let entering = |cx: &mut TestAppContext| cx.update(|cx| sidebar.read(cx).entering());
    assert!(entering(cx).is_empty(), "nothing was opened");
    ui.click(cx, "folder:heads:topic/");
    ui.wait_gone(cx, "refs/heads/topic/a").await;
    assert!(entering(cx).is_empty());
    ui.click(cx, "folder:heads:topic/");
    ui.wait_for(cx, "refs/heads/topic/a").await;
    assert_eq!(entering(cx).len(), 2);
    ui.settle(cx).await;

    for name in ["refs/heads/topic/b", "refs/heads/zoo", "refs/heads/main"] {
        let row = id(name.to_owned());
        let at = ui.act(cx, |window, _| window.find(row.clone()).bounds().center());
        cx.update_window(ui.handle, |_, window, cx| {
            window.simulate_mouse_move(at, cx);
        })
        .unwrap();
        ui.act(cx, |_, _| {});
        let target = cx.update(|cx| sidebar.read(cx).highlighted());
        assert_eq!(target, Some(row.into()));
    }
}
