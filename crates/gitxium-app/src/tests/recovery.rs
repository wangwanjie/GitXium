//! Taking things back: what is asked, what is shown first, and what a refusal leaves untouched.

use super::*;
use crate::state::RepoState;

impl Ui {
    pub(super) fn state(&self, cx: &mut TestAppContext) -> Entity<RepoState> {
        self.act(cx, |_, cx| {
            self.shell.read(cx).workspace().unwrap().read(cx).state.clone()
        })
    }

    /// Waits until no background work of a command is left.
    pub(super) async fn settle(&self, cx: &mut TestAppContext) {
        let state = self.state(cx);
        self.wait(cx, |_, cx| state.read(cx).running.is_empty()).await;
    }

    /// Notices slide in, and a click while they still move misses. Their final place counts, not the first sight.
    /// Measured in time and not in frames: a notice leaves after five seconds, which on a slow machine are only a
    /// few frames.
    pub(super) async fn wait_visible(&self, cx: &mut TestAppContext, name: &str) {
        // Longer than the notice slides
        const STILL: Duration = Duration::from_millis(500);
        let name = id(name.to_owned());
        let (mut place, mut since) = (None, Instant::now());
        self.wait(cx, |window, _| {
            let now = window
                .try_find(name.clone())
                .filter(|element| element.visible())
                .map(|element| element.bounds());
            if now.is_none() || now != place {
                since = Instant::now();
            }
            place = now;
            now.is_some() && since.elapsed() >= STILL
        })
        .await;
    }

    fn label(&self, cx: &mut TestAppContext, name: &str) -> String {
        let name = id(name.to_owned());
        self.act(cx, |window, _| {
            window.find(name).label().map(str::to_owned).unwrap_or_default()
        })
    }

    pub(super) fn is_focused(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| {
            window
                .try_find(name)
                .is_some_and(|element| element.focused() == Some(true))
        })
    }
}

/// Five changed files and a conflicted one.
fn five_and_a_conflict() -> TestRepo {
    let repo = conflicted_repo();
    for name in ["a", "b", "c", "d", "e"] {
        repo.write(name, "new\n");
    }
    repo
}

#[gpui_kit::test]
async fn the_highlighted_file_is_discarded_alone(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.click(cx, "change:one.txt");
    // Every file is ticked, which must not matter here
    ui.click_in(cx, "change:one.txt", "discard-file");
    ui.wait_gone(cx, "change:one.txt").await;
    assert_eq!(repo.read("one.txt"), "1\n2\n3\n");
    assert_eq!(repo.read("two.txt"), "a\nb\nc\n");
    assert_eq!(repo.read("new.txt"), "new\n");
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait_for(cx, "change:one.txt").await;
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
}

#[gpui_kit::test]
async fn the_notice_after_a_redo_takes_back_the_step_that_returned(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.click(cx, "change:one.txt");
    ui.click_in(cx, "change:one.txt", "discard-file");
    ui.wait_gone(cx, "change:one.txt").await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "undo");
    ui.wait_for(cx, "change:one.txt").await;
    ui.click(cx, "redo");
    ui.wait_gone(cx, "change:one.txt").await;
    assert_eq!(repo.repo.journal(1).unwrap()[0].action, "redo");
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait_for(cx, "change:one.txt").await;
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
}

#[gpui_kit::test]
async fn the_ticked_files_ask_first_and_leave_the_conflict(cx: &mut TestAppContext) {
    let repo = five_and_a_conflict();
    let conflict = repo.read("note.txt");
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:e").await;
    // The conflict is ticked too, but is not something to discard
    assert_eq!(ui.label(cx, "discard"), "Discard (5)");
    let entries = repo.repo.journal(100).unwrap().len();
    ui.click(cx, "discard");
    ui.wait_for(cx, "ok").await;
    assert!(ui.is_focused(cx, "cancel"));
    // Enter goes to "cancel"
    ui.press(cx, "enter");
    ui.wait_gone(cx, "ok").await;
    ui.settle(cx).await;
    assert_eq!(repo.read("a"), "new\n");
    assert_eq!(repo.repo.journal(100).unwrap().len(), entries);

    ui.click(cx, "discard");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_gone(cx, "change:a").await;
    ui.wait_gone(cx, "change:e").await;
    ui.settle(cx).await;
    assert!(!repo.path().join("c").exists());
    assert_eq!(repo.read("note.txt"), conflict);
    assert_eq!(repo.repo.journal(100).unwrap().len(), entries + 1);
}

#[gpui_kit::test]
async fn a_file_edited_while_being_asked_is_kept(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.click(cx, "discard");
    ui.wait_for(cx, "ok").await;
    repo.write("one.txt", "written meanwhile\n");
    ui.click(cx, "ok");
    ui.wait_for(cx, "error-details").await;
    assert_eq!(repo.read("one.txt"), "written meanwhile\n");
    assert_eq!(repo.read("two.txt"), "a\nb\nc\n");
}

#[gpui_kit::test]
async fn a_version_is_compared_before_going_back(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let first = repo.commit("one.txt", "1\n", "First");
    repo.commit("gone.txt", "x\n", "Second");
    repo.commit("one.txt", "3\n", "Third");
    let ui = Ui::repo(cx, &repo, true).await;
    ui.press(cx, primary!("2"));
    // Row 0 is the day; versions are numbered from the newest
    ui.wait(cx, |window, _| window.try_find(("version", 2usize)).is_some())
        .await;
    let entries = repo.repo.journal(100).unwrap().len();
    ui.act(cx, |window, cx| {
        window.within(("version", 2usize)).click("compare-version", cx);
    });
    ui.wait_for(cx, "compared:gone.txt").await;
    ui.wait_for(cx, "compared:one.txt").await;
    assert_eq!(repo.read("one.txt"), "3\n");
    assert_eq!(repo.repo.journal(100).unwrap().len(), entries);

    // One file alone: committed content is replaced, so there is nothing to ask
    ui.click(cx, "compared:one.txt");
    ui.click_in(cx, "compared:one.txt", "restore-file");
    ui.wait_gone(cx, "compared:one.txt").await;
    assert_eq!(repo.read("one.txt"), "1\n");
    assert_eq!(repo.read("gone.txt"), "x\n");

    // The whole version always asks
    ui.click(cx, "restore-compared");
    ui.wait_for(cx, "ok").await;
    assert!(ui.is_focused(cx, "cancel"));
    assert_eq!(repo.read("gone.txt"), "x\n");
    ui.click(cx, "ok");
    ui.wait_gone(cx, "compared:gone.txt").await;
    assert!(!repo.path().join("gone.txt").exists());
    assert_eq!(repo.git(&["diff", "--cached", &first]), "");
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Third");
}

#[gpui_kit::test]
async fn a_notice_leads_to_the_record_of_its_step(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.click(cx, "change:one.txt");
    ui.click_in(cx, "change:one.txt", "discard-file");
    ui.wait_visible(cx, "notice-record").await;
    let entry = repo.repo.journal(1).unwrap().remove(0);
    assert_eq!(entry.action, "discard");
    ui.click(cx, "notice-record");
    let row = id(format!("journal:{}", entry.id));
    ui.wait(cx, |window, _| {
        window
            .try_find(row.clone())
            .is_some_and(|row| row.selected() == Some(true))
    })
    .await;
    assert_eq!(ui.page(cx), Page::Journal);
    // Going back completely is another button than undoing one step, and asks
    ui.click_in(cx, &format!("journal:{}", entry.id), "journal-restore");
    ui.wait_for(cx, "ok").await;
    assert!(ui.is_focused(cx, "cancel"));
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    assert_eq!(repo.read("one.txt"), "1\n2\n3\n");
    ui.click_in(cx, &format!("journal:{}", entry.id), "journal-undo");
    ui.wait(cx, |_, _| repo.read("one.txt") == "1\n2 changed\n3\n")
        .await;
}

#[gpui_kit::test]
async fn undo_after_a_push_says_that_the_remote_keeps_it(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.add_origin();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "change:one.txt").await;
    ui.type_message(cx, "Uploaded");
    ui.press(cx, primary!("enter"));
    ui.wait_subject(cx, &repo, "Uploaded").await;
    ui.wait_gone(cx, "change:one.txt").await;
    ui.settle(cx).await;
    assert_eq!(ui.label(cx, "undo"), "Undo: Save version: Uploaded");
    let options = Default::default();
    repo.repo
        .push(&options, &gitxium_core::runner::Cancel::new(), &mut |_| {})
        .unwrap();
    ui.press(cx, primary!("r"));
    ui.wait(cx, |window, _| {
        window
            .find("undo")
            .label()
            .is_some_and(|label| label.contains("on this computer"))
    })
    .await;
    ui.click(cx, "undo");
    ui.wait_for(cx, "ok").await;
    assert!(ui.is_focused(cx, "cancel"));
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Uploaded");
    ui.click(cx, "ok");
    ui.wait_subject(cx, &repo, "Second").await;
    assert_eq!(repo.git(&["log", "-1", "--format=%s", "origin/main"]), "Uploaded");
}

#[gpui_kit::test]
async fn resets_and_deletions_ask_when_they_lose_something(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let first = repo.git(&["rev-parse", "HEAD~"]);
    repo.git(&["branch", "merged"]);
    repo.git(&["branch", "alone", "HEAD"]);
    let tree = repo.git(&["rev-parse", "HEAD^{tree}"]);
    let only = repo.git(&["commit-tree", "-p", "HEAD", "-m", "Only here", &tree]);
    repo.git(&["update-ref", "refs/heads/alone", &only]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:one.txt").await;
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| state.read(cx).refs.value.is_some()).await;
    let delete = |cx: &mut TestAppContext, name: &str| {
        ui.act(cx, |window, cx| {
            let refs = state.read(cx).refs.value.clone().unwrap();
            let info = refs.refs.iter().find(|info| info.name == name).unwrap();
            crate::commands::delete_ref(&state, info, window, cx);
        });
    };
    delete(cx, "merged");
    ui.wait(cx, |_, _| repo.git(&["branch", "--list", "merged"]).is_empty())
        .await;
    ui.settle(cx).await;
    delete(cx, "alone");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    assert!(!repo.git(&["branch", "--list", "alone"]).is_empty());
    ui.settle(cx).await;
    // The checked out branch cannot go, and the dialog offers no way to try
    delete(cx, "main");
    ui.wait_for(cx, "ok").await;
    let disabled = ui.act(cx, |window, _| window.find("ok").disabled());
    assert_eq!(disabled, Some(true));
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    ui.settle(cx).await;

    ui.act(cx, |window, cx| {
        let mode = gitxium_core::commit::ResetMode::Hard;
        crate::commands::reset(&state, first.clone(), mode, window, cx);
    });
    ui.wait_for(cx, "ok").await;
    assert!(ui.is_focused(cx, "cancel"));
    assert_eq!(repo.read("one.txt"), "1\n2 changed\n3\n");
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| repo.git(&["rev-parse", "HEAD"]) == first)
        .await;
    assert_eq!(repo.read("one.txt"), "1\n2\n3\n");
    assert_eq!(repo.read("new.txt"), "new\n");
}
