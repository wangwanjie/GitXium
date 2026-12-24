//! Whole acceptance scenarios from docs/PRODUCT_REVIEW.md, from start to end.

use gitxium_core::{conflict::Resolution, runner::Git};

use super::*;
use crate::commands;

/// T02: looking at every version of a file and changing one's mind about a draft leaves no trace.
#[gpui_kit::test]
async fn t02_looking_changes_nothing(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n2\n", "First");
    let head = repo.git(&["rev-parse", "HEAD"]);
    repo.write("a.txt", "1 staged\n2\n");
    repo.git(&["add", "a.txt"]);
    repo.write("a.txt", "1 staged\n2 later\n");
    repo.write("b.txt", "new\n");
    let everything = || {
        (
            std::fs::read(repo.path().join(".git/index")).unwrap(),
            repo.git(&["for-each-ref"]),
            repo.git(&["status", "--porcelain=v2"]),
            repo.git(&["count-objects"]),
            repo.repo.journal(10).unwrap().len(),
        )
    };
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:a.txt").await;
    let before = everything();
    let shown = |ui: &Ui, cx: &mut TestAppContext| -> Vec<String> {
        ui.act(cx, |window, _| {
            (0..2usize)
                .filter_map(|ix| Some(window.try_find(("content-line", ix))?.label()?.to_owned()))
                .collect()
        })
    };
    for (row, lines) in [
        ("staged:a.txt", vec!["1 staged", "2"]),
        ("unstaged:a.txt", vec!["1 staged", "2 later"]),
        ("unstaged:b.txt", vec!["new"]),
    ] {
        ui.click(cx, row);
        ui.toggle_preview(cx);
        ui.wait(cx, |window, _| {
            window.try_find(("content-line", 0usize)).is_some()
        })
        .await;
        assert_eq!(shown(&ui, cx), lines, "{row}");
        ui.press(cx, "escape");
        ui.wait_gone(cx, "quick-preview").await;
    }
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &head).await;
    ui.press(cx, primary!("1"));
    ui.type_message(cx, "My draft");
    // No service is chosen, so asking for a text only leads to the settings
    ui.click(cx, "ai-draft");
    ui.settle(cx).await;
    ui.press(cx, "escape");
    let kept = ui.act(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().read(cx);
        workspace.commit_message(cx)
    });
    assert_eq!(kept, "My draft");
    assert_eq!(everything(), before);
}

/// T08: five commits become two, with conflicts on the way and a restart in between. The remote sees none of it.
#[gpui_kit::test]
async fn t08_organizing_survives_conflicts_and_a_restart(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("base", "0\n", "base");
    let origin = repo.add_origin();
    for (path, text, message) in [
        ("login", "1\n", "login"),
        ("docs", "1\n", "docs"),
        ("login", "2\n", "fix login"),
        ("docs", "2\n", "fix docs"),
        ("login", "3\n", "fix login again"),
    ] {
        repo.commit(path, text, message);
    }
    let there = || Git::at(&origin).args(["for-each-ref"]).run().unwrap().text();
    let (published, tree) = (there(), repo.git(&["rev-parse", "HEAD^{tree}"]));
    let subjects = || repo.git(&["log", "--reverse", "--format=%s"]).replace('\n', ",");
    {
        let ui = Ui::repo(cx, &repo, false).await;
        ui.wait_for(cx, "sync").await;
        let state = ui.state(cx);
        ui.act(cx, |window, cx| {
            commands::organize_history(&state, "HEAD~5".into(), window, cx)
        });
        ui.wait_for(cx, "draft:4").await;
        // The second fix goes before the first, which cannot work without a decision
        for key in [
            "down", "down", "down", "down", "alt-up", "alt-up", "alt-up", "down", "alt-down", "down", "f",
            "up", "up", "f", "up", "f",
        ] {
            ui.press(cx, key);
        }
        ui.click(cx, "draft-apply");
        ui.wait_for(cx, "ok").await;
        ui.click(cx, "ok");
        ui.wait_for(cx, "ongoing").await;
        assert_eq!(there(), published);
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "sequence").await;
    for _ in 0..2 {
        ui.wait_for(cx, "conflict:login").await;
        repo.repo
            .resolve_conflict("login", &Resolution::Content("3\n".into()))
            .unwrap();
        ui.press(cx, primary!("r"));
        ui.wait_gone(cx, "conflict:login").await;
        ui.settle(cx).await;
        ui.click(cx, "ongoing-continue");
        ui.settle(cx).await;
    }
    ui.wait_for(cx, "rewrite-result").await;
    assert_eq!(subjects(), "base,login,docs");
    assert_eq!(repo.git(&["rev-parse", "HEAD^{tree}"]), tree);
    assert_eq!(there(), published);
}

/// T10: in a history of 100,000 commits, one is found, opened and left again without the mouse.
#[gpui_kit::test]
async fn t10_a_large_history_is_searched_from_the_keyboard(cx: &mut TestAppContext) {
    const COMMITS: usize = 100_000;
    let repo = TestRepo::new();
    let mut stream = String::from("blob\nmark :1\ndata 2\nx\n\n");
    for ix in 0..COMMITS {
        let message = if ix == 777 {
            "The needle".to_owned()
        } else {
            format!("Change {ix}")
        };
        stream += &format!(
            "commit refs/heads/big\nmark :{}\ncommitter Dev <dev@example.com> {} +0000\ndata {}\n{message}\n",
            ix + 2,
            1_500_000_000 + ix * 60,
            message.len(),
        );
        if ix == 0 {
            stream += "M 100644 :1 a.txt\n";
        }
        stream.push('\n');
    }
    repo.repo
        .git()
        .writes()
        .args(["fast-import", "--quiet"])
        .stdin(stream)
        .run()
        .unwrap();
    repo.git(&["symbolic-ref", "HEAD", "refs/heads/big"]);
    repo.git(&["reset", "-q", "--hard"]);
    let needle = repo.git(&["log", "-1", "--format=%H", "--grep=The needle"]);
    let latest = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &latest).await;
    ui.press(cx, primary!("f"));
    ui.act(cx, |window, cx| window.input("needle", cx));
    // Loading goes on meanwhile; an early "nothing found" would be wrong
    let status = |window: &Window| {
        let found = window.try_find("search-status")?;
        Some(found.label()?.to_owned())
    };
    let mut early = None;
    for _ in 0..60 {
        let done = ui.act(cx, |window, _| status(window)).is_some_and(|text| {
            if text == "Found: 0" {
                early = Some(text.clone());
            }
            text == "Found: 1"
        });
        if done {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
        cx.run_until_parked();
    }
    assert_eq!(early, None);
    ui.wait_for(cx, &needle).await;
    ui.press(cx, "down");
    ui.press(cx, "space");
    ui.wait_for(cx, "preview-commit").await;
    ui.press(cx, "escape");
    ui.wait_gone(cx, "quick-preview").await;
    ui.press(cx, primary!("f"));
    ui.press(cx, "escape");
    // The whole history is back, with the found commit among its neighbours
    let neighbour = repo.git(&["rev-parse", &format!("{needle}^")]);
    ui.wait_for(cx, &neighbour).await;
}
