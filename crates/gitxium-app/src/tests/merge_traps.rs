//! The same conflict twice, changes that a revert keeps out of a merge, commits that never came over, and lock files.

use gitxium_core::{ErrorCode, conflict::Resolution, model::RefInfo};

use super::*;
use crate::{
    actions::{perform, registry, target::Object, target::Target},
    views::settings_dialog::{self, Section},
};

impl Ui {
    async fn wait_heard(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| {
            window
                .try_find(name.clone())
                .is_some_and(|element| element.label().is_some_and(|label| label.contains(text)))
        })
        .await;
    }

    async fn on_branch(&self, cx: &mut TestAppContext, command: &'static registry::Command, name: &str) {
        self.wait_for(cx, name).await;
        self.act(cx, |window, cx| {
            let state = self.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            let info: RefInfo = {
                let refs = state.read(cx).refs.value.clone().unwrap();
                (**refs.find(name).unwrap()).clone()
            };
            let target = Target::new(&state, Object::of_ref(&info));
            perform(command, Some(target), window, cx);
        });
    }

    fn is_on(&self, cx: &mut TestAppContext, name: &str) -> bool {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.try_find(name).is_some())
    }
}

/// Both branches change `file` in the same place.
fn diverged(file: &str) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit(file, "1\nbase\n3\n", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit(file, "1\ntheirs\n3\n", "Theirs");
    repo.git(&["switch", "-q", "main"]);
    repo.commit(file, "1\nours\n3\n", "Ours");
    repo
}

fn merge(repo: &TestRepo) {
    let error = repo.repo.merge("topic", Default::default()).unwrap_err();
    assert_eq!(error.code, ErrorCode::Conflict);
}

#[gpui_kit::test]
async fn a_resolution_is_offered_to_be_remembered(cx: &mut TestAppContext) {
    let repo = diverged("f");
    merge(&repo);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "remember-conflicts").await;
    ui.wait_for(cx, "take-ours").await;
    ui.click(cx, "take-ours");
    ui.wait_gone(cx, "conflict:f").await;
    ui.wait_visible(cx, "offer-remember").await;
    // Nothing happened without being asked for
    assert!(!repo.repo.remembers_conflicts().unwrap());
    ui.click(cx, "offer-remember");
    ui.wait(cx, |_, _| repo.repo.remembers_conflicts().unwrap()).await;
    repo.repo.continue_ongoing().unwrap();
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    merge(&repo);
    assert_eq!(repo.read("f"), "1\nours\n3\n");
}

#[gpui_kit::test]
async fn a_remembered_resolution_is_accepted_or_forgotten(cx: &mut TestAppContext) {
    let repo = diverged("f");
    repo.repo.remember_conflicts(true).unwrap();
    merge(&repo);
    let old = Resolution::Content("1\nold\n3\n".into());
    repo.repo.resolve_conflict("f", &old).unwrap();
    repo.repo.continue_ongoing().unwrap();
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    merge(&repo);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "conflict-remembered").await;
    ui.wait(cx, |window, _| {
        window
            .try_find("accept-remembered")
            .is_some_and(|button| button.disabled() != Some(true))
    })
    .await;
    assert_eq!(ui.result(cx, "f"), "1\nold\n3\n");
    ui.click(cx, "forget-remembered");
    ui.wait_gone(cx, "conflict-remembered").await;
    ui.wait_heard(cx, "conflict-state", "1 of 1").await;
    assert!(repo.read("f").contains("<<<<<<<"));
    ui.click(cx, "take-theirs");
    ui.wait_gone(cx, "conflict:f").await;
    repo.repo.continue_ongoing().unwrap();
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    merge(&repo);
    ui.wait_for(cx, "conflict-remembered").await;
    ui.wait(cx, |window, _| {
        window
            .try_find("accept-remembered")
            .is_some_and(|button| button.disabled() != Some(true))
    })
    .await;
    ui.click(cx, "accept-remembered");
    ui.wait_gone(cx, "conflict:f").await;
    assert_eq!(repo.git(&["show", ":f"]), "1\ntheirs\n3");
    // It is on already, so nobody is asked
    assert!(!ui.is_on(cx, "offer-remember"));
}

#[gpui_kit::test]
async fn the_memory_is_a_setting_of_the_repository(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |window, cx| {
        settings_dialog::open(Section::Commit, window, cx)
    });
    let ready = |window: &mut Window| {
        window
            .try_find("setting-remember-conflicts")
            .is_some_and(|switch| switch.disabled() != Some(true))
    };
    ui.wait(cx, |window, _| ready(window)).await;
    ui.click(cx, "setting-remember-conflicts");
    ui.wait(cx, |_, _| repo.repo.remembers_conflicts().unwrap()).await;
    ui.wait(cx, |window, _| ready(window)).await;
    ui.click(cx, "setting-remember-conflicts");
    ui.wait(cx, |_, _| !repo.repo.remembers_conflicts().unwrap())
        .await;
}

#[gpui_kit::test]
async fn a_lock_file_names_the_command_that_writes_it(cx: &mut TestAppContext) {
    let repo = diverged("web/Cargo.lock");
    merge(&repo);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_heard(cx, "conflict-lock-file", "Cargo.toml").await;
    ui.click(cx, "copy-lock-command");
    let copied = ui.act(cx, |_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some("cargo update --workspace"));
    ui.click(cx, "lock-theirs");
    ui.wait_gone(cx, "conflict:web/Cargo.lock").await;
    assert_eq!(repo.read("web/Cargo.lock"), "1\ntheirs\n3\n");
}

/// `topic` was merged and reverted; with `more` it has another commit since.
fn reverted(more: bool) -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("base", "base", "Base");
    repo.git(&["switch", "-qc", "topic"]);
    repo.commit("feature", "feature", "Feature");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("main", "main", "Main");
    repo.git(&["merge", "-q", "--no-edit", "topic"]);
    repo.git(&["revert", "--no-edit", "-m", "1", "HEAD"]);
    if more {
        repo.git(&["switch", "-q", "topic"]);
        repo.commit("more", "more", "More");
        repo.git(&["switch", "-q", "main"]);
    }
    repo
}

#[gpui_kit::test]
async fn a_merge_says_what_it_would_leave_out(cx: &mut TestAppContext) {
    let repo = reverted(true);
    let head = repo.git(&["rev-parse", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.on_branch(cx, &registry::INTEGRATE, "refs/heads/topic").await;
    ui.wait_heard(cx, "taken-back", "Feature").await;
    ui.click(cx, "restore-taken-back");
    ui.wait_heard(cx, "integrate-apply", "Bring Back").await;
    ui.click(cx, "integrate-apply");
    ui.wait(cx, |_, _| repo.path().join("more").exists()).await;
    ui.wait_gone(cx, "integration-view").await;
    assert_eq!(repo.read("feature"), "feature");
    repo.repo.undo().unwrap();
    assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
}

#[gpui_kit::test]
async fn missing_code_is_found_when_nothing_is_left_to_merge(cx: &mut TestAppContext) {
    let repo = reverted(false);
    repo.git(&["branch", "plain", "HEAD~2"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.on_branch(cx, &registry::TAKEN_BACK, "refs/heads/plain").await;
    ui.settle(cx).await;
    assert!(!ui.is_on(cx, "integration-view"));
    ui.on_branch(cx, &registry::TAKEN_BACK, "refs/heads/topic").await;
    ui.wait_heard(cx, "integrate-apply", "Bring Back 1").await;
    assert!(!ui.is_on(cx, "restore-taken-back"));
    ui.click(cx, "integrate-apply");
    ui.wait(cx, |_, _| repo.path().join("feature").exists()).await;
}

#[gpui_kit::test]
async fn missing_commits_are_picked_and_copied(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("base", "base", "Base");
    repo.git(&["switch", "-qc", "release"]);
    let one = repo.commit("one", "1", "Fix one");
    let two = repo.commit("two", "2", "Fix two");
    let three = repo.commit("three", "3", "Fix three");
    repo.git(&["switch", "-q", "main"]);
    repo.commit("main", "main", "Main");
    repo.git(&["cherry-pick", &one]);
    // Merged and taken back: part of the history, and yet missing
    repo.git(&["cherry-pick", &three]);
    repo.git(&["revert", "--no-edit", "HEAD"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.on_branch(cx, &registry::MISSING_COMMITS, "refs/heads/release")
        .await;
    ui.wait_heard(cx, "missing-count", "2 missing").await;
    let row = |id: &str| format!("missing:{id}");
    assert!(ui.is_on(cx, &row(&two)) && !ui.is_on(cx, &row(&one)));
    ui.wait_heard(cx, &row(&three), "Reverted there").await;
    ui.click(cx, "missing-all");
    ui.wait_heard(cx, &row(&one), "Copied already").await;
    // The other way around only what main has, which cannot be copied to another branch
    ui.click(cx, "missing-swap");
    ui.wait_heard(cx, "missing-count", "1 missing").await;
    ui.click(cx, "missing-select-all");
    ui.act(cx, |window, _| {
        assert_eq!(window.find("missing-copy").disabled(), Some(true));
    });
    ui.click(cx, "missing-swap");
    ui.wait_heard(cx, "missing-count", "2 missing").await;
    ui.click(cx, "missing-select-all");
    ui.wait_heard(cx, "missing-copy", "Copy 2 to main").await;
    ui.click(cx, "missing-copy");
    ui.wait_for(cx, "replay-view").await;
    ui.wait_heard(cx, "replay-apply", "2").await;
    ui.click(cx, "replay-apply");
    ui.wait_subject(cx, &repo, "Fix three").await;
    assert_eq!((repo.read("two"), repo.read("three")), ("2".into(), "3".into()));
}

#[gpui_kit::test]
async fn a_comparison_leads_to_the_missing_commits(cx: &mut TestAppContext) {
    let repo = diverged("f");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.on_branch(cx, &registry::COMPARE_BASE_REF, "refs/heads/main")
        .await;
    ui.on_branch(cx, &registry::COMPARE_REF, "refs/heads/topic").await;
    ui.wait_for(cx, "compare-missing").await;
    ui.click(cx, "compare-missing");
    ui.wait_heard(cx, "missing-count", "1 missing").await;
    let topic = repo.git(&["rev-parse", "topic"]);
    ui.wait_heard(cx, &format!("missing:{topic}"), "Theirs").await;
}
