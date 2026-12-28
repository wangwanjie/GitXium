//! The keys that lead to the ends of a list, or of a text that has the keyboard.

use super::{preview::label, *};

/// What people press on this system, and the other keys for the same.
fn ends() -> [[&'static str; 2]; 2] {
    if cfg!(target_os = "macos") {
        [["cmd-up", "cmd-down"], ["home", "end"]]
    } else {
        [["home", "end"], ["ctrl-home", "ctrl-end"]]
    }
}

fn extending() -> [&'static str; 2] {
    if cfg!(target_os = "macos") {
        ["cmd-shift-up", "cmd-shift-down"]
    } else {
        ["shift-home", "shift-end"]
    }
}

#[gpui_kit::test]
async fn the_history_goes_to_its_ends_from_any_commit(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let ids: Vec<String> = (0..60)
        .map(|ix| repo.commit("a.txt", &format!("{ix}\n"), &format!("Commit {ix}")))
        .collect();
    let (oldest, newest) = (ids[0].as_str(), ids[59].as_str());
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, newest).await;
    for [first, last] in ends() {
        ui.click(cx, &ids[57]);
        ui.press(cx, last);
        ui.wait_for(cx, oldest).await;
        assert_eq!(ui.selected(cx, &[oldest]), [oldest], "{last}");
        // Already there
        ui.press(cx, last);
        assert_eq!(ui.selected(cx, &[oldest]), [oldest], "{last}");
        ui.press(cx, first);
        ui.wait_for(cx, newest).await;
        assert_eq!(ui.selected(cx, &[newest]), [newest], "{first}");
    }

    let top: Vec<&str> = ids[56..].iter().map(String::as_str).collect();
    ui.click(cx, top[1]);
    ui.press(cx, extending()[0]);
    assert_eq!(ui.selected(cx, &top), top[1..]);
    ui.press(cx, "escape");

    // In the search field the keys move the cursor
    ui.click(cx, top[1]);
    ui.press(cx, primary!("f"));
    for key in ends().concat() {
        ui.press(cx, key);
    }
    assert_eq!(ui.selected(cx, &top), [top[1]]);
    ui.press(cx, "escape");

    // The row of uncommitted changes is the first one
    repo.write("a.txt", "changed\n");
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, "uncommitted").await;
    ui.click(cx, top[1]);
    let [first, last] = ends()[0];
    ui.press(cx, first);
    assert_eq!(ui.selected(cx, &["uncommitted", newest]), ["uncommitted"]);
    ui.press(cx, last);
    ui.wait_for(cx, oldest).await;
    assert_eq!(ui.selected(cx, &["uncommitted", oldest]), [oldest]);
}

#[gpui_kit::test]
async fn changed_files_the_sidebar_and_the_preview_have_ends(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["branch", "topic"]);
    repo.write("staged-a", "a\n");
    repo.write("staged-b", "b\n");
    repo.git(&["add", "staged-a", "staged-b"]);
    let files = [
        "staged:staged-a",
        "staged:staged-b",
        "unstaged:new.txt",
        "unstaged:one.txt",
        "unstaged:two.txt",
    ];
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, files[4]).await;
    let order: Vec<&str> = {
        // As they are listed, whatever the sorting
        let mut order = files.to_vec();
        let top = |cx: &mut TestAppContext, name: &str| {
            ui.act(cx, |window, _| window.find(id(name.to_owned())).bounds().origin.y)
        };
        order.sort_by(|a, b| top(cx, a).partial_cmp(&top(cx, b)).unwrap());
        order
    };
    let [first, last] = ends()[0];
    ui.click(cx, order[1]);
    ui.press(cx, last);
    assert_eq!(ui.selected(cx, &order), order[4..]);
    ui.press(cx, first);
    assert_eq!(ui.selected(cx, &order), order[..1]);
    // A range stays in its group
    ui.press(cx, extending()[1]);
    assert_eq!(ui.selected(cx, &order), order[..2]);
    ui.click(cx, order[3]);
    ui.press(cx, extending()[0]);
    assert_eq!(ui.selected(cx, &order), order[2..4]);

    ui.click(cx, order[1]);
    ui.toggle_preview(cx);
    let title = |cx: &mut TestAppContext| ui.act(cx, |window, _| label(window, "preview-title"));
    ui.wait_for(cx, "quick-preview").await;
    assert!(title(cx).ends_with("2/5"), "{}", title(cx));
    let [to_first, to_last] = if cfg!(target_os = "macos") {
        ["cmd-up", "cmd-down"]
    } else {
        ["ctrl-home", "ctrl-end"]
    };
    ui.press(cx, to_last);
    assert!(title(cx).ends_with("5/5"), "{}", title(cx));
    // These only scroll the text
    ui.press(cx, "home");
    assert!(title(cx).ends_with("5/5"), "{}", title(cx));
    ui.press(cx, to_first);
    assert!(title(cx).ends_with("1/5"), "{}", title(cx));
    ui.press(cx, "escape");
    ui.wait_gone(cx, "quick-preview").await;

    let mut steps = 0;
    while !ui.is_focused(cx, "sidebar") {
        ui.press(cx, "shift-tab");
        steps += 1;
        assert!(steps < 40);
    }
    ui.press(cx, last);
    ui.press(cx, first);
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait_for(cx, "history-list").await;
}

#[gpui_kit::test]
async fn texts_scroll_to_their_ends(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let text = |word: &str| -> String { (0..400).map(|ix| format!("{word} {ix}\n")).collect() };
    repo.commit("a.txt", &text("old"), "Old");
    repo.commit("b.txt", "b\n", "Other");
    repo.write("a.txt", text("new"));
    repo.write("b.txt", "c\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:a.txt").await;
    ui.click(cx, "unstaged:a.txt");
    ui.wait_for(cx, "diff-body").await;
    let diff = ui.act(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        workspace.read(cx).shown_diff(cx).expect("a diff on show")
    });
    ui.wait(cx, |_, cx| !diff.read(cx).is_loading()).await;
    ui.act(cx, |window, cx| {
        diff.update(cx, |diff, cx| diff.focus(window, cx))
    });
    let top = |cx: &mut TestAppContext| {
        cx.run_until_parked();
        ui.act(cx, |_, cx| diff.read(cx).top_line(cx))
    };
    let start = top(cx);
    for [first, last] in ends() {
        ui.press(cx, last);
        assert_ne!(top(cx), start, "{last}");
        ui.press(cx, first);
        assert_eq!(top(cx), start, "{first}");
    }
    // The list beside it stayed where it was
    assert_eq!(ui.selected(cx, &["unstaged:a.txt"]), ["unstaged:a.txt"]);

    ui.choose_in(cx, "diff-more", "Blame").await;
    let shows = |line: usize| {
        move |window: &mut Window, _: &mut App| window.try_find(("blame-before", line)).is_some()
    };
    ui.wait(cx, shows(1)).await;
    for [first, last] in ends() {
        ui.press(cx, last);
        ui.wait(cx, |window, _| {
            window.try_find(("blame-before", 1usize)).is_none()
        })
        .await;
        ui.press(cx, first);
        ui.wait(cx, shows(1)).await;
    }
}

#[gpui_kit::test]
async fn the_files_of_a_commit_and_the_journal_have_ends(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    for name in ["a", "b", "c"] {
        repo.write(name, "new\n");
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Three files"]);
    let commit = repo.git(&["rev-parse", "HEAD"]);
    for name in ["One", "Two", "Three"] {
        repo.repo.checkpoint(name).unwrap();
    }
    let [first, last] = ends()[0];
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &commit).await;
    ui.click(cx, &commit);
    ui.wait(cx, |window, _| {
        window.try_find(("commit-file-row", 2usize)).is_some()
    })
    .await;
    // With a diff open the keys go from file to file, as the arrows do
    ui.press(cx, "enter");
    ui.wait_for(cx, "close-diff").await;
    let open = |cx: &mut TestAppContext| {
        ui.act(cx, |_, cx| {
            let workspace = ui.shell.read(cx).workspace().unwrap();
            let diff = workspace.read(cx).shown_diff(cx).unwrap();
            diff.read(cx).target().unwrap().path.clone()
        })
    };
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        let diff = workspace.read(cx).shown_diff(cx);
        diff.is_some_and(|diff| !diff.read(cx).is_loading())
    })
    .await;
    assert_eq!(open(cx), "a");
    ui.press(cx, last);
    assert_eq!(open(cx), "c");
    ui.press(cx, first);
    assert_eq!(open(cx), "a");

    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "journal-view").await;
    let entries = repo.repo.journal(10).unwrap();
    let rows: Vec<String> = entries
        .iter()
        .map(|entry| format!("journal:{}", entry.id))
        .collect();
    let rows: Vec<&str> = rows.iter().map(String::as_str).collect();
    ui.wait_for(cx, rows[rows.len() - 1]).await;
    ui.press(cx, last);
    assert_eq!(ui.selected(cx, &rows), rows[rows.len() - 1..]);
    ui.press(cx, first);
    assert_eq!(ui.selected(cx, &rows), rows[..1]);
}

#[gpui_kit::test]
async fn simple_mode_has_the_same_ends(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let files = ["change:new.txt", "change:one.txt", "change:two.txt"];
    let [first, last] = ends()[0];
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, files[2]).await;
    ui.click(cx, files[1]);
    ui.press(cx, last);
    assert_eq!(ui.selected(cx, &files), files[2..]);
    ui.press(cx, first);
    assert_eq!(ui.selected(cx, &files), files[..1]);

    ui.press(cx, primary!("2"));
    ui.wait(cx, |window, _| window.try_find(("version", 1usize)).is_some())
        .await;
    let selected = |cx: &mut TestAppContext, ix: usize| {
        ui.act(cx, |window, _| window.find(("version", ix)).selected()) == Some(true)
    };
    ui.press(cx, last);
    assert!(selected(cx, 1));
    ui.press(cx, first);
    assert!(selected(cx, 0));
}
