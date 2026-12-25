//! Arranging, adding and updating repositories on the home page.

use gitxium_core::runner::Git;
use gpui_kit::ElementId;

use super::*;
use crate::{actions::registry, commands, library::Library, settings::RecentRepo, views::home::Home};

fn row(section: &str, repo: &TestRepo) -> String {
    format!("{section}:{}", repo.path().display())
}

fn arranged(settings: &mut Settings, group: &str, repos: &[&TestRepo]) {
    let library = &mut settings.desktop.library;
    library.add_group(group);
    for repo in repos {
        library.place(&[repo.path().to_owned()], Some(group), None);
        settings.recent.push(RecentRepo {
            path: repo.path().to_owned(),
            ..RecentRepo::default()
        });
    }
}

fn committed() -> TestRepo {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "First");
    repo
}

/// One commit behind its remote.
fn behind() -> TestRepo {
    let repo = committed();
    repo.add_origin();
    repo.commit("a.txt", "2\n", "Second");
    repo.git(&["push", "-q"]);
    repo.git(&["reset", "-q", "--hard", "HEAD~"]);
    repo
}

impl Ui {
    fn home(&self, cx: &mut TestAppContext) -> Entity<Home> {
        cx.update(|cx| self.shell.read(cx).home())
    }

    fn library(&self, cx: &mut TestAppContext) -> Library {
        cx.update(|cx| settings(cx).desktop.library.clone())
    }

    fn group(&self, cx: &mut TestAppContext, name: &str) -> Vec<PathBuf> {
        let library = self.library(cx);
        library
            .of_group(Some(name))
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn second_line(&self, cx: &mut TestAppContext, row: &str) -> String {
        let row = id(row.to_owned());
        self.act(cx, |window, _| {
            window
                .within(row)
                .find("second-line")
                .label()
                .unwrap_or_default()
                .to_string()
        })
    }
}

#[gpui_kit::test]
async fn repositories_are_dragged_between_groups(cx: &mut TestAppContext) {
    let (a, b, c) = (committed(), committed(), committed());
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &[&a, &b]);
        arranged(settings, "Home", &[&c]);
    })
    .await;
    let row_of = |group: &str, repo: &TestRepo| row(&format!("group:{group}"), repo);
    ui.wait_for(cx, &row_of("Home", &c)).await;
    let (from, to) = (id(row_of("Home", &c)), id(row_of("Work", &b)));
    ui.act(cx, |window, cx| window.drag_to(from, to, cx));
    let path = |repo: &TestRepo| repo.path().to_owned();
    assert_eq!(ui.group(cx, "Work"), [path(&a), path(&c), path(&b)]);
    assert!(ui.group(cx, "Home").is_empty());
    // An empty group is still there to drop something on
    let from = id(row_of("Work", &a));
    ui.act(cx, |window, cx| window.drag_to(from, "head:group:Home", cx));
    assert_eq!(ui.group(cx, "Home"), [path(&a)]);
    ui.act(cx, |window, cx| {
        window.drag_to("head:group:Home", "head:group:Work", cx);
    });
    assert_eq!(ui.library(cx).groups[0].name, "Home");

    // Closed groups hide their repositories, unless they are searched for
    ui.click(cx, "head:group:Work");
    ui.wait_gone(cx, &row_of("Work", &b)).await;
    ui.click(cx, "home-filter");
    ui.act(cx, |window, cx| window.input("work", cx));
    ui.wait_for(cx, &row_of("Work", &b)).await;
    ui.wait_gone(cx, &row_of("Home", &a)).await;
}

#[gpui_kit::test]
async fn names_notes_and_favorites_are_shown_and_kept(cx: &mut TestAppContext) {
    let repo = committed();
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.recent.push(RecentRepo {
            path: repo.path().to_owned(),
            ..RecentRepo::default()
        });
    })
    .await;
    let recent = ElementId::from(("recent", 0usize));
    ui.wait(cx, |window, _| window.try_find(("recent", 0usize)).is_some())
        .await;
    ui.act(cx, |window, cx| window.within(recent).click("favorite", cx));
    let favorite = row("favorite", &repo);
    ui.wait_for(cx, &favorite).await;
    ui.act(cx, |window, cx| {
        commands::describe_project(repo.path().to_owned(), window, cx);
    });
    ui.wait_for(cx, "prompt-submit").await;
    ui.act(cx, |window, cx| window.input("Payments", cx));
    ui.act(cx, |window, cx| window.click(("prompt-field", 1usize), cx));
    ui.act(cx, |window, cx| window.input("Ask Ann first", cx));
    ui.click(cx, "prompt-submit");
    ui.wait_gone(cx, "dialog").await;
    let name = id(favorite.clone());
    let label = ui.act(cx, |window, _| window.find(name).label().unwrap().to_string());
    assert_eq!(label, "Payments");
    assert_eq!(ui.second_line(cx, &favorite), "Ask Ann first");
    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        saved.desktop.library.alias(repo.path()) == Some("Payments")
    })
    .await;
}

#[gpui_kit::test]
async fn updating_a_group_only_moves_forward_and_explains_the_rest(cx: &mut TestAppContext) {
    let (clean, diverged, local) = (behind(), behind(), committed());
    diverged.commit("mine.txt", "mine\n", "Mine");
    let before = diverged.git(&["rev-parse", "HEAD"]);
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &[&clean, &diverged, &local]);
    })
    .await;
    ui.wait_for(cx, "head:group:Work").await;
    ui.click_in(cx, "head:group:Work", "update-group");
    let home = ui.home(cx);
    ui.wait(cx, |_, cx| home.read(cx).at_stake().is_empty()).await;
    assert_eq!(clean.read("a.txt"), "2\n");
    assert_eq!(diverged.git(&["rev-parse", "HEAD"]), before);
    let text = |cx: &mut TestAppContext, repo| ui.second_line(cx, &row("group:Work", repo));
    assert!(text(cx, &clean).contains("Updated by 1"));
    assert!(text(cx, &diverged).starts_with("Skipped: both sides"));
    assert!(text(cx, &local).starts_with("Skipped: the branch does not track"));
}

#[gpui_kit::test]
async fn a_folder_full_of_repositories_is_added_at_once(cx: &mut TestAppContext) {
    let folder = tempfile::tempdir().unwrap();
    let projects = folder.path().canonicalize().unwrap().join("projects");
    for name in ["one", "two", "deep/three"] {
        let path = projects.join(name);
        std::fs::create_dir_all(&path).unwrap();
        Git::at(&path).writes().args(["init", "-q"]).run().unwrap();
    }
    let ui = Ui::open(cx, Vec::new(), |settings| {
        let library = &mut settings.desktop.library;
        library.add_group("Old");
        library.place(&[projects.join("two")], Some("Old"), None);
    })
    .await;
    let home = ui.home(cx);
    let scanned = projects.clone();
    ui.act(cx, |window, cx| {
        home.update(cx, |home, cx| home.scan_below(scanned, window, cx));
    });
    ui.wait_for(cx, "scan-results").await;
    ui.act(cx, |window, cx| window.click(("scan-found", 0usize), cx));
    ui.click(cx, "scan-add");
    ui.wait_gone(cx, "dialog").await;
    // Named after the folder; what was arranged stays where it is
    assert_eq!(ui.group(cx, "projects"), [projects.join("one")]);
    assert_eq!(ui.group(cx, "Old"), [projects.join("two")]);
}

#[gpui_kit::test]
async fn states_are_asked_for_a_few_at_a_time(cx: &mut TestAppContext) {
    let repos: Vec<TestRepo> = (0..8).map(|_| committed()).collect();
    repos[7].write("new.txt", "new");
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &repos.iter().collect::<Vec<_>>());
    })
    .await;
    let overviews = cx.update(crate::overview::shared);
    let gone = repos[0].path().join("gone");
    let missing = gone.clone();
    cx.update(|cx| {
        overviews.update(cx, |overviews, cx| overviews.ask_again(missing, cx));
    });
    ui.wait(cx, |_, cx| {
        let overviews = overviews.read(cx);
        let all = repos.iter().all(|repo| overviews.of(repo.path()).is_some());
        all && overviews.of(&gone).is_some()
    })
    .await;
    cx.update(|cx| {
        let overviews = overviews.read(cx);
        assert_eq!(overviews.of(repos[7].path()).unwrap().unwrap().changes, 1);
        assert_eq!(overviews.of(repos[6].path()).unwrap().unwrap().changes, 0);
        // The outer folder is a repository, but this one does not exist
        assert!(overviews.of(&gone).unwrap().is_none());
        assert!(overviews.most_at_once <= 3, "{}", overviews.most_at_once);
    });
}

/// Four repositories: two in "Work", two in "Home"; the first is a favorite as well, so it is on the page twice.
async fn four(cx: &mut TestAppContext) -> (Ui, [TestRepo; 4], [String; 5]) {
    let repos = [committed(), committed(), committed(), committed()];
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &[&repos[0], &repos[1]]);
        arranged(settings, "Home", &[&repos[2], &repos[3]]);
        let library = &mut settings.desktop.library;
        library.set_favorites(&[repos[0].path().to_owned()], true);
    })
    .await;
    let rows = [
        row("favorite", &repos[0]),
        row("group:Work", &repos[0]),
        row("group:Work", &repos[1]),
        row("group:Home", &repos[2]),
        row("group:Home", &repos[3]),
    ];
    ui.wait_for(cx, &rows[4]).await;
    (ui, repos, rows)
}

impl Ui {
    /// The numbers of the selected rows.
    fn marked(&self, cx: &mut TestAppContext, rows: &[String; 5]) -> Vec<usize> {
        let names: Vec<&str> = rows.iter().map(String::as_str).collect();
        let selected = self.selected(cx, &names);
        (0..rows.len())
            .filter(|ix| selected.contains(&rows[*ix]))
            .collect()
    }
}

#[gpui_kit::test]
async fn one_click_selects_and_two_open(cx: &mut TestAppContext) {
    let (ui, repos, rows) = four(cx).await;
    let tabs = |cx: &mut TestAppContext| ui.act(cx, |_, cx| ui.shell.read(cx).tab_paths());
    ui.click(cx, &rows[2]);
    cx.run_until_parked();
    assert_eq!(ui.marked(cx, &rows), [2]);
    assert!(tabs(cx).is_empty());
    ui.act(cx, |window, cx| window.double_click(id(rows[2].clone()), cx));
    ui.wait_for(cx, "workspace").await;
    assert_eq!(tabs(cx), [repos[1].path()]);

    // Enter opens everything that is selected
    ui.click(cx, "new-tab");
    ui.wait_for(cx, &rows[4]).await;
    ui.click(cx, &rows[3]);
    ui.press(cx, "shift-down");
    ui.press(cx, "enter");
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 3)
        .await;
}

#[gpui_kit::test]
async fn repositories_are_selected_by_mouse_and_keyboard(cx: &mut TestAppContext) {
    let (ui, _repos, rows) = four(cx).await;
    let shift = gpui_kit::Modifiers::shift();
    // Both rows of a favorite are the same repository
    ui.click(cx, &rows[1]);
    assert_eq!(ui.marked(cx, &rows), [0, 1]);
    ui.click_with(cx, &rows[2], shift);
    assert_eq!(ui.marked(cx, &rows), [0, 1, 2]);
    let secondary = ui.act(cx, |_, cx| gpui_kit::Modifiers::secondary_key(cx));
    ui.click_with(cx, &rows[4], secondary);
    ui.click_with(cx, &rows[0], secondary);
    assert_eq!(ui.marked(cx, &rows), [2, 4]);
    ui.press(cx, "escape");
    assert!(ui.marked(cx, &rows).is_empty());

    ui.click(cx, &rows[2]);
    ui.press(cx, "down");
    assert_eq!(ui.marked(cx, &rows), [3]);
    ui.press(cx, "shift-up");
    ui.press(cx, "shift-up");
    assert_eq!(ui.marked(cx, &rows), [0, 1, 2, 3]);
    ui.press(cx, "shift-down");
    assert_eq!(ui.marked(cx, &rows), [2, 3]);
    // Beside the column with the rows
    ui.act(cx, |window, cx| {
        window.click_at("home", gpui_kit::point(px(4.), px(400.)), cx);
    });
    assert!(ui.marked(cx, &rows).is_empty());
}

#[gpui_kit::test]
async fn only_what_is_shown_is_selected(cx: &mut TestAppContext) {
    let (ui, _repos, rows) = four(cx).await;
    ui.click(cx, &rows[2]);
    ui.press(cx, primary!("shift-i"));
    assert_eq!(ui.marked(cx, &rows), [0, 1, 3, 4]);
    ui.press(cx, primary!("a"));
    assert_eq!(ui.marked(cx, &rows), [0, 1, 2, 3, 4]);
    // Closing a group takes its repositories out
    ui.click(cx, "head:group:Home");
    ui.wait_gone(cx, &rows[4]).await;
    ui.click(cx, "head:group:Home");
    ui.wait_for(cx, &rows[4]).await;
    assert_eq!(ui.marked(cx, &rows), [0, 1, 2]);

    // The same keys belong to the text while the filter is typed
    ui.click(cx, "home-filter");
    ui.act(cx, |window, cx| window.input("home", cx));
    ui.wait_gone(cx, &rows[2]).await;
    assert!(ui.marked(cx, &rows).is_empty());
    ui.press(cx, primary!("a"));
    ui.press(cx, primary!("shift-i"));
    assert!(ui.marked(cx, &rows).is_empty());
    ui.press(cx, "down");
    assert_eq!(ui.marked(cx, &rows), [3]);
    ui.press(cx, primary!("a"));
    ui.click(cx, "home-filter");
    ui.press(cx, primary!("a"));
    ui.press(cx, "backspace");
    ui.wait_for(cx, &rows[2]).await;
    assert_eq!(ui.marked(cx, &rows), [3, 4]);
}

#[gpui_kit::test]
async fn the_menu_acts_on_the_whole_selection(cx: &mut TestAppContext) {
    let (ui, repos, rows) = four(cx).await;
    let path = |ix: usize| repos[ix].path().to_owned();
    ui.click(cx, &rows[0]);
    ui.click_with(cx, &rows[2], gpui_kit::Modifiers::shift());
    ui.open_menu(cx, &rows[1]);
    let labels: Vec<String> = ui.menu(cx).into_iter().map(|(label, _)| label).collect();
    // What takes only one is left out
    assert!(
        !labels.iter().any(|label| label.starts_with("Name and note")),
        "{labels:?}"
    );
    assert!(
        labels.iter().any(|label| label == "Open 2 repositories"),
        "{labels:?}"
    );
    ui.choose_entry(cx, "Copy 2 paths").await;
    let text = ui.act(cx, |_, cx| cx.read_from_clipboard().unwrap().text().unwrap());
    assert_eq!(text, format!("{}\n{}", path(0).display(), path(1).display()));
    ui.open_menu(cx, &rows[2]);
    ui.choose_entry(cx, "Add to favorites").await;
    assert!(ui.library(cx).are_favorites(&[path(0), path(1)]));
    ui.open_menu(cx, &rows[2]);
    ui.choose_entry(cx, "Remove from favorites").await;
    assert!(!ui.library(cx).find(&path(0)).unwrap().favorite);

    // Another row takes the selection over first
    ui.open_menu(cx, &rows[4]);
    assert_eq!(ui.marked(cx, &rows), [4]);
    ui.menu_entry(cx, "Name and note");
    ui.press(cx, "escape");
    ui.press(cx, "shift-up");
    ui.open_menu(cx, &rows[4]);
    ui.choose_entry(cx, "Move to group…").await;
    ui.wait_for(cx, "choice-cancel").await;
    ui.act(cx, |window, cx| window.click(("choice", 0usize), cx));
    ui.wait_gone(cx, "dialog").await;
    assert_eq!(ui.group(cx, "Work"), [path(0), path(1), path(2), path(3)]);

    // Taking them off the page loses their group, which is asked about
    ui.press(cx, primary!("a"));
    ui.perform(cx, &registry::FORGET_PROJECT);
    ui.wait_for(cx, "ok").await;
    assert_eq!(ui.library(cx).entries.len(), 4);
    ui.click(cx, "ok");
    ui.wait(cx, |_, cx| settings(cx).desktop.library.entries.is_empty())
        .await;
    ui.act(cx, |_, cx| assert!(settings(cx).recent.is_empty()));
    assert!(repos.iter().all(|repo| repo.path().join("a.txt").exists()));
}

#[gpui_kit::test]
async fn dragging_a_selected_row_moves_all(cx: &mut TestAppContext) {
    let (ui, repos, rows) = four(cx).await;
    let path = |ix: usize| repos[ix].path().to_owned();
    ui.click(cx, &rows[1]);
    ui.click_with(cx, &rows[2], gpui_kit::Modifiers::shift());
    let (from, to) = (id(rows[2].clone()), id(rows[4].clone()));
    ui.act(cx, |window, cx| window.drag_to(from, to, cx));
    assert_eq!(ui.group(cx, "Home"), [path(2), path(0), path(1), path(3)]);
    // One that is not selected goes alone
    let (from, to) = (id(rows[3].clone()), id("head:group:Work"));
    ui.act(cx, |window, cx| window.drag_to(from, to, cx));
    assert_eq!(ui.group(cx, "Work"), [path(2)]);
}

#[gpui_kit::test]
async fn a_favorite_in_a_group_is_updated_once(cx: &mut TestAppContext) {
    let (ui, _repos, rows) = four(cx).await;
    ui.click(cx, &rows[0]);
    ui.click_with(cx, &rows[2], gpui_kit::Modifiers::shift());
    let home = ui.home(cx);
    let selected = cx.update(|cx| home.read(cx).selection(cx));
    assert_eq!(selected.map(|object| object.count()), Some(2));
    ui.perform(cx, &registry::UPDATE_PROJECT);
    ui.wait(cx, |_, cx| home.read(cx).at_stake().is_empty()).await;
    for row in &rows[..3] {
        assert!(ui.second_line(cx, row).starts_with("Skipped"));
    }
    assert!(!ui.second_line(cx, &rows[3]).starts_with("Skipped"));
    // Pinning needs a tab, which none of them has
    ui.click(cx, &rows[2]);
    ui.act(cx, |window, cx| {
        let shell = ui.shell.read(cx);
        let object = shell.selection(crate::actions::target::Kind::Project, window, cx);
        assert!(
            registry::PIN_TAB
                .check(&shell.scene(cx), object.as_ref())
                .is_err()
        );
        assert!(
            registry::COPY_PROJECT_PATH
                .check(&shell.scene(cx), object.as_ref())
                .is_ok()
        );
    });
}
