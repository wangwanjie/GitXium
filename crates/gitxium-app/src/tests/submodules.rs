//! Adding, changing and removing submodules, what their changes show, and the reminder about missing ones.

use gitxium_core::submodule::SubmoduleState;

use super::*;
use crate::actions::registry;

/// A library with two commits.
fn library() -> (TestRepo, [String; 2]) {
    let library = TestRepo::new();
    let first = library.commit("lib.txt", "1", "first");
    let second = library.commit("lib.txt", "2", "second");
    (library, [first, second])
}

fn address(repo: &TestRepo) -> String {
    repo.path().to_string_lossy().into_owned()
}

/// A repository that has the library committed in `libs/lib`.
fn project() -> (TestRepo, TestRepo, [String; 2]) {
    let (library, commits) = library();
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let allow = ["-c", "protocol.file.allow=always"];
    let add = ["submodule", "add", "-q", &address(&library), "libs/lib"];
    repo.git(&[&allow[..], &add].concat());
    repo.git(&["commit", "-qm", "add library"]);
    (repo, library, commits)
}

const ROW: &str = "submodule:libs/lib";

impl Ui {
    async fn wait_named(&self, cx: &mut TestAppContext, name: &'static str, part: &str) {
        self.wait(cx, |window, _| {
            let found = window
                .try_find(name)
                .and_then(|found| found.label().map(str::to_owned));
            found.is_some_and(|label| label.contains(part))
        })
        .await;
    }

    async fn wait_state(&self, cx: &mut TestAppContext, ready: impl Fn(&SubmoduleState) -> bool) {
        self.wait(cx, |_, cx| {
            let state = self.shell.read(cx).workspace().unwrap().read(cx).state.clone();
            let modules = state.read(cx).submodules.value.clone();
            modules.is_some_and(|all| all.first().is_some_and(|module| ready(&module.state)))
        })
        .await;
    }
}

#[gpui_kit::test]
async fn one_is_added_after_a_look_at_its_remote_and_taken_back(cx: &mut TestAppContext) {
    let (library, _) = library();
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let ui = Ui::repo(cx, &repo, false).await;
    // The section is there without any, and offers to add one
    ui.wait_for(cx, "section:Submodules").await;
    ui.click_in(cx, "section:Submodules", "add");
    ui.wait_for(cx, "sheet").await;
    let label = |cx: &mut TestAppContext| ui.label_of(cx, "sheet-verdict");
    assert_eq!(label(cx), "");
    ui.enter(cx, 1, "https://me:secret@host/lib.git");
    assert!(label(cx).contains("password"));
    ui.enter(cx, 1, &address(&library));
    ui.enter(cx, 2, "../outside");
    assert!(label(cx).contains("inside the repository"));
    ui.click(cx, "sheet-submit");
    assert!(ui.shows(cx, "sheet"), "nothing is sent while something is wrong");
    ui.enter(cx, 2, "libs/lib");
    assert_eq!(label(cx), "Goes into libs/lib");
    // A branch that does not exist brings the form back as it was
    ui.enter(cx, 3, "missing");
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet").await;
    ui.wait_for(cx, "sheet-verdict").await;
    assert_eq!(label(cx), "Goes into libs/lib");
    ui.enter(cx, 3, "main");
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet-verdict").await;
    ui.wait_for(cx, "sheet").await;
    assert!(!repo.path().join("libs").exists());
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, ROW).await;
    assert_eq!(repo.read("libs/lib/lib.txt"), "2");
    assert!(repo.read(".gitmodules").contains("branch = main"));
    ui.settle(cx).await;
    ui.perform(cx, &registry::UNDO);
    ui.wait_gone(cx, ROW).await;
    ui.wait(cx, |_, _| !repo.path().join("libs").exists()).await;
}

#[gpui_kit::test]
async fn one_is_changed_taken_down_and_removed(cx: &mut TestAppContext) {
    let (repo, _library, _) = project();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, ROW).await;
    ui.open_menu(cx, ROW);
    ui.choose(cx, "Edit URL or branch…");
    ui.wait_for(cx, "sheet").await;
    ui.enter(cx, 2, "next");
    ui.click(cx, "sheet-submit");
    ui.wait(cx, |_, _| repo.read(".gitmodules").contains("branch = next"))
        .await;
    repo.git(&["commit", "-qm", "follow next"]);
    // While it fades out there would be two of them
    ui.wait_gone(cx, "sheet").await;
    ui.settle(cx).await;

    ui.open_menu(cx, ROW);
    ui.choose(cx, "Deinitialize…");
    ui.wait_for(cx, "sheet").await;
    ui.click(cx, "sheet-submit");
    // It counts as missing now, so the reminder offers to get it again
    ui.wait_for(cx, "submodules-missing").await;
    ui.wait_gone(cx, "sheet").await;
    assert!(!repo.path().join("libs/lib/lib.txt").exists());
    ui.settle(cx).await;
    ui.open_menu(cx, ROW);
    assert!(!ui.menu_entry(cx, "Open in new tab").1);
    ui.choose(cx, "Initialize and download");
    ui.wait_gone(cx, "submodules-missing").await;
    assert_eq!(repo.read("libs/lib/lib.txt"), "2");
    ui.settle(cx).await;

    // Work that no commit has needs a tick of its own
    repo.write("libs/lib/lib.txt", "mine");
    ui.open_menu(cx, ROW);
    ui.choose(cx, "Remove submodule…");
    ui.wait_for(cx, "sheet-check:Discard 1 uncommitted files").await;
    ui.click(cx, "sheet-submit");
    assert!(ui.shows(cx, "sheet"));
    ui.click(cx, "sheet-check:Discard 1 uncommitted files");
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, ROW).await;
    assert!(!repo.path().join("libs").exists());
    ui.wait_for(cx, "section:Submodules").await;
}

#[gpui_kit::test]
async fn missing_ones_are_offered_after_opening(cx: &mut TestAppContext) {
    let (repo, _library, _) = project();
    repo.git(&["submodule", "deinit", "-q", "-f", "libs/lib"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "submodules-missing").await;
    ui.click(cx, "submodules-init");
    ui.wait_gone(cx, "submodules-missing").await;
    assert_eq!(repo.read("libs/lib/lib.txt"), "2");

    repo.git(&["submodule", "deinit", "-q", "-f", "libs/lib"]);
    ui.settle(cx).await;
    ui.perform(cx, &registry::REFRESH);
    ui.wait_for(cx, "submodules-missing").await;
    ui.click(cx, "submodules-quiet");
    ui.wait_gone(cx, "submodules-missing").await;
    let silent = ui.act(cx, |_, cx| settings(cx).silent_submodules.len());
    assert_eq!(silent, 1);
}

#[gpui_kit::test]
async fn a_changed_pointer_shows_its_commits(cx: &mut TestAppContext) {
    let (repo, _library, [first, second]) = project();
    repo.git(&["-C", "libs/lib", "checkout", "-q", &first]);
    repo.write("libs/lib/new.txt", "new");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, ROW).await;
    let row = ui.label_of(cx, ROW);
    assert!(
        row.contains("Differs from record") && row.contains("Changed"),
        "{row}"
    );
    ui.wait_for(cx, "submodule-change").await;
    let ends = format!("{} → {}", &second[..8], &first[..8]);
    ui.wait_named(cx, "submodule-ends", &ends).await;
    ui.wait_named(cx, "submodule-removed", "second").await;

    // Another commit is checked out in there
    repo.git(&["-C", "libs/lib", "checkout", "-q", &second]);
    ui.wait_gone(cx, "submodule-removed").await;

    // In the history as well, from where it opens
    ui.press(cx, primary!("2"));
    ui.wait_subject(cx, &repo, "add library").await;
    let head = repo.git(&["rev-parse", "HEAD"]);
    ui.click(cx, &head);
    ui.wait(cx, |window, _| {
        window.try_find(("commit-file-row", 1usize)).is_some()
    })
    .await;
    ui.act(cx, |window, cx| window.click(("commit-file-row", 1usize), cx));
    ui.wait_named(cx, "submodule-added", "first").await;
    ui.click(cx, "submodule-open");
    let inside = repo.path().join("libs/lib").canonicalize().unwrap();
    ui.wait(cx, |_, cx| {
        let workspace = ui.shell.read(cx).workspace();
        workspace.is_some_and(|workspace| {
            let path = workspace.read(cx).state.read(cx).path();
            path.canonicalize().unwrap() == inside
        })
    })
    .await;
}

#[gpui_kit::test]
async fn the_latest_commit_is_one_command_away(cx: &mut TestAppContext) {
    let (repo, library, _) = project();
    library.commit("lib.txt", "3", "third");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, ROW).await;
    ui.open_menu(cx, "section:Submodules");
    ui.choose(cx, "Check remotes for updates");
    ui.wait(cx, |window, _| {
        window
            .within(ROW)
            .try_find("gap")
            .and_then(|gap| gap.label().map(str::to_owned))
            .as_deref()
            == Some("↓1")
    })
    .await;
    assert_eq!(repo.read("libs/lib/lib.txt"), "2");
    ui.settle(cx).await;
    ui.open_menu(cx, ROW);
    ui.choose(cx, "Update to latest from remote");
    ui.wait_state(cx, |state| *state == SubmoduleState::Moved).await;
    assert_eq!(repo.read("libs/lib/lib.txt"), "3");
}

#[gpui_kit::test]
async fn worktrees_come_before_branches(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/main").await;
    let top = |cx: &mut TestAppContext, name: &str| {
        let name = id(name.to_owned());
        ui.act(cx, |window, _| window.find(name).bounds().origin.y)
    };
    let order = [
        "Worktrees",
        "Branches",
        "Remotes",
        "Tags",
        "Stashes",
        "Submodules",
    ];
    let places: Vec<_> = order.map(|name| top(cx, &format!("section:{name}"))).into();
    assert!(places.is_sorted(), "{places:?}");
    let own = format!("worktree:{}", repo.repo.worktrees().unwrap()[0].path.display());
    assert!(
        !ui.shows(cx, &own),
        "alone it says nothing that the branch does not"
    );
    ui.click(cx, "section:Worktrees");
    ui.wait_for(cx, &own).await;
    ui.click(cx, "section:Worktrees");
    ui.wait_gone(cx, &own).await;

    // With another one both are listed, and the keyboard walks through them in the new order
    let other = repo.sibling("other");
    repo.git(&["worktree", "add", "-q", "-b", "topic", &other.to_string_lossy()]);
    ui.wait_for(cx, &own).await;
    ui.click(cx, "section:Worktrees");
    ui.wait_gone(cx, &own).await;
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait_gone(cx, "refs/heads/main").await;
}
