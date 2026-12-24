//! Splitting a commit, amending an older one, and organizing a history with merges.

use super::*;
use crate::{commands, settings::SpaceKey};

fn subjects(repo: &TestRepo) -> String {
    repo.git(&["log", "--reverse", "--format=%s"]).replace('\n', ",")
}

fn label(ui: &Ui, cx: &mut TestAppContext, name: &str) -> String {
    let name = id(name.to_owned());
    ui.act(cx, |window, _| {
        window.find(name).label().unwrap_or_default().to_string()
    })
}

/// `base`, one commit with three unrelated changes, and a later one.
fn mixed() -> (TestRepo, String) {
    let repo = TestRepo::new();
    let text = |first: &str, last: &str| format!("{first}\n2\n3\n4\n5\n6\n7\n8\n9\n10\n11\n{last}\n");
    repo.commit("a.txt", &text("1", "12"), "base");
    repo.write("a.txt", text("one", "twelve"));
    repo.write("b.bin", b"\0\x01");
    repo.write("c.txt", "c\n");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "everything"]);
    let commit = repo.git(&["rev-parse", "HEAD"]);
    repo.commit("later", "x", "later");
    (repo, commit)
}

/// The rows are: 0 a.txt, 1 its first block, 2 "-1", 3 "+one", context, the second block, b.bin, c.txt and its lines.
async fn open_split(ui: &Ui, cx: &mut TestAppContext, commit: &str) {
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, commit).await;
    ui.submenu_on(cx, commit, "Rewrite commits", "Split this commit…")
        .await;
    ui.wait_for(cx, "split:0").await;
}

/// Goes down from the top with the keyboard, which also scrolls.
async fn row_of(ui: &Ui, cx: &mut TestAppContext, text: &str) -> usize {
    for _ in 0..40 {
        ui.press(cx, "up");
    }
    for row in 0..40 {
        ui.wait_for(cx, &format!("split:{row}")).await;
        if label(ui, cx, &format!("split:{row}")).starts_with(text) {
            return row;
        }
        ui.press(cx, "down");
    }
    panic!("no row {text}");
}

#[gpui_kit::test]
async fn a_commit_is_split_by_file_block_and_line(cx: &mut TestAppContext) {
    let (repo, commit) = mixed();
    repo.write("later", "not staged");
    repo.write("mine", "untracked");
    let (tree, status, objects) = (
        repo.git(&["rev-parse", "HEAD^{tree}"]),
        repo.git(&["status", "--porcelain"]),
        repo.git(&["count-objects"]),
    );
    let ui = Ui::repo(cx, &repo, false).await;
    open_split(&ui, cx, &commit).await;
    // The first block with the mouse, the binary file with a digit
    ui.click(cx, "assign:1");
    assert!(label(&ui, cx, "split:0").ends_with("Divided among several commits"));
    assert!(label(&ui, cx, "split:3").ends_with("In commit 1"));
    // A second click puts it back
    ui.click(cx, "assign:1");
    assert!(label(&ui, cx, "split:3").ends_with("In commit 2"));
    ui.click(cx, "assign:1");
    ui.click(cx, "split:0");
    let binary = row_of(&ui, cx, "b.bin").await;
    assert!(label(&ui, cx, &format!("split:{binary}")).ends_with("In commit 2"));
    ui.press(cx, "1");
    ui.click(cx, "part:0");
    let editor = |ui: &Ui, cx: &mut TestAppContext, text: &str| {
        ui.act(cx, |window, cx| window.click("split-message", cx));
        ui.press(cx, primary!("a"));
        ui.act(cx, |window, cx| window.input(text, cx));
    };
    editor(&ui, cx, "First things");
    // One more commit, which gets a single line from the keyboard
    ui.click(cx, "part-add");
    editor(&ui, cx, "One line");
    ui.click(cx, "split-changes");
    let line = row_of(&ui, cx, "+ twelve").await;
    ui.press(cx, "enter");
    assert!(label(&ui, cx, &format!("split:{line}")).ends_with("In commit 2"));
    ui.click(cx, "part:2");
    editor(&ui, cx, "The rest");
    assert_eq!(subjects(&repo), "base,everything,later");
    ui.click(cx, "split-apply");
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.git(&["count-objects"]), objects);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    ui.click(cx, "ok");
    ui.wait_for(cx, "rewrite-result").await;
    assert_eq!(subjects(&repo), "base,First things,One line,The rest,later");
    assert_eq!(repo.git(&["rev-parse", "HEAD^{tree}"]), tree);
    assert_eq!(repo.git(&["status", "--porcelain"]), status);
    assert_eq!(
        repo.git(&["show", "--format=", "--name-only", "HEAD~3"]),
        "a.txt\nb.bin"
    );
    assert!(repo.git(&["show", "HEAD~2:a.txt"]).ends_with("11\n12\ntwelve"));
    ui.click(cx, "close-result");
    ui.wait_gone(cx, "split-view").await;
    assert_eq!(repo.repo.journal(5).unwrap().len(), 1);
    repo.repo.undo().unwrap();
    assert_eq!(subjects(&repo), "base,everything,later");
    assert_eq!(repo.read("later"), "not staged");
}

#[gpui_kit::test]
async fn a_division_is_not_lost_by_accident(cx: &mut TestAppContext) {
    let (repo, commit) = mixed();
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    for space in [SpaceKey::Classic, SpaceKey::Preview] {
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.space = space);
        });
        open_split(&ui, cx, &commit).await;
        assert_eq!(ui.shown_text(cx), Vec::<String>::new());
        ui.press(cx, "down");
        ui.press(cx, "space");
        assert!(label(&ui, cx, "split:1").ends_with("In commit 1"));
        assert_eq!(ui.shown_text(cx).len(), 1);
        ui.press(cx, "escape");
        ui.wait_for(cx, "ok").await;
        ui.click(cx, "cancel");
        ui.wait_gone(cx, "ok").await;
        assert!(label(&ui, cx, "split:1").ends_with("In commit 1"));
        // Taking back is about the division, never about the repository
        ui.press(cx, primary!("z"));
        ui.press(cx, primary!("z"));
        assert!(label(&ui, cx, "split:1").ends_with("In commit 2"));
        ui.press(cx, primary!("shift-z"));
        // Folding hides the lines but not where they go
        ui.press(cx, "left");
        assert!(label(&ui, cx, "split:1").starts_with("b.bin"));
        ui.press(cx, "right");
        assert!(label(&ui, cx, "split:1").ends_with("In commit 1"));
        ui.click(cx, "split-cancel");
        ui.wait_for(cx, "ok").await;
        ui.click(cx, "ok");
        ui.wait_gone(cx, "split-view").await;
    }
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

#[gpui_kit::test]
async fn a_split_goes_on_after_the_branch_moved(cx: &mut TestAppContext) {
    let (repo, commit) = mixed();
    let ui = Ui::repo(cx, &repo, false).await;
    open_split(&ui, cx, &commit).await;
    ui.click(cx, "assign:0");
    ui.act(cx, |window, cx| window.click("split-message", cx));
    ui.act(cx, |window, cx| window.input("First", cx));
    ui.click(cx, "split-apply");
    ui.wait_for(cx, "ok").await;
    let newer = repo.commit("elsewhere", "x", "by an agent");
    ui.click(cx, "ok");
    ui.wait_for(cx, "split-reload").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), newer);
    ui.click(cx, "split-reload");
    ui.wait_gone(cx, "split-reload").await;
    // Not the question from before, which may still be fading out
    ui.wait_gone(cx, "ok").await;
    // The division is still there
    assert!(label(&ui, cx, "split:0").ends_with("In commit 1"));
    ui.click(cx, "split-apply");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "rewrite-result").await;
    assert_eq!(subjects(&repo), "base,First,everything,later,by an agent");
}

#[gpui_kit::test]
async fn published_commits_are_explained_instead_of_split(cx: &mut TestAppContext) {
    let (repo, commit) = mixed();
    repo.git(&["update-ref", "refs/remotes/origin/main", &commit]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::split_commit(&state, commit.clone(), window, cx);
    });
    ui.wait_for(cx, "edit-blocked").await;
    assert!(ui.act(cx, |window, _| window.try_find("split-apply").is_none()));
    ui.click(cx, "blocked-close");
    ui.wait_gone(cx, "edit-blocked").await;
}

#[gpui_kit::test]
async fn staged_changes_go_into_an_older_commit_after_a_question(cx: &mut TestAppContext) {
    let (repo, commit) = mixed();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &commit).await;
    ui.click(cx, &commit);
    ui.perform(cx, &crate::actions::registry::AMEND_INTO);
    assert_eq!(ui.refusal(cx), "Nothing is staged");
    repo.write("c.txt", "corrected\n");
    repo.git(&["add", "c.txt"]);
    repo.write("later", "not staged");
    ui.press(cx, primary!("r"));
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| {
        let status = state.read(cx).status().cloned();
        status.is_some_and(|status| status.staged.len() == 1 && status.unstaged.len() == 1)
    })
    .await;
    let entry = "Amend staged changes into this commit…";
    ui.submenu_on(cx, &commit, "Rewrite commits", entry).await;
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.git(&["rev-parse", "HEAD~1"]), commit);
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| repo.git(&["show", "HEAD~1:c.txt"]) == "corrected")
        .await;
    assert_eq!(subjects(&repo), "base,everything,later");
    assert_eq!(repo.git(&["status", "--porcelain"]), " M later");
    // What only came later does not fit, and the reason is given
    let first = repo.git(&["rev-parse", "HEAD~2"]);
    repo.git(&["add", "later"]);
    ui.act(cx, |window, cx| {
        commands::amend_into(&state, first, window, cx);
    });
    ui.wait_for(cx, "edit-blocked").await;
}

/// `base`, a side branch and the main line that both changed `note`, merged by hand, and one more commit.
fn merged() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("note", "0\n", "base");
    repo.git(&["switch", "-qc", "side"]);
    repo.commit("side", "1", "side one");
    repo.commit("note", "side\n", "side note");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("note", "main\n", "main note");
    repo.git(&["merge", "-q", "-X", "ours", "--no-edit", "side"]);
    repo.write("note", "by hand\n");
    repo.git(&["commit", "-qa", "--amend", "-m", "merge"]);
    repo.write("x", "x");
    repo.write("y", "y");
    repo.git(&["add", "."]);
    repo.git(&["commit", "-qm", "last"]);
    repo
}

async fn draft_row(ui: &Ui, cx: &mut TestAppContext, subject: &str) -> usize {
    (0..5)
        .find(|row| label(ui, cx, &format!("draft:{row}")).ends_with(subject))
        .unwrap_or_else(|| panic!("no commit {subject}"))
}

#[gpui_kit::test]
async fn a_history_with_a_merge_is_organized_and_a_conflict_is_told_first(cx: &mut TestAppContext) {
    let repo = merged();
    let base = repo.git(&["rev-parse", "HEAD~3"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let state = ui.state(cx);
    let open = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            commands::organize_history(&state, base.clone(), window, cx);
        });
    };
    open(&ui, cx);
    ui.wait_for(cx, "draft:4").await;
    // The merge cannot be removed, and nothing is combined with it
    let merge = draft_row(&ui, cx, "merge").await;
    ui.click(cx, &format!("draft:{merge}"));
    ui.press(cx, "d");
    assert!(label(&ui, cx, &format!("draft:{merge}")).starts_with("Merge (stays)"));
    ui.click(cx, &format!("draft:{}", merge + 1));
    ui.press(cx, "f");
    assert!(label(&ui, cx, "draft-problem").contains("cannot be moved or combined across a merge"));
    ui.press(cx, "p");
    // Without this commit the merge would need another decision
    let head = repo.git(&["rev-parse", "HEAD"]);
    let note = draft_row(&ui, cx, "side note").await;
    ui.click(cx, &format!("draft:{note}"));
    ui.press(cx, "d");
    ui.click(cx, "draft-apply");
    ui.wait(cx, |window, _| {
        let problem = window
            .find("draft-problem")
            .label()
            .unwrap_or_default()
            .to_string();
        problem.contains("would have to be resolved again")
    })
    .await;
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
    // Combining the two keeps what the side ended up with
    ui.press(cx, "f");
    ui.click(cx, "draft-apply");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "rewrite-result").await;
    assert_eq!(
        repo.git(&["log", "--format=%s", "HEAD~1^1..HEAD~1^2"]),
        "side one"
    );
    assert_eq!(repo.git(&["show", "HEAD:note"]), "by hand");
    assert_eq!(repo.git(&["rev-list", "--count", "--merges", "HEAD"]), "1");
}

#[gpui_kit::test]
async fn a_commit_is_split_from_the_plan(cx: &mut TestAppContext) {
    let repo = merged();
    let base = repo.git(&["rev-parse", "HEAD~3"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sync").await;
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::organize_history(&state, base.clone(), window, cx);
    });
    ui.wait_for(cx, "draft:4").await;
    ui.click(cx, "draft:4");
    // An arrangement is asked about before it goes
    ui.press(cx, "d");
    ui.click(cx, "split-commit");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "ok").await;
    ui.press(cx, "p");
    ui.click(cx, "split-commit");
    ui.wait_for(cx, "split:0").await;
    ui.wait_gone(cx, "rewrite-view").await;
    assert!(label(&ui, cx, "split:0").starts_with("x"));
}
