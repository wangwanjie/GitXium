//! Branch folders and selections, transfers with options, Git Flow, submodules, LFS and the other repository tools.

use std::time::Duration;

use gpui_kit::{Modifiers, component::WindowExt as _};

use super::*;
use crate::actions::registry;

impl Ui {
    pub(super) fn click_with(&self, cx: &mut TestAppContext, name: &str, modifiers: Modifiers) {
        let name = id(name.to_owned());
        self.act(cx, |window, cx| window.click_with_modifiers(name, modifiers, cx));
    }

    /// Fills in a text of the open form.
    pub(super) fn enter(&self, cx: &mut TestAppContext, part: usize, text: &str) {
        self.act(cx, |window, cx| window.click(("sheet-text", part), cx));
        self.press(cx, primary!("a"));
        self.act(cx, |window, cx| window.input(text, cx));
    }

    async fn wait_git(&self, cx: &mut TestAppContext, repo: &TestRepo, args: &[&str], wanted: &str) {
        self.wait(cx, |_, _| repo.git(args) == wanted).await;
    }
}

const NAMES: [&str; 3] = ["for-each-ref", "--format=%(refname:short)", "refs/heads"];

#[gpui_kit::test]
async fn branches_fold_filter_and_are_deleted_together(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    for name in ["feature/ui/a", "feature/ui/b", "feature/login", "fix"] {
        repo.git(&["branch", name]);
    }
    let ui = Ui::repo(cx, &repo, false).await;
    let folder = "folder:heads:feature/";
    ui.wait_for(cx, "refs/heads/feature/ui/a").await;
    ui.click(cx, "folder:heads:feature/ui/");
    ui.wait_gone(cx, "refs/heads/feature/ui/a").await;
    ui.wait_for(cx, "refs/heads/feature/login").await;
    ui.click(cx, folder);
    ui.wait_gone(cx, "refs/heads/feature/login").await;

    // A search also finds what is folded away, and nothing else stays
    ui.click(cx, "sidebar-filter");
    ui.act(cx, |window, cx| window.input("FEAT b", cx));
    ui.wait_for(cx, "refs/heads/feature/ui/b").await;
    ui.wait_gone(cx, "refs/heads/fix").await;
    ui.wait_gone(cx, folder).await;
    ui.press(cx, primary!("a"));
    ui.press(cx, "backspace");
    ui.wait_for(cx, folder).await;
    ui.click(cx, folder);

    // Two chosen ones make one step, which one undo takes back
    let more = ui.act(cx, |_, cx| Modifiers::secondary_key(cx));
    ui.wait_for(cx, "refs/heads/feature/login").await;
    ui.click_with(cx, "refs/heads/feature/login", more);
    ui.click_with(cx, "refs/heads/fix", more);
    ui.open_menu(cx, "refs/heads/fix");
    let (label, enabled) = ui.menu_entry(cx, "Fetch selected");
    assert!(!enabled && label.contains("remote branch"), "{label}");
    ui.choose(cx, "Delete selected");
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_git(cx, &repo, &NAMES, "feature/ui/a\nfeature/ui/b\nmain")
        .await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "undo");
    ui.wait_git(
        cx,
        &repo,
        &NAMES,
        "feature/login\nfeature/ui/a\nfeature/ui/b\nfix\nmain",
    )
    .await;

    // A folder stands for everything in it, and the branch that is checked out blocks the question
    repo.git(&["checkout", "-q", "feature/login"]);
    ui.perform(cx, &registry::REFRESH);
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let refs = state.read(cx).refs.value.clone().unwrap();
        refs.head().is_some_and(|info| info.name == "feature/login")
    })
    .await;
    ui.open_menu(cx, folder);
    ui.choose(cx, "Delete selected");
    ui.wait_for(cx, "ok").await;
    ui.act(cx, |window, _| {
        assert_eq!(window.find("ok").disabled(), Some(true));
    });
}

#[gpui_kit::test]
async fn recent_branches_come_first(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    repo.git(&["checkout", "-q", "-b", "topic"]);
    repo.git(&["checkout", "-q", "main"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "recent:refs/heads/topic").await;
    ui.wait_for(cx, "refs/heads/topic").await;
}

#[gpui_kit::test]
async fn tidying_ticks_only_what_loses_nothing(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    for name in ["done", "develop"] {
        repo.git(&["branch", name]);
    }
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/done").await;
    ui.perform(cx, &registry::TIDY_BRANCHES);
    ui.wait_for(cx, "sheet-check:done").await;
    ui.act(cx, |window, _| {
        assert_eq!(window.find("sheet-check:develop").disabled(), Some(true));
    });
    ui.click(cx, "sheet-submit");
    ui.wait_git(cx, &repo, &NAMES, "develop\nmain").await;
}

#[gpui_kit::test]
async fn a_remote_tag_is_deleted_only_after_a_warning(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    repo.add_origin();
    repo.git(&["tag", "v1"]);
    repo.git(&["push", "-q", "origin", "v1"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "section:Tags").await;
    ui.click(cx, "section:Tags");
    ui.wait_for(cx, "refs/tags/v1").await;
    ui.open_menu(cx, "refs/tags/v1");
    ui.choose(cx, "Delete tag on remote");
    ui.wait_for(cx, "ok").await;
    let there = ["ls-remote", "--tags", "origin"];
    assert!(repo.git(&there).contains("v1"));
    ui.click(cx, "ok");
    ui.wait_git(cx, &repo, &there, "").await;
    assert_eq!(repo.git(&["tag"]), "v1", "the local tag stays");
}

#[gpui_kit::test]
async fn pulls_with_changes_put_aside(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    repo.commit("b", "b\n", "two");
    repo.add_origin();
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    repo.write("a", "draft\n");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:a").await;
    ui.perform(cx, &registry::PULL_OPTIONS);
    ui.wait_for(cx, "sheet").await;
    // Always a merge commit; the switch is on already, because there are changes
    ui.click(cx, "sheet-choice:0:2");
    ui.click(cx, "sheet-submit");
    ui.wait_git(cx, &repo, &["rev-list", "--count", "--merges", "HEAD"], "1")
        .await;
    ui.wait(cx, |_, _| repo.read("a") == "draft\n").await;
}

#[gpui_kit::test]
async fn new_commits_arrive_by_themselves(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1", "one");
    repo.add_origin();
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.auto_fetch_minutes = 5;
    })
    .await;
    ui.wait_for(cx, "refs/heads/main").await;
    let tip = repo.git(&["commit-tree", "-p", "HEAD", "-m", "theirs", "HEAD^{tree}"]);
    let refspec = format!("{tip}:refs/heads/main");
    let path = repo.sibling("origin.git").to_string_lossy().into_owned();
    // Pushing to the path leaves the local record of the remote as it was
    repo.git(&["push", "-q", &path, &refspec]);
    repo.git(&["update-ref", "refs/remotes/origin/main", "HEAD"]);
    cx.executor().advance_clock(Duration::from_secs(5 * 60 + 31));
    ui.wait_git(cx, &repo, &["rev-parse", "origin/main"], &tip).await;
    ui.act(cx, |window, cx| assert!(!window.has_active_dialog(cx)));
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s"]),
        "one",
        "nothing is merged"
    );
}

#[gpui_kit::test]
async fn git_flow_stops_at_a_conflict_and_goes_on(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "base\n", "one");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/main").await;
    assert!(!ui.enabled(cx, &registry::FLOW_START));
    ui.perform(cx, &registry::FLOW_INIT);
    ui.wait_for(cx, "sheet").await;
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "refs/heads/develop").await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let flow = state.read(cx).flow.value.clone();
        flow.is_some_and(|flow| flow.config.is_some())
    })
    .await;
    ui.perform(cx, &registry::FLOW_START);
    ui.wait_for(cx, "sheet").await;
    ui.click(cx, "sheet-choice:0:2");
    ui.enter(cx, 1, "1.0");
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "refs/heads/release/1.0").await;

    repo.commit("a", "release\n", "on release");
    repo.git(&["checkout", "-q", "develop"]);
    repo.commit("a", "develop\n", "on develop");
    ui.perform(cx, &registry::REFRESH);
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let refs = state.read(cx).refs.value.clone().unwrap();
        refs.head().is_some_and(|info| info.name == "develop")
    })
    .await;
    ui.open_menu(cx, "refs/heads/release/1.0");
    ui.choose(cx, "Finish release/1.0");
    ui.wait_for(cx, "sheet").await;
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "flow-pending").await;
    repo.write("a", "both\n");
    repo.git(&["add", "a"]);
    ui.perform(cx, &registry::REFRESH);
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state
            .read(cx)
            .status()
            .is_some_and(|status| status.conflicts.is_empty())
    })
    .await;
    ui.click(cx, "flow-continue");
    ui.wait_gone(cx, "flow-pending").await;
    assert_eq!(repo.git(&NAMES), "develop\nmain");
    assert_eq!(repo.git(&["tag"]), "1.0");
}

#[gpui_kit::test]
async fn submodules_are_listed_updated_and_opened(cx: &mut TestAppContext) {
    let library = TestRepo::new();
    let first = library.commit("lib.txt", "1", "first");
    library.commit("lib.txt", "2", "second");
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let url = library.path().to_string_lossy().into_owned();
    repo.git(&[
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &url,
        "lib",
    ]);
    repo.git(&["commit", "-q", "-m", "add library"]);
    repo.git(&["-C", "lib", "checkout", "-q", &first]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "submodule:lib").await;
    ui.open_menu(cx, "submodule:lib");
    ui.choose(cx, "Show changed commits");
    ui.wait_for(cx, "listing").await;
    ui.click(cx, "listing-close");
    ui.wait_gone(cx, "listing").await;
    ui.open_menu(cx, "submodule:lib");
    ui.choose(cx, "Update to recorded commit");
    ui.wait(cx, |_, _| repo.read("lib/lib.txt") == "2").await;
    ui.open_menu(cx, "submodule:lib");
    ui.choose(cx, "Open in new tab");
    let inside = dunce_path(&repo.path().join("lib"));
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace();
        workspace.is_some_and(|workspace| dunce_path(&workspace.read(cx).state.read(cx).path()) == inside)
    })
    .await;
}

fn dunce_path(path: &std::path::Path) -> PathBuf {
    path.canonicalize().unwrap()
}

#[gpui_kit::test]
async fn worktrees_take_ignored_folders_along(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit(".gitignore", "node_modules/\n", "ignore");
    repo.write("node_modules/x.js", "code");
    let supported = repo
        .repo
        .carry_choice(repo.path().parent().unwrap())
        .unwrap()
        .unsupported
        .is_none();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/main").await;
    ui.perform(cx, &registry::ADD_WORKTREE);
    ui.wait_for(cx, "sheet").await;
    ui.enter(cx, 2, "topic");
    let there = repo.sibling("wt");
    ui.enter(cx, 3, &there.to_string_lossy());
    if supported {
        ui.click(cx, "sheet-check:node_modules/");
    }
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| there.join(".gitignore").exists()).await;
    if supported {
        ui.wait(cx, |_, _| there.join("node_modules/x.js").exists()).await;
    }
    let row = format!("worktree:{}", repo.repo.worktrees().unwrap()[1].path.display());
    ui.wait_for(cx, &row).await;

    // Locked ones offer the way back instead
    ui.wait_gone(cx, "sheet").await;
    ui.open_menu(cx, &row);
    ui.choose(cx, "Lock worktree");
    ui.wait_for(cx, "sheet").await;
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| repo.repo.worktrees().unwrap()[1].locked).await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        let known = state.read(cx).worktrees.value.clone();
        known.is_some_and(|all| all.len() == 2 && all[1].locked)
    })
    .await;
    ui.open_menu(cx, &row);
    assert!(ui.menu_entry(cx, "Unlock worktree").1);
}

#[gpui_kit::test]
async fn lfs_shows_what_is_missing(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    for key in ["clean", "smudge", "process"] {
        repo.git(&["config", &format!("filter.lfs.{key}"), ""]);
    }
    repo.git(&["config", "filter.lfs.required", "false"]);
    repo.commit(
        ".gitattributes",
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
        "rules",
    );
    let id = "ab".repeat(32);
    let pointer = format!("version https://git-lfs.github.com/spec/v1\noid sha256:{id}\nsize 5\n");
    repo.commit("a.bin", &pointer, "pointer");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/main").await;
    ui.perform(cx, &registry::LFS);
    ui.wait_for(cx, "lfs:a.bin").await;
    ui.act(cx, |window, _| {
        assert_eq!(window.find("lfs:a.bin").label(), Some("Missing"));
    });
}

#[gpui_kit::test]
async fn folders_are_chosen_and_brought_back(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("docs/a", "a", "one");
    repo.commit("app/b", "b", "two");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/main").await;
    ui.perform(cx, &registry::SPARSE);
    ui.wait_for(cx, "sheet-check:docs").await;
    ui.click(cx, "sheet-check:docs");
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| !repo.path().join("app").exists()).await;
    assert!(repo.path().join("docs/a").exists());
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        !state.read(cx).is_busy()
    })
    .await;
    ui.perform(cx, &registry::SPARSE_OFF);
    ui.wait(cx, |_, _| repo.path().join("app/b").exists()).await;
}

#[gpui_kit::test]
async fn a_folder_with_ignored_files_is_not_taken_away_silently(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit(".gitignore", ".env\n", "rules");
    repo.commit("docs/a", "a", "one");
    repo.commit("app/b", "b", "two");
    repo.write("app/.env", "secret");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/main").await;
    ui.perform(cx, &registry::SPARSE);
    ui.wait_for(cx, "sheet-check:docs").await;
    ui.click(cx, "sheet-check:docs");
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "error-details").await;
    assert_eq!(repo.read("app/.env"), "secret");
    assert!(repo.path().join("app/b").exists());
}

#[gpui_kit::test]
async fn maintenance_packs_and_keeps_undo(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.repo.stage(&[]).unwrap();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "staged:one.txt").await;
    ui.perform(cx, &registry::MAINTENANCE);
    ui.wait_for(cx, "sheet").await;
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| repo.repo.object_store().unwrap().packs > 0)
        .await;
    let state = ui.state(cx);
    ui.wait(cx, |_, cx| !state.read(cx).is_busy()).await;
    ui.click(cx, "undo");
    ui.wait_for(cx, "unstaged:one.txt").await;
}

#[gpui_kit::test]
async fn one_hunk_is_stashed(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let lines = |first: &str, last: &str| format!("{first}\n{}{last}\n", "same\n".repeat(20));
    repo.commit("file.txt", &lines("a", "z"), "Base");
    repo.write("file.txt", lines("A", "Z"));
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "unstaged:file.txt").await;
    ui.click(cx, "unstaged:file.txt");
    ui.wait(cx, |window, _| {
        window.try_find(("hunk-actions", 1usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("hunk-actions", 1usize), cx));
    ui.press(cx, "down");
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait(cx, |_, _| repo.read("file.txt") == lines("A", "z")).await;
    assert_eq!(repo.repo.stashes().unwrap().len(), 1);
}

#[gpui_kit::test]
async fn cloning_offers_details_in_professional_mode_only(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| settings.simple = true).await;
    ui.wait_for(cx, "home-clone").await;
    ui.click(cx, "home-clone");
    ui.wait_for(cx, "sheet").await;
    let has_depth = |window: &mut Window| window.try_find(("sheet-text", 3usize)).is_some();
    assert!(!ui.act(cx, |window, _| has_depth(window)));
    ui.click(cx, "sheet-cancel");
    ui.wait_gone(cx, "sheet").await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.simple = false)
    });
    ui.click(cx, "home-clone");
    ui.wait_for(cx, "sheet").await;
    assert!(ui.act(cx, |window, _| has_depth(window)));
    // Refused before a folder is asked for
    ui.enter(cx, 1, "https://example.com/x.git");
    ui.enter(cx, 3, "many");
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet").await;
}
