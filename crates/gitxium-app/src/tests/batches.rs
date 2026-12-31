//! One command for several files of a commit, several stashes and several conflicts.

use gitxium_core::runner::Git;
use gpui_kit::Modifiers;

use super::*;

impl Ui {
    fn click_also(&self, cx: &mut TestAppContext, name: impl Into<gpui_kit::ElementId>) {
        let name = name.into();
        self.act(cx, |window, cx| {
            window.click_with_modifiers(name, Modifiers::secondary_key(cx), cx);
        });
    }
}

#[gpui_kit::test]
async fn several_files_of_a_commit_are_restored_and_exported(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let write = |text: &str| {
        for name in ["a.txt", "docs/b.txt", "c.txt"] {
            repo.write(name, format!("{name} {text}\n"));
        }
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", text]);
    };
    write("old");
    let old = repo.git(&["rev-parse", "HEAD"]);
    write("new");
    // With a single file, so that the files on show can be told apart from those of the old commit
    repo.commit("top.txt", "top\n", "Top");
    let ui = Ui::repo(cx, &repo, false).await;
    // Listed by path, without folders
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.history.tree = false);
    });
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &old).await;
    ui.click(cx, &old);
    let row = |ix: usize| ("commit-file-row", ix);
    let detail_shows =
        |ui: &Ui, cx: &mut TestAppContext| ui.act(cx, |window, _| window.try_find(row(2)).is_some());
    ui.wait(cx, |window, _| window.try_find(row(2)).is_some()).await;
    ui.settle(cx).await;
    // Without opening any of them: a range by keys, and one more or less by click
    ui.click_also(cx, row(0));
    ui.press(cx, "shift-down");
    ui.click_also(cx, row(2));
    ui.click_also(cx, row(1));
    assert!(detail_shows(&ui, cx));
    ui.act(cx, |window, cx| window.right_click(row(2), cx));
    let (label, enabled) = ui.menu_entry(cx, "File history");
    assert!(!enabled, "{label}");
    ui.choose(cx, "Restore 2 files from here");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    // Files are listed by path: a.txt, c.txt, docs/b.txt
    ui.wait(cx, |_, _| repo.read("docs/b.txt") == "docs/b.txt old\n")
        .await;
    assert_eq!(repo.read("a.txt"), "a.txt old\n");
    assert_eq!(repo.read("c.txt"), "c.txt new\n");
    ui.settle(cx).await;

    let folder = tempfile::tempdir().unwrap();
    ui.act(cx, |window, cx| window.right_click(row(0), cx));
    ui.choose(cx, "Export 2 files");
    cx.run_until_parked();
    assert!(cx.did_prompt_for_paths());
    let target = folder.path().to_owned();
    cx.simulate_path_prompt_response(|_| Some(vec![target]));
    let saved = folder.path().join("docs/b.txt");
    ui.wait(cx, |_, _| saved.exists()).await;
    assert!(!folder.path().join("c.txt").exists());
    // Outside of the selection a right click is about that file alone
    ui.act(cx, |window, cx| window.right_click(row(1), cx));
    assert!(ui.menu_entry(cx, "Restore this file").1);
}

#[gpui_kit::test]
async fn several_stashes_are_dropped_with_one_undo(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "a\n", "Base");
    for name in ["One", "Two", "Three"] {
        repo.write("a.txt", name);
        repo.git(&["stash", "push", "-q", "-m", name]);
    }
    let rows: Vec<String> = repo
        .git(&["stash", "list", "--format=%H"])
        .lines()
        .map(|stash| format!("stash:{stash}"))
        .collect();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, rows[0]).await;
    ui.click(cx, rows[0]);
    assert_eq!(ui.selected(cx, &rows), rows[..1]);
    ui.act(cx, |window, cx| {
        window.click_with_modifiers(id(rows[2].to_owned()), Modifiers::shift(), cx);
    });
    assert_eq!(ui.selected(cx, &rows), rows);
    ui.click_also(cx, id(rows[1].to_owned()));
    assert_eq!(ui.selected(cx, &rows), [rows[0], rows[2]]);
    // A branch has other commands, so choosing one lets go of the stashes
    ui.open_menu(cx, rows[1]);
    assert!(ui.menu_entry(cx, "Apply").1);
    ui.close_menu(cx).await;
    ui.open_menu(cx, rows[2]);
    ui.choose(cx, "Drop 2 stashes");
    ui.wait_gone(cx, rows[0]).await;
    ui.settle(cx).await;
    assert_eq!(repo.repo.stashes().unwrap().len(), 1);
    repo.repo.undo().unwrap();
    assert_eq!(repo.repo.stashes().unwrap().len(), 3);
    ui.wait_for(cx, rows[0]).await;
    ui.click(cx, rows[0]);
    ui.click(cx, "refs/heads/main");
    assert!(ui.selected(cx, &rows).is_empty());
}

#[gpui_kit::test]
async fn several_conflicts_take_one_side_after_a_question(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let names = ["a.txt", "b.txt", "c.txt"];
    let write = |text: &str| {
        for name in names {
            repo.write(name, format!("{text}\n"));
        }
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", text]);
    };
    write("base");
    repo.git(&["checkout", "-q", "-b", "topic"]);
    write("theirs");
    repo.git(&["checkout", "-q", "main"]);
    write("ours");
    let merge = Git::at(repo.path()).writes().args(["merge", "topic"]).output();
    assert_ne!(merge.unwrap().code, 0);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "conflict:a.txt").await;
    ui.click(cx, "conflict:a.txt");
    ui.wait_for(cx, "take-ours").await;
    ui.click_also(cx, id("conflict:b.txt"));
    ui.wait_for(cx, "take-ours").await;
    ui.open_menu(cx, "conflict:a.txt");
    ui.choose(cx, "Take whole files (2): Branch being merged");
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "cancel").await;
    assert_eq!(repo.repo.status().unwrap().conflicts.len(), 3);

    ui.open_menu(cx, "conflict:a.txt");
    ui.choose(cx, "Take whole files (2): Branch being merged");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_gone(cx, "conflict:a.txt").await;
    assert_eq!(
        (repo.read("a.txt"), repo.read("b.txt")),
        ("theirs\n".into(), "theirs\n".into())
    );
    let left = repo.repo.status().unwrap().conflicts;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].path, "c.txt");
    ui.settle(cx).await;
    repo.repo.undo().unwrap();
    assert_eq!(repo.repo.status().unwrap().conflicts.len(), 3);
}
