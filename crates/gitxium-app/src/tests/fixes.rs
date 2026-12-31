//! Putting mistakes in local commits right: the wrong branch, the wrong author and a file too many.

use super::*;
use crate::{actions::registry, commands};

fn subjects(repo: &TestRepo, branch: &str) -> String {
    repo.git(&["log", "--reverse", "--format=%s", branch])
        .replace('\n', ",")
}

/// `base` is on the remote; `one` and `two` are not.
fn ahead() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("base", "base\n", "base");
    repo.add_origin();
    repo.commit("one", "1", "one");
    repo.commit("two", "2", "two");
    repo
}

fn effect(ui: &Ui, cx: &mut TestAppContext) -> String {
    ui.act(cx, |window, _| {
        window
            .try_find("fix-effect")
            .and_then(|text| text.label().map(|text| text.to_string()))
            .unwrap_or_default()
    })
}

async fn wait_row(ui: &Ui, cx: &mut TestAppContext, row: (&'static str, usize)) {
    ui.wait(cx, |window, _| window.try_find(row).is_some()).await;
}

fn click_row(ui: &Ui, cx: &mut TestAppContext, row: (&'static str, usize)) {
    ui.act(cx, |window, cx| window.click(row, cx));
}

/// Presses the button once what is on screen is up to date.
async fn apply(ui: &Ui, cx: &mut TestAppContext) {
    ui.wait(cx, |window, _| {
        window
            .try_find("fix-apply")
            .is_some_and(|button| button.disabled() != Some(true))
    })
    .await;
    ui.click(cx, "fix-apply");
    ui.wait_gone(cx, "fix-apply").await;
}

async fn open(ui: &Ui, cx: &mut TestAppContext, command: &'static registry::Command, view: &str) {
    ui.wait_for(cx, "sync").await;
    ui.wait(cx, |_, cx| {
        let shell = ui.shell.read(cx);
        let state = shell.workspace().unwrap().read(cx).state.read(cx);
        state.status().is_some() && state.refs.value.is_some()
    })
    .await;
    ui.perform(cx, command);
    ui.wait_for(cx, view).await;
}

#[gpui_kit::test]
async fn commits_go_to_a_new_branch_with_what_is_not_committed(cx: &mut TestAppContext) {
    let repo = ahead();
    repo.write("base", "unfinished\n");
    let ui = Ui::repo(cx, &repo, false).await;
    open(&ui, cx, &registry::FIX_BRANCH, "move-view").await;
    // Without a name there is nothing to do yet
    assert_eq!(effect(&ui, cx), "");
    ui.act(cx, |window, cx| window.input("topic", cx));
    ui.wait_for(cx, "fix-effect").await;
    let text = effect(&ui, cx);
    assert!(
        text.starts_with("2 commits go to topic, and main goes back to “base”."),
        "{text}"
    );
    // Only the latest one after all
    click_row(&ui, cx, ("move-commit", 1));
    ui.wait(cx, |window, _| {
        let text = window
            .try_find("fix-effect")
            .and_then(|text| text.label().map(|text| text.to_string()));
        text.is_some_and(|text| text.starts_with("1 commit"))
    })
    .await;
    apply(&ui, cx).await;
    assert_eq!(subjects(&repo, "main"), "base,one");
    assert_eq!(subjects(&repo, "topic"), "base,one,two");
    assert_eq!(repo.git(&["branch", "--show-current"]), "topic");
    assert_eq!(repo.read("base"), "unfinished\n");
    repo.repo.undo().unwrap();
    assert_eq!(subjects(&repo, "main"), "base,one,two");
    assert_eq!(repo.git(&["branch", "--list", "topic"]), "");
}

#[gpui_kit::test]
async fn published_commits_move_only_after_a_second_look(cx: &mut TestAppContext) {
    let repo = ahead();
    repo.git(&["push", "-q", "origin", "main"]);
    repo.git(&["branch", "other", "main~2"]);
    let latest = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, &latest).await;
    ui.open_menu(cx, &latest);
    ui.choose(cx, "Move commits to another branch");
    ui.wait_for(cx, "move-view").await;
    ui.click(cx, "move-existing");
    wait_row(&ui, cx, ("move-branch", 0)).await;
    click_row(&ui, cx, ("move-branch", 0));
    ui.wait_for(cx, "move-accept").await;
    let disabled = |ui: &Ui, cx: &mut TestAppContext| {
        ui.act(cx, |window, _| window.find("fix-apply").disabled() == Some(true))
    };
    assert!(disabled(&ui, cx));
    ui.click(cx, "move-accept");
    apply(&ui, cx).await;
    assert_eq!(subjects(&repo, "main"), "base,one");
    assert_eq!(subjects(&repo, "other"), "base,two");
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");
}

#[gpui_kit::test]
async fn what_is_in_the_way_is_said_before_anything_changes(cx: &mut TestAppContext) {
    let repo = ahead();
    repo.write("two", "still working");
    let ui = Ui::repo(cx, &repo, false).await;
    open(&ui, cx, &registry::FIX_BRANCH, "move-view").await;
    ui.act(cx, |window, cx| window.input("main", cx));
    ui.wait_for(cx, "fix-blocked").await;
    ui.act(cx, |window, cx| window.input("-topic", cx));
    ui.wait_for(cx, "fix-effect").await;
    ui.click(cx, "move-switch");
    ui.wait_for(cx, "fix-blocked").await;
    let reason = ui.act(cx, |window, _| {
        window.find("fix-blocked").label().unwrap_or_default().to_string()
    });
    assert!(reason.contains("two"), "{reason}");
    ui.click(cx, "fix-cancel");
    ui.wait_gone(cx, "move-view").await;
    assert_eq!(subjects(&repo, "main"), "base,one,two");
    assert_eq!(repo.repo.journal(5).unwrap(), vec![]);
}

#[gpui_kit::test]
async fn an_unusual_identity_is_mentioned_and_the_commits_are_corrected(cx: &mut TestAppContext) {
    let repo = ahead();
    repo.commit("three", "3", "three");
    repo.git(&["config", "user.email", "me@work.example"]);
    repo.git(&["config", "user.name", "Me"]);
    repo.write("base", "changed\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("1"));
    ui.wait_for(cx, "unusual-author").await;
    let text = ui.act(cx, |window, _| {
        window
            .find("unusual-author")
            .label()
            .unwrap_or_default()
            .to_string()
    });
    assert!(
        text.contains("me@work.example") && text.contains("test@example.com"),
        "{text}"
    );
    ui.click(cx, "unusual-change");
    ui.wait_for(cx, "prompt-submit").await;
    ui.click(cx, "prompt-cancel");
    ui.wait_gone(cx, "prompt-submit").await;
    open(&ui, cx, &registry::FIX_AUTHOR, "author-view").await;
    ui.wait_for(cx, "fix-effect").await;
    let text = effect(&ui, cx);
    assert!(
        text.starts_with("3 commits will be by Me <me@work.example>."),
        "{text}"
    );
    apply(&ui, cx).await;
    assert_eq!(
        repo.git(&["log", "--format=%ae"]).replace('\n', ","),
        "me@work.example,me@work.example,me@work.example,test@example.com"
    );
    // These commits are proof enough that the address is meant
    ui.wait_gone(cx, "unusual-author").await;
}

#[gpui_kit::test]
async fn a_dismissed_notice_stays_away(cx: &mut TestAppContext) {
    let repo = ahead();
    repo.git(&["config", "user.email", "me@work.example"]);
    repo.write("base", "changed\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("1"));
    ui.wait_for(cx, "unusual-author").await;
    ui.click(cx, "unusual-dismiss");
    ui.wait_gone(cx, "unusual-author").await;
    ui.wait(cx, |_, _| repo.repo.identity_notice().unwrap().is_none())
        .await;
}

#[gpui_kit::test]
async fn commits_of_others_keep_their_author_unless_asked(cx: &mut TestAppContext) {
    let repo = ahead();
    repo.write("three", "3");
    repo.git(&["add", "three"]);
    repo.git(&["commit", "-qm", "three", "--author=Colleague <c@example.com>"]);
    repo.git(&["config", "user.email", "me@work.example"]);
    let ui = Ui::repo(cx, &repo, false).await;
    open(&ui, cx, &registry::FIX_AUTHOR, "author-view").await;
    wait_row(&ui, cx, ("author-from", 1)).await;
    apply(&ui, cx).await;
    assert_eq!(
        repo.git(&["log", "--format=%ae"]).replace('\n', ","),
        "c@example.com,me@work.example,me@work.example,test@example.com"
    );
}

#[gpui_kit::test]
async fn a_file_is_chosen_and_taken_out(cx: &mut TestAppContext) {
    let repo = ahead();
    repo.commit(".env", "KEY=1", "settings");
    let ui = Ui::repo(cx, &repo, false).await;
    open(&ui, cx, &registry::FIX_FILE, "take-out-view").await;
    // The suspicious one is first
    wait_row(&ui, cx, ("take-out", 0)).await;
    click_row(&ui, cx, ("take-out", 0));
    ui.wait_for(cx, "fix-effect").await;
    let text = effect(&ui, cx);
    assert!(
        text.contains("nothing else in them") && text.contains("settings"),
        "{text}"
    );
    apply(&ui, cx).await;
    assert_eq!(subjects(&repo, "main"), "base,one,two");
    assert_eq!(repo.read(".env"), "KEY=1");
    assert_eq!(repo.read(".gitignore"), "/.env\n");
}

#[gpui_kit::test]
async fn a_file_of_a_commit_is_taken_out_from_its_menu(cx: &mut TestAppContext) {
    let repo = ahead();
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.state(cx);
    ui.act(cx, |window, cx| {
        commands::take_out_file(&state, Some("one".into()), window, cx);
    });
    ui.wait_for(cx, "take-out-keep").await;
    ui.click(cx, "take-out-keep");
    ui.click(cx, "take-out-ignore");
    apply(&ui, cx).await;
    assert_eq!(subjects(&repo, "main"), "base,two");
    assert!(!repo.path().join("one").exists() && !repo.path().join(".gitignore").exists());
    // What the remote has cannot be taken back
    ui.act(cx, |window, cx| {
        commands::take_out_file(&state, Some("base".into()), window, cx);
    });
    ui.wait_for(cx, "fix-blocked").await;
}

#[cfg(unix)]
#[gpui_kit::test]
async fn a_push_refused_for_a_file_offers_to_take_it_out(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let repo = ahead();
    let hook = repo.sibling("origin.git").join("hooks/pre-receive");
    let text = "error: File two is 120.00 MB; this exceeds GitHub's file size limit of 100.00 MB\n\
        error: GH001: Large files detected.";
    std::fs::write(
        &hook,
        format!("#!/bin/sh\ncat >&2 <<'EOF'\n{text}\nEOF\nexit 1\n"),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let ui = Ui::repo(cx, &repo, false).await;
    let state = ui.state(cx);
    ui.act(cx, |_, cx| {
        commands::run(&state, crate::state::Op::network("push"), cx, |repo| {
            let options = gitxium_core::remote::PushOptions::default();
            repo.push(&options, &gitxium_core::runner::Cancel::new(), &mut |_| {})
        });
    });
    // The notice slides in
    ui.wait(cx, |window, _| {
        let button = window.try_find("take-out-refused");
        button.is_some_and(|button| button.visible())
    })
    .await;
    ui.click(cx, "take-out-refused");
    ui.wait_for(cx, "take-out-view").await;
    apply(&ui, cx).await;
    assert_eq!(subjects(&repo, "main"), "base,one");
    assert_eq!(repo.read("two"), "2");
}
