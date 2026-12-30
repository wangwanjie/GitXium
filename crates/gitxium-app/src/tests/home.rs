//! Arranging, adding and updating repositories on the home page.

use gitxium_core::runner::Git;
use gpui_kit::{
    ElementId, ExternalPaths, FileDropEvent, InputEvent as _, Pixels, Point, component::WindowExt as _, point,
};

use super::*;
use crate::{
    actions::registry,
    commands,
    library::Library,
    settings::RecentRepo,
    views::{common::Split, home::Home},
};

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
    ui.press(cx, "end");
    assert_eq!(ui.marked(cx, &rows), [4]);
    ui.press(cx, "home");
    assert_eq!(ui.marked(cx, &rows), [0, 1]);
    ui.click(cx, &rows[3]);
    ui.press(cx, "shift-end");
    assert_eq!(ui.marked(cx, &rows), [3, 4]);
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

    ui.press(cx, primary!("a"));
    ui.perform(cx, &registry::FORGET_PROJECT);
    ui.wait(cx, |_, cx| settings(cx).desktop.library.entries.is_empty())
        .await;
    ui.act(cx, |_, cx| assert!(settings(cx).recent.is_empty()));
    assert!(repos.iter().all(|repo| repo.path().join("a.txt").exists()));
}

#[gpui_kit::test]
async fn repositories_are_taken_off_by_key_and_put_back(cx: &mut TestAppContext) {
    let (ui, repos, rows) = four(cx).await;
    let path = |ix: usize| repos[ix].path().to_owned();
    let shelf = |cx: &mut TestAppContext| {
        cx.update(|cx| (settings(cx).recent.clone(), settings(cx).desktop.library.clone()))
    };
    let before = shelf(cx);
    // Without a selection there is nothing to take off
    ui.press(cx, primary!("backspace"));
    assert_eq!(shelf(cx), before);

    ui.click(cx, &rows[1]);
    ui.click_with(cx, &rows[3], gpui_kit::Modifiers::shift());
    ui.press(cx, primary!("backspace"));
    ui.wait_gone(cx, &rows[2]).await;
    assert!(!ui.has_dialog(cx));
    assert_eq!(ui.group(cx, "Home"), [path(3)]);
    // The key held down does not take off the next one
    ui.press(cx, primary!("backspace"));
    assert_eq!(ui.library(cx).entries.len(), 1);
    ui.click(cx, &rows[4]);
    ui.press(cx, primary!("backspace"));
    ui.wait_gone(cx, &rows[4]).await;

    // One step after the other, each with its places, and selected again
    ui.press(cx, primary!("z"));
    ui.wait_for(cx, &rows[4]).await;
    assert_eq!(ui.library(cx).entries.len(), 1);
    ui.press(cx, primary!("z"));
    ui.wait_for(cx, &rows[2]).await;
    assert_eq!(shelf(cx), before);
    assert_eq!(ui.marked(cx, &rows), [0, 1, 2, 3]);

    // The notice does the same
    ui.press(cx, primary!("backspace"));
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait_for(cx, &rows[2]).await;
    assert_eq!(shelf(cx), before);
    ui.press(cx, primary!("z"));
    assert_eq!(shelf(cx), before);

    // In the filter the key belongs to the text
    ui.click(cx, "home-filter");
    ui.press(cx, primary!("backspace"));
    assert_eq!(shelf(cx), before);
}

#[gpui_kit::test]
async fn favorites_are_switched_by_key(cx: &mut TestAppContext) {
    let (ui, repos, rows) = four(cx).await;
    let path = |ix: usize| repos[ix].path().to_owned();
    let release = |cx: &mut TestAppContext| cx.update(crate::actions::keymap::released);
    ui.click(cx, &rows[1]);
    ui.click_with(cx, &rows[2], gpui_kit::Modifiers::shift());
    // One of them is a favorite already
    ui.press(cx, primary!("b"));
    assert!(ui.library(cx).are_favorites(&[path(0), path(1)]));
    release(cx);
    ui.press(cx, primary!("b"));
    let library = ui.library(cx);
    assert!(library.entries.iter().all(|entry| !entry.favorite));

    // Nothing but the star keeps this one on the page, so losing it can be undone
    let alone = PathBuf::from("/nowhere/alone");
    let star = alone.clone();
    cx.update(|cx| commands::arrange(cx, |library| library.set_favorites(&[star], true)));
    let row = format!("favorite:{}", alone.display());
    ui.wait_for(cx, &row).await;
    ui.click(cx, &row);
    release(cx);
    ui.press(cx, primary!("b"));
    ui.wait_gone(cx, &row).await;
    ui.press(cx, primary!("z"));
    ui.wait_for(cx, &row).await;
    assert!(ui.library(cx).are_favorites(&[alone]));
}

#[gpui_kit::test]
async fn the_keys_of_the_list_leave_an_open_repository_alone(cx: &mut TestAppContext) {
    let (ui, repos, rows) = four(cx).await;
    let before = ui.library(cx);
    ui.act(cx, |window, cx| window.double_click(id(rows[4].clone()), cx));
    ui.wait_for(cx, "workspace").await;
    ui.press(cx, primary!("backspace"));
    ui.press(cx, primary!("b"));
    cx.run_until_parked();
    assert_eq!(ui.library(cx), before);
    assert!(repos[3].path().exists());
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
    let selected = cx.update(|cx| home.read(cx).selection());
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

/// The files SourceTree has on Windows, which are the shorter ones to write down. All names are made up.
fn sourcetree_files(app: &TestRepo, tool: &TestRepo) -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    let node = |name: &str, path: &std::path::Path| {
        format!(
            "<TreeViewNode><Name>{name}</Name><Children /><Path>{}</Path></TreeViewNode>",
            path.display()
        )
    };
    let bookmarks = format!(
        "<ArrayOfTreeViewNode><TreeViewNode><Name>Team</Name><Children>\
        <TreeViewNode><Name>Apps</Name><Children>{}</Children></TreeViewNode></Children></TreeViewNode>\
        {}{}{}</ArrayOfTreeViewNode>",
        node("The app", app.path()),
        node("Tool", tool.path()),
        node("Gone", &folder.path().join("gone")),
        node("Plain", folder.path()),
    );
    std::fs::write(folder.path().join("bookmarks.xml"), bookmarks).unwrap();
    let account = |id: &str, address: &str, login: &str| {
        format!(
            r#"{{"HostInstance":{{"Host":{{"Id":"{id}"}},"BaseUrl":"{address}"}},"Credentials":{{"Username":"{login}"}}}}"#
        )
    };
    let accounts = format!(
        "[{},{}]",
        account("gitlab", "https://git.example.com/", "ann"),
        account("bitbucket", "https://bitbucket.org/", "ben")
    );
    std::fs::write(folder.path().join("accounts.json"), accounts).unwrap();
    folder
}

#[gpui_kit::test]
async fn sourcetree_is_taken_over_once(cx: &mut TestAppContext) {
    let (app, tool) = (committed(), committed());
    let files = sourcetree_files(&app, &tool);
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let home = ui.home(cx);
    let import = |cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            home.update(cx, |home, cx| {
                home.import_from(files.path().to_owned(), window, cx)
            });
        });
    };
    import(cx);
    ui.wait_for(cx, "import-preview").await;
    // Nothing is added before it is confirmed
    assert!(ui.library(cx).entries.is_empty());
    ui.click(cx, "import-add");
    // The account only lacks a token, which is asked for with everything else filled in
    ui.wait(cx, |window, _| {
        window.try_find(("account-suggested", 0usize)).is_some()
    })
    .await;
    let real = |repo: &TestRepo| repo.path().to_owned();
    assert_eq!(ui.group(cx, "Team / Apps"), [real(&app)]);
    assert_eq!(ui.group(cx, "SourceTree"), [real(&tool)]);
    let before = ui.library(cx);
    assert_eq!(before.alias(&real(&app)), Some("The app"));
    assert_eq!(before.entries.len(), 2);
    ui.act(cx, |window, cx| window.click(("account-suggested", 0usize), cx));
    ui.wait_for(cx, "prompt-submit").await;
    let address = ui.act(cx, |window, _| {
        window
            .find(("prompt-field", 0usize))
            .value()
            .map(|value| value.to_string())
    });
    assert_eq!(address.as_deref(), Some("https://git.example.com"));
    ui.click(cx, "prompt-cancel");
    ui.press(cx, "escape");
    ui.wait_gone(cx, "dialog").await;
    // An account without a token is not stored
    assert!(!ui.config.path().join("accounts.json").exists());

    import(cx);
    ui.wait_for(cx, "import-preview").await;
    // What is left is the missing folder, which is not chosen, and the account
    ui.act(cx, |window, cx| {
        assert!(window.try_find(("import-item", 2usize)).is_none());
        window.click(("import-item", 1usize), cx);
        assert!(window.find("import-add").disabled() == Some(true));
        window.click(("import-item", 0usize), cx);
    });
    ui.click(cx, "import-add");
    ui.wait_gone(cx, "dialog").await;
    let after = ui.library(cx);
    assert_eq!(after.entries.len(), 3);
    assert_eq!(after.entries[..2], before.entries[..]);
}

#[gpui_kit::test]
async fn a_computer_without_sourcetree_is_told_so(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    let empty = tempfile::tempdir().unwrap();
    let home = ui.home(cx);
    ui.act(cx, |window, cx| {
        home.update(cx, |home, cx| {
            home.import_from(empty.path().to_owned(), window, cx)
        });
    });
    ui.wait(cx, |window, cx| !window.notifications(cx).is_empty())
        .await;
    assert!(!ui.has_dialog(cx));
}

#[gpui_kit::test]
async fn a_long_list_is_laid_out_where_it_is_seen(cx: &mut TestAppContext) {
    const COUNT: usize = 600;
    let path = |ix: usize| PathBuf::from(format!("/nowhere/at/all/{ix}"));
    let ui = Ui::open(cx, Vec::new(), |settings| {
        let entry = |ix| crate::library::Entry {
            group: Some("Work".into()),
            ..crate::library::Entry::at(&path(ix))
        };
        settings.desktop.library.adopt((0..COUNT).map(entry).collect());
    })
    .await;
    let rows: Vec<SharedString> = (0..COUNT)
        .map(|ix| id(format!("group:Work:{}", path(ix).display())))
        .collect();
    let laid_out = |cx: &mut TestAppContext| -> Vec<usize> {
        ui.act(cx, |window, _| {
            let found = (0..COUNT).filter(|ix| window.try_find(rows[*ix].clone()).is_some());
            found.collect()
        })
    };
    let first = laid_out(cx);
    assert!(first.contains(&0) && first.len() < 60, "{first:?}");
    // The keyboard takes the page along
    for _ in 0..40 {
        ui.press(cx, "down");
    }
    let later = laid_out(cx);
    assert!(later.contains(&39) && !later.contains(&0), "{later:?}");
    ui.press(cx, primary!("a"));
    let home = ui.home(cx);
    let count =
        |cx: &mut TestAppContext| cx.update(|cx| home.read(cx).selection().map_or(0, |all| all.count()));
    assert_eq!(count(cx), COUNT);
    // What changes below or above leaves the page where it is
    cx.update(|cx| commands::arrange(cx, |library| library.set_favorites(&[path(COUNT - 1)], true)));
    assert!(laid_out(cx).contains(&39));
    assert_eq!(count(cx), COUNT);
    ui.press(cx, "down");
    assert_eq!(count(cx), 1);
}

#[gpui_kit::test]
async fn groups_are_set_in_and_open_and_close_together(cx: &mut TestAppContext) {
    let (ui, _repos, rows) = four(cx).await;
    ui.wait_for(cx, &rows[1]).await;
    ui.act(cx, |window, _| {
        let left = |window: &Window, name: &str| window.find(id(name.to_owned())).bounds().left();
        assert!(left(window, &rows[1]) > left(window, "head:group:Work"));
        assert_eq!(left(window, &rows[0]), left(window, "head:favorite"));
    });
    ui.click(cx, "home-collapse-all");
    for row in &rows[1..] {
        ui.wait_gone(cx, row).await;
    }
    ui.wait_for(cx, &rows[0]).await;
    assert!(ui.library(cx).groups.iter().all(|group| group.collapsed));
    ui.click(cx, "home-expand-all");
    for row in &rows {
        ui.wait_for(cx, row).await;
    }
    assert!(ui.library(cx).groups.iter().all(|group| !group.collapsed));
}

#[gpui_kit::test]
async fn the_way_home_is_always_there(cx: &mut TestAppContext) {
    let (ui, repos, rows) = four(cx).await;
    let is_home =
        |cx: &mut TestAppContext| ui.act(cx, |window, _| window.find("home-tab").selected() == Some(true));
    assert!(is_home(cx));
    ui.act(cx, |window, cx| window.double_click(id(rows[2].clone()), cx));
    ui.wait_for(cx, "workspace").await;
    assert!(!is_home(cx));
    // Before all tabs
    ui.act(cx, |window, _| {
        let (home, tab) = (
            window.find("home-tab").bounds(),
            window.find(("tab", 0usize)).bounds(),
        );
        assert!(home.right() <= tab.left(), "{home:?} {tab:?}");
    });
    ui.click(cx, "home-tab");
    ui.wait_for(cx, &rows[2]).await;
    assert!(is_home(cx));
    // The repository stays open, and the keyboard is in the list
    let tabs = ui.act(cx, |_, cx| ui.shell.read(cx).tab_paths());
    assert_eq!(tabs, [repos[1].path()]);
    ui.press(cx, "down");
    assert_eq!(ui.marked(cx, &rows), [3]);
}

#[gpui_kit::test]
async fn the_header_stays_while_the_list_is_scrolled(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| {
        let entry = |ix: usize| crate::library::Entry {
            group: Some("Work".into()),
            ..crate::library::Entry::at(&PathBuf::from(format!("/nowhere/{ix}")))
        };
        settings.desktop.library.adopt((0..60).map(entry).collect());
    })
    .await;
    // The smallest window has room for the column, the filter and the names
    cx.simulate_window_resize(ui.handle, crate::windows::MIN_SIZE);
    ui.wait_for(cx, "head:group:Work").await;
    ui.click(cx, "head:group:Work");
    ui.click(cx, "head:group:Work");
    for _ in 0..60 {
        ui.press(cx, "down");
    }
    ui.wait_for(cx, "group:Work:/nowhere/59").await;
    ui.act(cx, |window, _| {
        let page = window.find("home").bounds();
        let (side, filter) = (
            window.find("home-side").bounds(),
            window.find("home-filter").bounds(),
        );
        let row = window.find("group:Work:/nowhere/59").bounds();
        assert!(side.right() <= row.left() && row.right() <= page.right());
        assert!(filter.bottom() <= row.top() && filter.right() <= page.right());
        let name = window
            .within("group:Work:/nowhere/59")
            .find("second-line")
            .bounds();
        assert!(name.size.width > px(120.), "{name:?}");
    });
}

#[gpui_kit::test]
async fn the_distance_to_the_remote_is_next_to_the_branch(cx: &mut TestAppContext) {
    let repo = behind();
    repo.commit("mine.txt", "mine\n", "Mine");
    let ui = Ui::open(cx, Vec::new(), |settings| arranged(settings, "Work", &[&repo])).await;
    let row = id(row("group:Work", &repo));
    ui.wait(cx, |window, _| {
        window.try_find(row.clone()).is_some() && window.within(row.clone()).try_find("behind").is_some()
    })
    .await;
    ui.act(cx, |window, _| {
        let row = window.within(row.clone());
        assert_eq!(row.find("ahead").label().unwrap().to_string(), "1 ahead");
        assert_eq!(row.find("behind").label().unwrap().to_string(), "1 behind");
    });
}

const LONG_BRANCH: &str = "feature/someone/20261229-a-branch-name-as-long-as-teams-use";

#[gpui_kit::test]
async fn a_long_branch_is_shown_whole_where_there_is_room(cx: &mut TestAppContext) {
    let (long, short) = (behind(), committed());
    long.git(&["branch", "-m", LONG_BRANCH]);
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &[&long, &short])
    })
    .await;
    let rows = [&long, &short].map(|repo| id(row("group:Work", repo)));
    ui.wait(cx, |window, _| {
        rows.iter().all(|row| {
            window.try_find(row.clone()).is_some()
                && window.within(row.clone()).try_find("branch-name").is_some()
        }) && window.within(rows[0].clone()).try_find("behind").is_some()
    })
    .await;
    // The branch of each row, the distance of the first one, and the width of its name
    let mut measure = |width: f32| {
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(width), px(700.)));
        ui.act(cx, |window, _| {
            let [long, short] = rows
                .clone()
                .map(|row| window.within(row).find("branch-name").bounds());
            let first = window.within(rows[0].clone());
            let behind = first.find("behind").bounds();
            let name = first.find("second-line").bounds();
            assert!(long.right() <= behind.left() && name.right() < long.left());
            assert!(behind.right() < first.find("row-terminal").bounds().left());
            assert_eq!(long.left(), short.left(), "the columns are in line");
            (long.size.width, name.size.width)
        })
    };
    let whole = measure(2400.).0;
    assert_eq!(measure(1700.).0, whole);
    let (narrow, name) = measure(880.);
    assert!(narrow < whole, "{narrow:?} of {whole:?}");
    assert!(name > px(120.), "{name:?}");
}

#[gpui_kit::test]
async fn the_column_is_as_wide_as_it_was_dragged(cx: &mut TestAppContext) {
    let repo = committed();
    let ui = Ui::open(cx, Vec::new(), |settings| arranged(settings, "Work", &[&repo])).await;
    let name = row("group:Work", &repo);
    ui.wait_for(cx, &name).await;
    let width = |cx: &mut TestAppContext| {
        ui.act(cx, |_, _| {});
        ui.act(cx, |window, _| window.find("home-side").bounds().size.width)
    };
    let drag_to = |cx: &mut TestAppContext, x: f32| {
        ui.act(cx, |window, cx| {
            let side = window.find("home-side").bounds();
            let from = point(side.right(), side.center().y);
            window.drag(from, point(side.left() + px(x), from.y), cx);
        });
    };
    let usual = width(cx);
    ui.click(cx, &name);
    drag_to(cx, 260.);
    let dragged = width(cx);
    assert!(
        dragged > usual && (dragged - px(260.)).abs() <= px(1.),
        "{dragged:?}"
    );
    let kept = cx.update(|cx| Split::Home.chosen(cx));
    assert_eq!(kept, Some(dragged));
    // Dragging is no click on the empty page, which would clear the selection
    let selected = id(name.clone());
    ui.act(cx, |window, _| {
        assert_eq!(window.find(selected).selected(), Some(true));
    });
    // The list alone takes what a window gains or loses
    for window in [1800., 1000.] {
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(window), px(700.)));
        assert_eq!(width(cx), dragged);
    }

    // Neither side can be dragged away, not even in the smallest window
    cx.simulate_window_resize(ui.handle, crate::windows::MIN_SIZE);
    drag_to(cx, 20.);
    assert_eq!(width(cx), px(170.));
    drag_to(cx, 860.);
    assert_eq!(width(cx), px(300.));
    let row = id(name);
    ui.act(cx, |window, _| {
        let page = window.find("home").bounds();
        assert!(window.find(row.clone()).bounds().right() <= page.right());
        let name = window.within(row).find("second-line").bounds();
        assert!(name.size.width > px(60.), "{name:?}");
    });
}

#[gpui_kit::test]
async fn the_column_starts_with_the_width_it_had(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |settings| {
        settings.splits.insert("Home:0".into(), 280.);
    })
    .await;
    ui.wait_for(cx, "home-side").await;
    ui.act(cx, |window, _| {
        assert_eq!(window.find("home-side").bounds().size.width, px(280.));
        // Seldom needed, so it is only in the menu and the command palette
        assert!(window.try_find("home-import").is_none());
    });
}

#[gpui_kit::test]
async fn another_process_changes_the_list_while_the_app_runs(cx: &mut TestAppContext) {
    use gitxium_core::{
        instance::{self, Request, Start},
        library::{Edit, Shelf},
    };
    let (a, b) = (committed(), committed());
    let ui = Ui::open(cx, Vec::new(), |settings| arranged(settings, "Work", &[&a])).await;
    ui.wait_for(cx, "head:group:Work").await;
    let config = cx.update(|cx| cx.global::<crate::settings::AppSettings>().dir().to_owned());
    let Start::First(instance) = instance::start(&config, &Request::default()) else {
        panic!("somebody else holds the lock");
    };
    let inbox = instance.inbox().unwrap().to_owned();
    let path = b.path().to_owned();
    let asking = std::thread::spawn({
        let (config, path) = (config.clone(), path.clone());
        move || {
            let add = Edit::Add {
                paths: vec![path],
                group: Some("Work".into()),
                favorite: false,
            };
            instance::arrange(&config, &[add])
        }
    });
    let request = loop {
        if let Some(request) = instance::take(&inbox) {
            break request;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    cx.update(|cx| crate::links::handle(request, cx)).await;
    ui.wait_for(cx, &row("group:Work", &b)).await;
    ui.wait(cx, |_, _| asking.is_finished()).await;
    let shelf = asking.join().unwrap().unwrap();
    assert_eq!(shelf.library.find(&path).unwrap().group.as_deref(), Some("Work"));
    // It is on disk before the other process hears about it
    assert_eq!(Shelf::read(&config).unwrap(), shelf);
    ui.assert_nothing_open(cx);
}

/// Folders that are dragged in from another program.
impl Ui {
    fn hold_folders(&self, cx: &mut TestAppContext, folders: &[&std::path::Path], at: Point<Pixels>) {
        let paths = ExternalPaths(folders.iter().map(|path| path.to_path_buf()).collect());
        self.act(cx, |window, cx| {
            let entered = FileDropEvent::Entered { position: at, paths };
            window.dispatch_event(entered.to_platform_input(), cx);
            let pending = FileDropEvent::Pending { position: at };
            window.dispatch_event(pending.to_platform_input(), cx);
        });
    }

    fn let_go(&self, cx: &mut TestAppContext, at: Point<Pixels>) {
        self.act(cx, |window, cx| {
            let submit = FileDropEvent::Submit { position: at };
            window.dispatch_event(submit.to_platform_input(), cx);
        });
    }

    fn drop_in(&self, cx: &mut TestAppContext, folders: &[&std::path::Path], at: Point<Pixels>) {
        self.hold_folders(cx, folders, at);
        self.let_go(cx, at);
    }

    fn middle(&self, cx: &mut TestAppContext, name: &str) -> Point<Pixels> {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.find(name).bounds().center())
    }

    fn recent(&self, cx: &mut TestAppContext) -> Vec<PathBuf> {
        cx.update(|cx| settings(cx).recent.iter().map(|repo| repo.path.clone()).collect())
    }

    fn assert_nothing_open(&self, cx: &mut TestAppContext) {
        assert!(cx.update(|cx| self.shell.read(cx).tab_paths()).is_empty());
        self.act(cx, |window, _| assert!(window.try_find("workspace").is_none()));
    }
}

#[gpui_kit::test]
async fn folders_are_listed_in_the_group_they_are_dropped_on(cx: &mut TestAppContext) {
    let (a, b, c, d, e) = (committed(), committed(), committed(), committed(), committed());
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &[&a, &b]);
        arranged(settings, "Home", &[]);
    })
    .await;
    let path = |repo: &TestRepo| repo.path().to_owned();
    let row_b = row("group:Work", &b);
    ui.wait_for(cx, &row_b).await;

    // On the head: at the end of the group
    let at = ui.middle(cx, "head:group:Work");
    ui.drop_in(cx, &[c.path()], at);
    ui.wait_for(cx, &row("group:Work", &c)).await;
    assert_eq!(ui.group(cx, "Work"), [path(&a), path(&b), path(&c)]);
    ui.assert_nothing_open(cx);
    // It is selected, so that Enter opens it
    let home = ui.home(cx);
    let selected = cx.update(|cx| home.read(cx).selection().map(|all| all.projects().to_vec()));
    assert_eq!(selected, Some(vec![path(&c)]));

    // On the upper half of a row: in front of it, where the mark is
    let at = ui.middle(cx, &row_b) - point(px(0.), px(10.));
    ui.hold_folders(cx, &[d.path()], at);
    ui.act(cx, |window, _| {
        let (mark, row) = (
            window.find("drop-mark").bounds(),
            window.find(id(row_b.clone())).bounds(),
        );
        assert!(mark.bottom() <= row.top() + px(1.), "{mark:?} {row:?}");
    });
    ui.let_go(cx, at);
    ui.wait_for(cx, &row("group:Work", &d)).await;
    assert_eq!(ui.group(cx, "Work"), [path(&a), path(&d), path(&b), path(&c)]);

    // On the lower half: behind it. A folder within a repository stands for all of it
    std::fs::create_dir(e.path().join("within")).unwrap();
    let at = ui.middle(cx, &row_b) + point(px(0.), px(10.));
    ui.drop_in(cx, &[&e.path().join("within")], at);
    ui.wait_for(cx, &row("group:Work", &e)).await;
    assert_eq!(
        ui.group(cx, "Work"),
        [path(&a), path(&d), path(&b), path(&e), path(&c)]
    );

    // One that is listed already moves to the other group, which is empty
    let at = ui.middle(cx, "head:group:Home") + point(px(0.), px(30.));
    ui.drop_in(cx, &[a.path()], at);
    ui.wait_for(cx, &row("group:Home", &a)).await;
    assert_eq!(ui.group(cx, "Home"), [path(&a)]);
    ui.assert_nothing_open(cx);
}

#[gpui_kit::test]
async fn folders_dropped_beside_the_groups_are_listed_only(cx: &mut TestAppContext) {
    let (a, b, c) = (committed(), committed(), committed());
    let plain = tempfile::tempdir().unwrap();
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &[&a]);
        settings.recent.clear();
    })
    .await;
    ui.wait_for(cx, "head:group:Work").await;
    let path = |repo: &TestRepo| repo.path().to_owned();
    let at = ui.middle(cx, "home-side");
    // What is no repository is left out, and one in a group stays there
    ui.drop_in(cx, &[b.path(), plain.path(), a.path(), c.path()], at);
    ui.wait_for(cx, "head:recent").await;
    assert_eq!(ui.recent(cx), [path(&b), path(&c)]);
    assert_eq!(ui.group(cx, "Work"), [path(&a)]);
    assert!(!ui.has_dialog(cx));
    ui.assert_nothing_open(cx);
    assert!(!plain.path().join(".git").exists());
}

#[gpui_kit::test]
async fn a_dropped_folder_without_a_repository_can_get_one(cx: &mut TestAppContext) {
    let a = committed();
    let plain = tempfile::tempdir().unwrap();
    let ui = Ui::open(cx, Vec::new(), |settings| arranged(settings, "Work", &[&a])).await;
    ui.wait_for(cx, "head:group:Work").await;
    let at = ui.middle(cx, "head:group:Work");
    ui.drop_in(cx, &[plain.path()], at);
    ui.wait_for(cx, "ok").await;
    assert_eq!(ui.group(cx, "Work").len(), 1);
    ui.click(cx, "ok");
    ui.wait(cx, |_, cx| {
        settings(cx).desktop.library.of_group(Some("Work")).count() == 2
    })
    .await;
    assert!(plain.path().join(".git").exists());
    ui.assert_nothing_open(cx);
}

#[gpui_kit::test]
async fn the_list_scrolls_while_something_is_held_at_its_end(cx: &mut TestAppContext) {
    let (a, b) = (committed(), committed());
    let ui = Ui::open(cx, Vec::new(), |settings| {
        arranged(settings, "Work", &[&a]);
        for ix in 0..25 {
            settings.recent.push(RecentRepo {
                path: PathBuf::from(format!("/nowhere/{ix}")),
                ..RecentRepo::default()
            });
        }
    })
    .await;
    ui.wait_for(cx, "head:group:Work").await;
    let head = ui.middle(cx, "head:group:Work");
    let (top, bottom) = ui.act(cx, |window, _| {
        let list = window.find("home-list").bounds();
        (
            point(list.center().x, px(2.)),
            point(list.center().x, list.bottom() - px(4.)),
        )
    });
    // From outside, down to the end
    ui.hold_folders(cx, &[b.path()], bottom);
    ui.wait(cx, |window, _| {
        let last = window.try_find(("recent", 24usize));
        last.is_some_and(|row| row.bounds().bottom() < bottom.y)
    })
    .await;
    ui.wait_gone(cx, "head:group:Work").await;
    // Given up over there: nothing is taken
    ui.act(cx, |window, cx| {
        window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
    });
    assert_eq!(ui.recent(cx).len(), 26);
    // A row of the page, held at the upper edge of the window until the group is back
    let from = ui.act(cx, |window, _| window.find(("recent", 20usize)).bounds().center());
    let drag = |cx: &mut TestAppContext, to: Point<Pixels>| {
        ui.act(cx, |window, cx| {
            let moved = gpui_kit::MouseMoveEvent {
                position: to,
                pressed_button: Some(gpui_kit::MouseButton::Left),
                modifiers: gpui_kit::Modifiers::default(),
            };
            window.dispatch_event(moved.to_platform_input(), cx);
        });
    };
    ui.act(cx, |window, cx| {
        let down = gpui_kit::MouseDownEvent {
            button: gpui_kit::MouseButton::Left,
            position: from,
            modifiers: gpui_kit::Modifiers::default(),
            click_count: 1,
            first_mouse: false,
        };
        window.dispatch_event(down.to_platform_input(), cx);
    });
    drag(cx, from + point(px(0.), px(-20.)));
    drag(cx, top);
    // All the way: on its way back it is still below the header of the page, where nothing can be dropped on it
    ui.wait(cx, |window, _| {
        let group = window.try_find(id("head:group:Work".to_owned()));
        group.is_some_and(|group| group.bounds().center() == head)
    })
    .await;
    drag(cx, head);
    ui.act(cx, |window, cx| {
        let up = gpui_kit::MouseUpEvent {
            button: gpui_kit::MouseButton::Left,
            position: head,
            modifiers: gpui_kit::Modifiers::default(),
            click_count: 1,
        };
        window.dispatch_event(up.to_platform_input(), cx);
    });
    let work = ui.group(cx, "Work");
    assert_eq!(work.len(), 2, "{work:?}");
    assert!(work[1].starts_with("/nowhere"));
}
