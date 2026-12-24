//! Arranging, adding and updating repositories on the home page.

use gitxium_core::runner::Git;
use gpui_kit::ElementId;

use super::*;
use crate::{commands, library::Library, settings::RecentRepo, views::home::Home};

fn row(section: &str, repo: &TestRepo) -> String {
    format!("{section}:{}", repo.path().display())
}

fn arranged(settings: &mut Settings, group: &str, repos: &[&TestRepo]) {
    let library = &mut settings.desktop.library;
    library.add_group(group);
    for repo in repos {
        library.place(repo.path(), Some(group), None);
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
        library.place(&projects.join("two"), Some("Old"), None);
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
