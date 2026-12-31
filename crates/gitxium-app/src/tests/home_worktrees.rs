//! Worktrees below their repositories on the home page.

use std::path::Path;

use gpui_kit::Modifiers;

use super::*;
use crate::settings::RecentRepo;

/// A repository with worktrees next to it, each on a branch of its own.
fn with_worktrees(names: &[&str]) -> (TestRepo, Vec<PathBuf>) {
    let repo = TestRepo::new();
    repo.commit("a.txt", "1\n", "First");
    let paths = names.iter().map(|name| {
        let path = repo.sibling(name);
        repo.repo
            .add_worktree(&path, &format!("agent/{name}"), true)
            .unwrap();
        real(&path)
    });
    let paths = paths.collect();
    (repo, paths)
}

/// As the client writes it: without the `\\?\` that Windows puts in front.
fn real(path: &Path) -> PathBuf {
    dunce::canonicalize(path).unwrap()
}

fn listed(settings: &mut Settings, paths: &[&Path]) {
    settings.recent.extend(paths.iter().map(|path| RecentRepo {
        path: (*path).to_owned(),
        ..RecentRepo::default()
    }));
}

fn row(path: &Path) -> String {
    format!("worktree:recent:{}", path.display())
}

impl Ui {
    fn has_badge(&self, cx: &mut TestAppContext, row: &str, text: &str) -> bool {
        let (row, badge) = (id(row.to_owned()), id(format!("badge:{text}")));
        self.act(cx, |window, _| {
            window.try_find(row.clone()).is_some() && window.within(row).try_find(badge).is_some()
        })
    }

    async fn wait_badge(&self, cx: &mut TestAppContext, row: &str, text: &str) {
        let (row, badge) = (id(row.to_owned()), id(format!("badge:{text}")));
        self.wait(cx, |window, _| {
            window.try_find(row.clone()).is_some()
                && window.within(row.clone()).try_find(badge.clone()).is_some()
        })
        .await;
    }

    fn recent_count(&self, cx: &mut TestAppContext) -> usize {
        self.act(cx, |window, _| {
            (0..20usize)
                .filter(|ix| window.try_find(("recent", *ix)).is_some())
                .count()
        })
    }

    fn tabs(&self, cx: &mut TestAppContext) -> Vec<PathBuf> {
        self.act(cx, |_, cx| self.shell.read(cx).tab_paths())
    }
}

#[gpui_kit::test]
async fn worktrees_are_listed_below_their_repository_with_their_state(cx: &mut TestAppContext) {
    let (repo, paths) = with_worktrees(&["clean", "dirty", "gone", "kept"]);
    std::fs::write(paths[1].join("new.txt"), "new").unwrap();
    std::fs::remove_dir_all(&paths[2]).unwrap();
    repo.git(&["worktree", "lock", &paths[3].to_string_lossy()]);
    // One of them was opened before, so it is on the page itself
    let ui = Ui::open(cx, Vec::new(), |settings| {
        listed(settings, &[&paths[0], repo.path()])
    })
    .await;
    ui.wait_badge(cx, &row(&paths[0]), "Clean").await;
    ui.wait_badge(cx, &row(&paths[1]), "1 changed").await;
    ui.wait_badge(cx, &row(&paths[3]), "Clean").await;
    assert!(ui.has_badge(cx, &row(&paths[2]), "Folder missing"));
    assert!(ui.has_badge(cx, &row(&paths[3]), "Locked"));
    assert_eq!(ui.recent_count(cx), 1, "listed twice");
    assert!(
        ui.label_of(cx, &row(&paths[0]))
            .starts_with("clean, worktree of ")
    );
    let overviews = cx.update(crate::overview::shared);
    cx.update(|cx| {
        let overviews = overviews.read(cx);
        assert!(overviews.of(&paths[2]).is_none(), "nothing to ask about");
        assert!(overviews.most_at_once <= 3);
    });

    // Set in below the repository, with the columns in line
    ui.act(cx, |window, _| {
        let place = |window: &mut Window, row: SharedString| {
            let row = window.within(row);
            let name = row.find("branch-name").bounds().left();
            (name, row.find("second-line").bounds().left())
        };
        let (main_branch, main_text) = {
            let row = window.within(("recent", 0usize));
            (
                row.find("branch-name").bounds().left(),
                row.find("second-line").bounds().left(),
            )
        };
        let (branch, text) = place(window, id(row(&paths[0])));
        assert_eq!(branch, main_branch);
        assert!(text > main_text);
    });
}

#[gpui_kit::test]
async fn worktrees_are_reached_opened_and_folded_by_keyboard(cx: &mut TestAppContext) {
    let (repo, paths) = with_worktrees(&["one", "two"]);
    let ui = Ui::open(cx, Vec::new(), |settings| listed(settings, &[repo.path()])).await;
    ui.wait_for(cx, &row(&paths[1])).await;
    let rows = [row(&paths[0]), row(&paths[1])];
    let names: Vec<&str> = rows.iter().map(String::as_str).collect();
    ui.act(cx, |window, cx| window.click(("recent", 0usize), cx));
    ui.press(cx, "down");
    ui.press(cx, "down");
    assert_eq!(ui.selected(cx, &names), [rows[1].clone()]);
    // Back to the repository, which then closes and opens
    ui.press(cx, "left");
    assert!(ui.selected(cx, &names).is_empty());
    ui.press(cx, "left");
    ui.wait_gone(cx, &rows[0]).await;
    let is_folded =
        |cx: &mut TestAppContext| cx.update(|cx| settings(cx).desktop.library.folded.contains(repo.path()));
    assert!(is_folded(cx));
    ui.press(cx, "right");
    ui.wait_for(cx, &rows[0]).await;
    assert!(!is_folded(cx));
    ui.press(cx, "right");
    assert_eq!(ui.selected(cx, &names), [rows[0].clone()]);
    ui.press(cx, "enter");
    ui.wait_for(cx, "workspace").await;
    assert_eq!(ui.tabs(cx), [paths[0].clone()]);

    ui.click(cx, "new-tab");
    ui.wait_for(cx, &rows[0]).await;
    assert!(ui.has_badge(cx, &rows[0], "Open") && !ui.has_badge(cx, &rows[1], "Open"));
    ui.act(cx, |window, cx| window.double_click(id(rows[1].clone()), cx));
    ui.wait(cx, |_, cx| ui.shell.read(cx).tab_paths().len() == 2)
        .await;
}

#[gpui_kit::test]
async fn folded_worktrees_stay_folded(cx: &mut TestAppContext) {
    let (repo, paths) = with_worktrees(&["one"]);
    let ui = Ui::open(cx, Vec::new(), |settings| {
        listed(settings, &[repo.path()]);
        settings.desktop.library.set_folded(repo.path(), true);
    })
    .await;
    ui.wait(cx, |window, _| {
        window.try_find(("recent", 0usize)).is_some()
            && window.within(("recent", 0usize)).try_find("worktrees").is_some()
    })
    .await;
    let one = row(&paths[0]);
    assert!(ui.act(cx, |window, _| window.try_find(id(one.clone())).is_none()));
    // Nothing is asked about what is not to be seen
    let overviews = cx.update(crate::overview::shared);
    cx.update(|cx| assert!(overviews.read(cx).of(&paths[0]).is_none()));
    ui.act(cx, |window, cx| {
        window.within(("recent", 0usize)).click("worktrees", cx);
    });
    ui.wait_badge(cx, &one, "Clean").await;
    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        saved.desktop.library.folded.is_empty()
    })
    .await;
}

#[gpui_kit::test]
async fn worktrees_are_found_by_name_and_branch(cx: &mut TestAppContext) {
    let (repo, paths) = with_worktrees(&["payments", "search"]);
    let (other, _) = with_worktrees(&[]);
    let ui = Ui::open(cx, Vec::new(), |settings| {
        listed(settings, &[other.path(), repo.path()]);
        settings.desktop.library.set_folded(repo.path(), true);
    })
    .await;
    ui.wait(cx, |window, _| window.try_find(("recent", 1usize)).is_some())
        .await;
    ui.click(cx, "home-filter");
    ui.act(cx, |window, cx| window.input("agent/sea", cx));
    ui.wait_for(cx, &row(&paths[1])).await;
    assert_eq!(ui.recent_count(cx), 1);
    let first = row(&paths[0]);
    assert!(ui.act(cx, |window, _| window.try_find(id(first)).is_none()));
    // Enter opens what was found, not the repository around it
    ui.press(cx, "enter");
    ui.wait_for(cx, "workspace").await;
    assert_eq!(ui.tabs(cx), [paths[1].clone()]);
}

#[gpui_kit::test]
async fn the_menu_of_a_worktree_has_what_suits_it(cx: &mut TestAppContext) {
    let (repo, paths) = with_worktrees(&["one"]);
    let ui = Ui::open(cx, Vec::new(), |settings| {
        listed(settings, &[repo.path(), &paths[0]])
    })
    .await;
    let one = row(&paths[0]);
    ui.wait_for(cx, &one).await;
    ui.open_menu(cx, &one);
    let labels: Vec<String> = ui.menu(cx).into_iter().map(|(label, _)| label).collect();
    let has = |text: &str| labels.iter().any(|label| label.starts_with(text));
    assert!(has("Open") && has("Copy project path"), "{labels:?}");
    assert!(!has("Remove from list") && !has("Move"), "{labels:?}");
    ui.choose_entry(cx, "Add to favorites").await;
    // Listed there on its own, as every favorite, and still below its repository
    let favorite = format!("favorite:{}", paths[0].display());
    ui.wait_for(cx, &favorite).await;
    assert!(ui.act(cx, |window, _| window.try_find(id(one.clone())).is_some()));

    // The key takes off the repository, not the worktree, which would come back right away
    ui.click(cx, &one);
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.library.entries.clear());
    });
    ui.wait_gone(cx, &favorite).await;
    ui.press(cx, primary!("backspace"));
    cx.update(|cx| assert_eq!(settings(cx).recent.len(), 2));
    ui.act(cx, |window, cx| {
        window.click(("recent", 0usize), cx);
    });
    ui.click_with(cx, &one, Modifiers::shift());
    ui.press(cx, primary!("backspace"));
    // Without the repository it has a place of its own again
    ui.wait_gone(cx, &one).await;
    cx.update(|cx| {
        let recent = &settings(cx).recent;
        assert_eq!(recent.len(), 1);
        assert_eq!(recent[0].path, paths[0]);
    });
    assert_eq!(ui.recent_count(cx), 1);
}

#[gpui_kit::test]
async fn repositories_are_dropped_around_the_worktrees_of_another(cx: &mut TestAppContext) {
    let (repo, paths) = with_worktrees(&["one", "two"]);
    let ((after, _), (moved, _)) = (with_worktrees(&[]), with_worktrees(&[]));
    let path = |repo: &TestRepo| repo.path().to_owned();
    let ui = Ui::open(cx, Vec::new(), |settings| {
        let library = &mut settings.desktop.library;
        library.add_group("Work");
        library.add_group("Home");
        library.place(&[path(&repo), path(&after)], Some("Work"), None);
        library.place(&[path(&moved)], Some("Home"), None);
    })
    .await;
    let one = format!("worktree:group:Work:{}", paths[0].display());
    ui.wait_for(cx, &one).await;
    let from = id(format!("group:Home:{}", moved.path().display()));
    ui.act(cx, |window, cx| window.drag_to(from, id(one), cx));
    let library = cx.update(|cx| settings(cx).desktop.library.clone());
    let work: Vec<PathBuf> = library
        .of_group(Some("Work"))
        .map(|entry| entry.path.clone())
        .collect();
    assert_eq!(work, [path(&repo), path(&moved), path(&after)]);
}

#[gpui_kit::test]
async fn a_detached_worktree_of_a_bare_repository_names_its_commit(cx: &mut TestAppContext) {
    let (repo, _) = with_worktrees(&[]);
    let (bare, path) = (repo.sibling("copy.git"), repo.sibling("detached"));
    repo.git(&["clone", "-q", "--bare", ".", &bare.to_string_lossy()]);
    let (bare_text, path_text) = (bare.to_string_lossy(), path.to_string_lossy());
    repo.git(&["-C", &bare_text, "worktree", "add", "-q", "--detach", &path_text]);
    let bare = real(&bare);
    let ui = Ui::open(cx, Vec::new(), |settings| listed(settings, &[&bare])).await;
    let detached = row(&real(&path));
    ui.wait_badge(cx, &detached, "Clean").await;
    let commit = repo.git(&["rev-parse", "HEAD"]);
    let branch = ui.act(cx, |window, _| {
        let row = window.within(id(detached));
        row.find("branch-name").label().unwrap().to_string()
    });
    assert!(branch.contains(&commit[..8]), "{branch}");
}

#[gpui_kit::test]
async fn a_long_page_only_asks_about_the_worktrees_on_screen(cx: &mut TestAppContext) {
    let names: Vec<String> = (0..60).map(|ix| format!("wt{ix:02}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let (repo, paths) = with_worktrees(&names);
    let ui = Ui::open(cx, Vec::new(), |settings| listed(settings, &[repo.path()])).await;
    ui.wait_badge(cx, &row(&paths[0]), "Clean").await;
    let overviews = cx.update(crate::overview::shared);
    ui.wait(cx, |_, cx| overviews.read(cx).is_idle()).await;
    cx.update(|cx| {
        let overviews = overviews.read(cx);
        let known = paths.iter().filter(|path| overviews.of(path).is_some()).count();
        assert!((5..40).contains(&known), "{known}");
        assert!(overviews.of(&paths[59]).is_none());
        assert!(overviews.most_at_once <= 3);
    });
    ui.act(cx, |window, cx| window.click(("recent", 0usize), cx));
    ui.press(cx, "end");
    ui.wait_badge(cx, &row(&paths[59]), "Clean").await;
}
