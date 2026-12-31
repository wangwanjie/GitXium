//! Finding the current branch among many, and what menus offer for a branch.

use super::*;
use crate::actions::registry;

const DEEP: &str = "feature/me/202611/update";

/// Far more branches than fit on the screen, with the current one deep inside of folders at the end.
fn crowded() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    for month in 1..=9 {
        for name in ["one", "two", "three", "four", "five", "six"] {
            repo.git(&["branch", &format!("feature/me/20260{month}/{name}")]);
        }
    }
    repo.git(&["branch", "feature/me/202611/other"]);
    repo.git(&["checkout", "-q", "-b", DEEP]);
    repo
}

/// `side` is one commit behind its upstream, `ahead` one before it, and `main` is checked out.
fn tracking() -> TestRepo {
    let repo = TestRepo::new();
    let old = repo.commit("a", "1\n", "one");
    repo.add_origin();
    repo.git(&["checkout", "-q", "-b", "side"]);
    repo.commit("a", "2\n", "two");
    repo.git(&["branch", "ahead", "main"]);
    repo.git(&["push", "-q", "-u", "origin", "side", "ahead"]);
    repo.git(&["checkout", "-q", "ahead"]);
    repo.commit("b", "b\n", "Not sent");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["update-ref", "refs/heads/side", &old]);
    repo.git(&["branch", "lonely"]);
    repo
}

impl Ui {
    /// Whether a row is on screen, not only laid out next to it.
    fn is_in_list(&self, cx: &mut TestAppContext, row: &str) -> bool {
        let row = id(row.to_owned());
        self.act(cx, |window, _| {
            let list = window.find("sidebar").bounds();
            window
                .try_find(row)
                .is_some_and(|row| list.contains(&row.bounds().center()))
        })
    }

    pub(super) fn label_of(&self, cx: &mut TestAppContext, row: &str) -> String {
        let row = id(row.to_owned());
        self.act(cx, |window, _| {
            window.find(row).label().unwrap_or_default().to_owned()
        })
    }
}

#[gpui_kit::test]
async fn the_current_branch_is_found_whatever_hides_it(cx: &mut TestAppContext) {
    let repo = crowded();
    let ui = Ui::repo(cx, &repo, false).await;
    let row = format!("refs/heads/{DEEP}");
    ui.wait_for(cx, "refs/heads/feature/me/202601/one").await;
    // Far below, but named above the list all the time
    assert!(!ui.is_in_list(cx, &row));
    assert_eq!(
        ui.label_of(cx, "current-branch"),
        "feature/me/202611/update, current"
    );
    ui.click(cx, "current-branch");
    ui.wait_for(cx, &row).await;
    ui.settle(cx).await;
    assert!(ui.is_in_list(cx, &row));
    assert!(ui.is_focused(cx, "sidebar"));
    // Said in words, for those who do not see the mark
    assert!(ui.label_of(cx, &row).ends_with(", current"));

    // Folded away, in a closed section and not matching the search
    ui.click(cx, "sidebar-fold");
    ui.wait_gone(cx, &row).await;
    let folder = "folder:heads:feature/";
    ui.wait_for(cx, folder).await;
    assert!(ui.label_of(cx, folder).ends_with("contains the current branch"));
    ui.click(cx, "section:Branches");
    ui.wait_gone(cx, folder).await;
    ui.click(cx, "sidebar-filter");
    ui.act(cx, |window, cx| window.input("nothing like it", cx));
    ui.wait_gone(cx, "section:Branches").await;
    ui.perform(cx, &registry::LOCATE_BRANCH);
    ui.wait_for(cx, &row).await;
    ui.settle(cx).await;
    assert!(ui.is_in_list(cx, &row));
    // Only the way to it has opened
    assert!(ui.is_in_list(cx, "folder:heads:feature/me/202609/"));
    assert!(!ui.is_in_list(cx, "refs/heads/feature/me/202609/six"));
    // The keyboard goes on from there
    ui.press(cx, "shift-f10");
    ui.wait_for(cx, "popup-menu").await;
    ui.menu_entry(cx, "Merge a branch into the current one");
}

#[gpui_kit::test]
async fn all_folders_close_and_open_at_once(cx: &mut TestAppContext) {
    let repo = crowded();
    let ui = Ui::repo(cx, &repo, false).await;
    let branch = "refs/heads/feature/me/202601/one";
    ui.wait_for(cx, branch).await;
    let is_disabled = |cx: &mut TestAppContext, name: &'static str| {
        ui.act(cx, |window, _| window.find(name).disabled() == Some(true))
    };
    assert!(is_disabled(cx, "sidebar-unfold") && !is_disabled(cx, "sidebar-fold"));
    ui.click(cx, "sidebar-fold");
    ui.wait_gone(cx, branch).await;
    assert!(is_disabled(cx, "sidebar-fold") && !is_disabled(cx, "sidebar-unfold"));
    // One of them can still be opened, and that is something to fold again
    ui.click(cx, "folder:heads:feature/");
    ui.wait_for(cx, "folder:heads:feature/me/").await;
    assert!(!is_disabled(cx, "sidebar-fold"));
    ui.click(cx, "sidebar-unfold");
    ui.wait_for(cx, branch).await;
    // Going to the current branch leaves the other folders as they are
    ui.click(cx, "current-branch");
    ui.wait_for(cx, &format!("refs/heads/{DEEP}")).await;
    ui.settle(cx).await;
    assert!(is_disabled(cx, "sidebar-unfold"));
    // Goes to the first row on every system, the arrow with Cmd only does on macOS
    ui.press(cx, "home");
    ui.wait_for(cx, branch).await;
    ui.open_menu(cx, "section:Branches");
    ui.choose(cx, "Collapse all");
    ui.wait_gone(cx, branch).await;
}

#[gpui_kit::test]
async fn without_folders_there_are_no_buttons_for_them(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "one");
    repo.git(&["branch", "topic"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/topic").await;
    let has_buttons = |cx: &mut TestAppContext| {
        ui.act(cx, |window, _| {
            window.try_find("sidebar-fold").is_some() || window.try_find("sidebar-unfold").is_some()
        })
    };
    assert!(!has_buttons(cx));
    // A single branch is enough, and every folder around it has a line
    repo.git(&["branch", "feature/me/201612/develop"]);
    ui.perform(cx, &registry::REFRESH);
    ui.wait_for(cx, "sidebar-fold").await;
    ui.wait_for(cx, "folder:heads:feature/me/201612/").await;
    assert!(ui.is_in_list(cx, "folder:heads:feature/"));
    assert!(ui.is_in_list(cx, "folder:heads:feature/me/"));
    ui.click(cx, "folder:heads:feature/me/");
    ui.wait_gone(cx, "refs/heads/feature/me/201612/develop").await;
}

#[gpui_kit::test]
async fn without_a_branch_there_is_none_to_find(cx: &mut TestAppContext) {
    let repo = crowded();
    repo.git(&["checkout", "-q", "--detach"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/feature/me/202601/one").await;
    ui.wait(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        state.read(cx).status().is_some()
    })
    .await;
    assert!(ui.act(cx, |window, _| window.try_find("current-branch").is_none()));
    assert!(!ui.enabled(cx, &registry::LOCATE_BRANCH));
}

#[gpui_kit::test]
async fn the_menu_of_a_branch_pulls_pushes_fetches_and_merges(cx: &mut TestAppContext) {
    let repo = tracking();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/side").await;
    ui.settle(cx).await;

    ui.open_menu(cx, "refs/heads/main");
    for entry in ["Pull", "Pull and rebase", "Push", "Fetch main"] {
        ui.menu_entry(cx, entry);
    }
    ui.press(cx, "escape");
    ui.wait_gone(cx, "popup-menu").await;

    // Another branch is pulled without switching to it
    ui.open_menu(cx, "refs/heads/side");
    for entry in ["Fetch side", "Push side", "Merge side into main"] {
        assert!(ui.menu_entry(cx, entry).1, "{entry}");
    }
    ui.choose(cx, "Pull side");
    ui.wait(cx, |_, _| {
        repo.git(&["rev-parse", "side"]) == repo.git(&["rev-parse", "origin/side"])
    })
    .await;
    assert_eq!(repo.git(&["branch", "--show-current"]), "main");
    ui.wait_for(cx, "sheet-submit").await;
    ui.wait_visible(cx, "sheet-submit").await;
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet-submit").await;
    ui.settle(cx).await;

    // Nothing to pull from: the reason is told
    ui.open_menu(cx, "refs/heads/lonely");
    let (label, enabled) = ui.menu_entry(cx, "Pull lonely");
    assert!(!enabled && label.contains("No remote branch"), "{label}");
    assert!(ui.menu_entry(cx, "Push lonely").1);
    ui.press(cx, "escape");
    ui.wait_gone(cx, "popup-menu").await;

    // Pushing asks first, and with several remotes the branch goes to the one it tracks
    repo.git(&["remote", "add", "another", "/nowhere"]);
    ui.perform(cx, &registry::REFRESH);
    ui.wait_for(cx, "remote:another").await;
    ui.settle(cx).await;
    ui.open_menu(cx, "refs/heads/ahead");
    ui.choose(cx, "Push ahead");
    ui.wait_visible(cx, "ok").await;
    let there = || repo.git(&["ls-remote", "origin", "refs/heads/ahead"]);
    let new = repo.git(&["rev-parse", "ahead"]);
    assert!(!there().starts_with(&new));
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| there().starts_with(&new)).await;
}

#[gpui_kit::test]
async fn the_branch_menu_acts_on_what_the_sidebar_has_selected(cx: &mut TestAppContext) {
    let repo = tracking();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/side").await;
    ui.settle(cx).await;
    assert!(ui.enabled(cx, &registry::PUSH) && ui.enabled(cx, &registry::FETCH));
    assert!(!ui.enabled(cx, &registry::REFS_PULL));

    ui.click(cx, "refs/heads/side");
    ui.settle(cx).await;
    // Still to be seen after the keyboard has moved to the history
    assert_eq!(
        ui.selected(cx, &["refs/heads/side", "refs/heads/main"]),
        ["refs/heads/side"]
    );
    let pull = ui.state_of(cx, &registry::REFS_PULL);
    assert_eq!(pull, ("Pull side".to_owned(), true));
    let merge = ui.state_of(cx, &registry::REFS_INTEGRATE);
    assert_eq!(merge, ("Merge side into main…".to_owned(), true));
    // Commands that ask for a branch do not take the one that happens to be selected
    assert!(ui.state_of(cx, &registry::SWITCH).0.ends_with('…'));

    let more = ui.act(cx, |_, cx| gpui_kit::Modifiers::secondary_key(cx));
    ui.click_with(cx, "refs/heads/ahead", more);
    let (label, enabled) = ui.state_of(cx, &registry::REFS_INTEGRATE);
    assert!(!enabled && label.contains("just one"), "{label}");
    assert_eq!(ui.state_of(cx, &registry::REFS_FETCH).0, "Fetch selected");
}

#[gpui_kit::test]
async fn a_bare_repository_says_why_it_cannot_switch(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let first = repo.commit("a", "1", "First");
    repo.git(&["branch", "side"]);
    // What a server stores, copied to this computer
    let path = repo.sibling("copy.git");
    repo.git(&["clone", "-q", "--bare", ".", &path.to_string_lossy()]);
    let ui = Ui::open(cx, vec![path.clone()], |settings| settings.simple = false).await;
    ui.wait_for(cx, "refs/heads/side").await;
    ui.settle(cx).await;
    ui.open_menu(cx, "refs/heads/side");
    let (label, enabled) = ui.menu_entry(cx, "Switch");
    assert!(!enabled && label.contains("bare repository"), "{label}");
    ui.press(cx, "escape");

    // Creating one needs no files, and the dialog does not offer to switch to it
    ui.act(cx, |window, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        crate::commands::create_branch(&state, None, window, cx);
    });
    ui.act(cx, |window, cx| window.input("new", cx));
    ui.press(cx, "enter");
    ui.wait(cx, |_, _| {
        let found = gitxium_core::runner::Git::at(&path)
            .args(["rev-parse", "--verify", "-q", "refs/heads/new"])
            .output();
        found.is_ok_and(|output| output.line() == first)
    })
    .await;
}
