//! Above the history: folding the sidebar away, the operations, and the row with authors, path and going to a commit.

use gitxium_core::runner::Git;
use gpui_kit::{Bounds, Pixels, component::Theme};

use super::{preview::label, *};
use crate::{
    actions::{perform, registry},
    state::{ScopeRefs, history_layout::DetailPlace},
};

impl Ui {
    fn find_label(&self, cx: &mut TestAppContext, name: &str) -> Option<String> {
        let name = id(name.to_owned());
        self.act(cx, |window, _| {
            let found = window.try_find(name)?;
            Some(found.label()?.to_string())
        })
    }

    async fn wait_says(&self, cx: &mut TestAppContext, name: &str, text: &str) {
        let name = id(name.to_owned());
        self.wait(cx, |window, _| {
            let found = window.try_find(name.clone());
            found.is_some_and(|found| found.label().is_some_and(|label| label == text))
        })
        .await;
    }

    fn type_into(&self, cx: &mut TestAppContext, field: &'static str, text: &str) {
        self.act(cx, |window, cx| {
            window.click(field, cx);
            window.press(primary!("a"), cx);
            window.press("backspace", cx);
            if !text.is_empty() {
                window.input(text, cx);
            }
        });
    }

    fn value(&self, cx: &mut TestAppContext, field: &'static str) -> String {
        self.act(cx, |window, _| {
            window.find(field).value().unwrap_or_default().to_string()
        })
    }

    fn place_of(&self, cx: &mut TestAppContext, name: &str) -> Bounds<Pixels> {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.find(name).bounds())
    }

    fn is_lit(&self, cx: &mut TestAppContext, name: &str) -> bool {
        !self.selected(cx, &[name]).is_empty()
    }

    async fn open_history(cx: &mut TestAppContext, repo: &TestRepo) -> Self {
        let ui = Self::repo(cx, repo, false).await;
        ui.press(cx, primary!("2"));
        ui.wait_for(cx, "history-bar").await;
        ui
    }
}

fn by(repo: &TestRepo, name: &str, email: &str, path: &str, message: &str) -> String {
    repo.write(path, message);
    repo.git(&["add", "-A"]);
    let author = format!("--author={name} <{email}>");
    repo.git(&["commit", "-q", "-m", message, &author]);
    repo.git(&["rev-parse", "HEAD"])
}

/// Ada with two addresses, two people called Bob, and the user.
fn crowded() -> (TestRepo, Vec<String>) {
    let repo = TestRepo::new();
    repo.git(&["config", "user.email", "me@example.com"]);
    repo.write(".mailmap", "Ada <ada@example.com> <ada@old.example>\n");
    let commits = vec![
        by(&repo, "Ada", "ada@example.com", "src/graph/lane.rs", "Draw lanes"),
        by(&repo, "Ada L", "ada@old.example", "src/main.rs", "Start"),
        by(&repo, "Ada", "ada@example.com", "README.md", "Explain"),
        by(&repo, "Bob", "bob@one.example", "docs/a.md", "First note"),
        by(&repo, "Bob", "bob@two.example", "docs/b.md", "Second note"),
        by(&repo, "Me", "me@example.com", "src/graph.rs", "My note"),
    ];
    (repo, commits)
}

#[gpui_kit::test]
async fn the_sidebar_folds_away_and_comes_back_from_every_page(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, "refs/heads/main").await;
    let list = ui.place_of(cx, "history-view");
    ui.click(cx, "toggle-sidebar");
    ui.wait_gone(cx, "sidebar").await;
    ui.settle(cx).await;
    assert!(ui.place_of(cx, "history-view").size.width > list.size.width + px(150.));
    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        saved.sidebar_hidden
    })
    .await;

    // The page of changes has no button of its own
    ui.press(cx, primary!("1"));
    ui.wait_for(cx, "unstaged:one.txt").await;
    assert!(!ui.shows(cx, "sidebar"));
    ui.click(cx, "toggle-sidebar");
    ui.wait_for(cx, "sidebar").await;
    ui.settle(cx).await;
    assert!(!ui.shows(cx, "toggle-sidebar"), "it is there to be seen");
    // The keyboard does not stay in what nobody sees
    ui.wait_visible(cx, "refs/heads/main").await;
    ui.click(cx, "refs/heads/main");
    let key = if cfg!(target_os = "macos") {
        "ctrl-cmd-s"
    } else {
        "f9"
    };
    ui.press(cx, key);
    ui.wait_gone(cx, "sidebar").await;
    ui.act(cx, |window, cx| assert!(window.focused(cx).is_some()));
    // What happens in the sidebar brings it back
    ui.perform(cx, &registry::LOCATE_BRANCH);
    ui.wait_for(cx, "refs/heads/main").await;
    assert!(ui.is_focused(cx, "sidebar"));
    assert!(!cx.update(|cx| settings(cx).sidebar_hidden));
}

#[gpui_kit::test]
async fn the_page_is_named_with_its_number_of_commits(cx: &mut TestAppContext) {
    let (repo, _) = crowded();
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_says(cx, "history-count", "Commits listed: 6").await;
    // A filter says itself how many it found
    ui.type_into(cx, "history-search", "note");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 3")
        .await;
    assert_eq!(
        ui.find_label(cx, "history-count").as_deref(),
        Some("Commits listed: 6")
    );
}

#[gpui_kit::test]
async fn operations_say_why_they_are_not_possible(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "1\n", "One");
    let ui = Ui::open_history(cx, &repo).await;
    let is_off = |cx: &mut TestAppContext, name: &str| {
        let name = id(format!("operation:{name}"));
        ui.act(cx, |window, _| window.find(name).disabled() == Some(true))
    };
    ui.wait(cx, |window, _| {
        window.find("operation:branch.create").disabled() != Some(true)
    })
    .await;
    assert!(is_off(cx, "changes.discard_all") && is_off(cx, "repository.stash"));
    assert!(!is_off(cx, "branch.integrate") && !is_off(cx, "tag.create"));

    repo.write("a", "2\n");
    repo.write("new", "new\n");
    repo.git(&["add", "a"]);
    repo.write("a", "3\n");
    ui.press(cx, primary!("r"));
    ui.wait(cx, |window, _| {
        window.find("operation:changes.discard_all").disabled() != Some(true)
    })
    .await;
    assert!(!is_off(cx, "repository.stash"));
    ui.click(cx, "operation:changes.discard_all");
    // Staged, unstaged and new, after a look at what goes
    ui.wait_for(cx, "ok").await;
    assert_eq!(repo.read("a"), "3\n");
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| repo.git(&["status", "--porcelain"]).is_empty())
        .await;
    ui.wait(cx, |window, _| {
        window.find("operation:changes.discard_all").disabled() == Some(true)
    })
    .await;
    ui.wait(cx, |window, _| window.find("undo").disabled() != Some(true))
        .await;
    ui.perform(cx, &registry::UNDO);
    ui.wait(cx, |_, _| repo.git(&["status", "--porcelain"]) == "MM a\n?? new")
        .await;
    assert_eq!(repo.read("a"), "3\n");

    ui.click(cx, "operation:branch.create");
    ui.wait_for(cx, "prompt-submit").await;
}

#[gpui_kit::test]
async fn authors_are_counted_united_and_filter_the_list(cx: &mut TestAppContext) {
    let (repo, ids) = crowded();
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_says(cx, "author:ada@example.com", "Ada, commits: 3")
        .await;
    ui.wait_says(cx, "author:me", "Me, commits: 1").await;
    assert!(ui.shows(cx, "author:bob@one.example") && ui.shows(cx, "author:bob@two.example"));
    assert!(ui.is_lit(cx, "author:all"));

    ui.click(cx, "author:ada@example.com");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 3")
        .await;
    assert!(ui.is_lit(cx, "author:ada@example.com") && !ui.is_lit(cx, "author:all"));
    assert!(ui.shows(cx, &ids[1]) && !ui.shows(cx, &ids[3]));
    // The filter and what is saved know about it
    let summary = ui.find_label(cx, "filter-summary").unwrap();
    assert!(summary.contains("ada@old.example"), "{summary}");
    ui.click(cx, "author:bob@two.example");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 1")
        .await;
    assert!(ui.shows(cx, &ids[4]));
    // Once more lets go of it
    ui.click(cx, "author:bob@two.example");
    ui.wait_gone(cx, "filter-summary").await;
    ui.wait_for(cx, &ids[0]).await;
    assert!(ui.is_lit(cx, "author:all"));
}

#[gpui_kit::test]
async fn typed_authors_and_buttons_are_one_condition(cx: &mut TestAppContext) {
    let (repo, _) = crowded();
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, "author:ada@example.com").await;
    ui.type_into(cx, "history-search", "note author:bob");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 2")
        .await;
    let bobs = ["author:bob@one.example", "author:bob@two.example"];
    assert_eq!(ui.selected(cx, &bobs), bobs);
    // A button takes the place of what was typed, and the words stay
    ui.click(cx, "author:me");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 1")
        .await;
    assert_eq!(ui.value(cx, "history-search"), "note");
    assert_eq!(ui.selected(cx, &bobs), Vec::<String>::new());
    assert!(ui.is_lit(cx, "author:me"));
    ui.click(cx, "author:all");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 3")
        .await;
}

#[gpui_kit::test]
async fn authors_belong_to_the_branches_that_are_listed(cx: &mut TestAppContext) {
    let (repo, _) = crowded();
    repo.git(&["checkout", "-q", "-b", "side"]);
    by(&repo, "Zoe", "zoe@example.com", "z", "Aside");
    repo.git(&["checkout", "-q", "main"]);
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, "author:zoe@example.com").await;
    ui.click(cx, "scope-current");
    ui.wait_gone(cx, "author:zoe@example.com").await;
    ui.wait_for(cx, "author:ada@example.com").await;
    ui.click(cx, "scope-current");
    ui.wait_for(cx, "author:zoe@example.com").await;
}

#[gpui_kit::test]
async fn everybody_can_be_found_when_there_are_many(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let mut input = String::new();
    for ix in 0..60 {
        input.push_str(&format!(
            "commit refs/heads/main\nauthor Person {ix:02} <p{ix:02}@example.com> {time} +0000\n\
             committer A <a@example.com> {time} +0000\ndata 1\nx\n\n",
            time = 1_700_000_000 + ix
        ));
    }
    let git: Git = repo.repo.git().args(["fast-import", "--quiet", "--force"]);
    git.stdin(input).run().unwrap();
    repo.git(&["reset", "-q", "--hard"]);
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, "people-more").await;
    let shown = (0..60)
        .filter(|ix| ui.shows(cx, &format!("author:p{ix:02}@example.com")))
        .count();
    assert!((1..20).contains(&shown), "{shown}");
    ui.click(cx, "people-more");
    ui.wait_for(cx, "people-list").await;
    // The field has the keyboard already
    ui.act(cx, |window, cx| window.input("person 57", cx));
    ui.wait_gone(cx, "person:p00@example.com").await;
    ui.wait_for(cx, "person:p57@example.com").await;
    ui.press(cx, "enter");
    ui.wait_gone(cx, "people-list").await;
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 1")
        .await;
    // It is in sight now, although others have as many commits
    assert!(ui.is_lit(cx, "author:p57@example.com"));
}

#[gpui_kit::test]
async fn a_path_filters_and_existing_ones_are_offered(cx: &mut TestAppContext) {
    let (repo, ids) = crowded();
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, &ids[0]).await;
    ui.type_into(cx, "history-path", "src/gr");
    ui.wait_for(cx, "path:src/graph/").await;
    assert!(ui.shows(cx, "path:src/graph.rs"));
    ui.press(cx, "down");
    ui.press(cx, "enter");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 1")
        .await;
    assert_eq!(ui.value(cx, "history-path"), "src/graph/");
    assert!(!ui.shows(cx, "path:src/graph/"));
    assert!(
        ui.find_label(cx, "filter-summary")
            .unwrap()
            .contains("src/graph/")
    );

    // Typed elsewhere it is the same path
    ui.type_into(cx, "history-path", "");
    ui.wait_gone(cx, "filter-summary").await;
    ui.type_into(cx, "history-search", "path:docs");
    ui.press(cx, "enter");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 2")
        .await;
    assert_eq!(ui.value(cx, "history-path"), "docs");
    ui.type_into(cx, "history-path", "./src/");
    ui.press(cx, "enter");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 3")
        .await;
    assert_eq!(ui.value(cx, "history-search"), "");
    assert_eq!(ui.value(cx, "history-path"), "src/");
}

#[gpui_kit::test]
async fn going_to_a_commit_hides_nothing(cx: &mut TestAppContext) {
    let (repo, ids) = crowded();
    repo.git(&["tag", "v1.0", &ids[1]]);
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, &ids[0]).await;
    let count = |cx: &mut TestAppContext| ids.iter().filter(|id| ui.shows(cx, id)).count();
    ui.type_into(cx, "history-jump", "v1.0");
    ui.press(cx, "enter");
    ui.wait_says(cx, "jump-place", "1/1").await;
    assert!(ui.is_lit(cx, &ids[1]));
    assert_eq!(count(cx), 6);

    // Several matches, back and forth and around the end
    ui.type_into(cx, "history-jump", "note");
    ui.press(cx, "enter");
    ui.wait_says(cx, "jump-place", "1/3").await;
    assert!(ui.is_lit(cx, &ids[5]));
    ui.press(cx, "enter");
    assert!(ui.is_lit(cx, &ids[4]));
    ui.press(cx, "down");
    assert!(ui.is_lit(cx, &ids[3]));
    ui.click(cx, "jump-next");
    assert!(ui.is_lit(cx, &ids[5]));
    ui.press(cx, "shift-enter");
    assert_eq!(ui.find_label(cx, "jump-place").as_deref(), Some("3/3"));

    ui.type_into(cx, "history-jump", &ids[0][..7]);
    ui.press(cx, "enter");
    ui.wait(cx, |window, _| {
        window.find(id(ids[0].clone())).selected() == Some(true)
    })
    .await;
    ui.type_into(cx, "history-jump", "nowhere to be found");
    ui.press(cx, "enter");
    ui.wait_for(cx, "jump-status").await;
    assert!(
        ui.find_label(cx, "jump-status")
            .unwrap()
            .starts_with("Nothing found")
    );
    assert_eq!(count(cx), 6);
    ui.press(cx, "escape");
    ui.wait_gone(cx, "jump-status").await;
}

#[gpui_kit::test]
async fn going_to_a_commit_respects_the_filter_unless_it_is_named(cx: &mut TestAppContext) {
    let (repo, ids) = crowded();
    repo.git(&["checkout", "-q", "-b", "side"]);
    let aside = by(&repo, "Zoe", "zoe@example.com", "z", "Aside");
    repo.git(&["checkout", "-q", "main"]);
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, "author:ada@example.com").await;
    ui.click(cx, "author:ada@example.com");
    ui.wait(cx, |window, _| label(window, "search-status") == "Found: 3")
        .await;
    ui.type_into(cx, "history-jump", "note");
    ui.press(cx, "enter");
    ui.wait_for(cx, "jump-status").await;
    assert!(ui.find_label(cx, "jump-status").unwrap().contains("filter hides"));
    assert!(ui.shows(cx, "filter-summary"));
    // A commit that is named has to be seen
    ui.type_into(cx, "history-jump", &ids[4]);
    ui.press(cx, "enter");
    ui.wait_gone(cx, "filter-summary").await;
    ui.wait(cx, |window, _| {
        window.find(id(ids[4].clone())).selected() == Some(true)
    })
    .await;

    // So does a branch that is not among those listed
    ui.click(cx, "scope-current");
    ui.wait_gone(cx, &aside).await;
    ui.type_into(cx, "history-jump", "side");
    ui.press(cx, "enter");
    ui.wait_for(cx, &aside).await;
    ui.act(cx, |_, cx| {
        let state = ui.shell.read(cx).workspace().unwrap().read(cx).state.clone();
        assert_eq!(state.read(cx).scope().refs, ScopeRefs::All);
    });
}

#[gpui_kit::test]
async fn both_rows_fit_whatever_the_size(cx: &mut TestAppContext) {
    let (repo, _) = crowded();
    repo.git(&["branch", "-m", "feature/someone/20261229-a-long-branch-name"]);
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, "author:me").await;
    let parts = [
        "toggle-sidebar",
        "history-title",
        "history-count",
        "history-scope",
        "scope-current",
        "history-search",
        "search-status",
        "search-content",
        "filter",
        "history-layout",
        "operation:branch.create",
        "operation:changes.discard_all",
        "history-more",
        "detail-below",
        "detail-hidden",
    ];
    let second = [
        "author:all",
        "author:me",
        "author:ada@example.com",
        "author:bob@one.example",
        "author:bob@two.example",
        "people-more",
        "history-path",
        "history-jump",
    ];
    let mut check = |width: f32, size: f32, language: &str, sidebar: f32| {
        let situation = format!("{language} {size} in {width} beside {sidebar}");
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(width), px(560.)));
        ui.act(cx, |_, cx| {
            update_settings(cx, |settings| {
                settings.language = Some(language.into());
                settings.sidebar_width = sidebar;
            });
            Theme::update(cx, |theme| theme.font_size = px(size));
        });
        for _ in 0..3 {
            ui.act(cx, |_, _| {});
        }
        for row in [&parts[..], &second[..]] {
            let mut end = px(0.);
            for part in row {
                let bounds = ui.act(cx, |window, _| window.try_find(*part).map(|part| part.bounds()));
                let Some(bounds) = bounds else {
                    continue;
                };
                assert!(bounds.left() >= end, "{situation}: {part} {bounds:?} {end:?}");
                assert!(bounds.size.width > px(12.), "{situation}: {part} {bounds:?}");
                end = bounds.right();
            }
            assert!(end <= px(width), "{situation}: {end:?}");
        }
        assert!(
            ui.shows(cx, "author:me") && ui.shows(cx, "history-jump"),
            "{situation}"
        );
        (ui.shows(cx, "history-more"), ui.shows(cx, "operation:tag.create"))
    };
    for language in ["en", "zh-Hans", "ja"] {
        for sidebar in [220., 420.] {
            assert_eq!(check(880., 16., language, sidebar), (true, false));
        }
        assert_eq!(check(1800., 16., language, 220.), (false, true));
        check(1200., 20., language, 220.);
    }
    // With a search and an open list of places on the right
    ui.place_detail(cx, DetailPlace::Right);
    ui.click(cx, "author:me");
    ui.settle(cx).await;
    let mut widths = Vec::new();
    for name in ["history-search", "search-status", "detail-hidden"] {
        widths.push(ui.place_of(cx, name));
    }
    assert!(widths[0].right() <= widths[1].left() && widths[1].right() <= widths[2].left());
    ui.act(cx, |window, cx| {
        perform(&registry::TOGGLE_SIDEBAR, None, window, cx)
    });
}

#[gpui_kit::test]
async fn going_on_finds_the_next_match_after_the_history_has_changed(cx: &mut TestAppContext) {
    let (repo, ids) = crowded();
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, &ids[0]).await;
    ui.type_into(cx, "history-jump", "note");
    ui.press(cx, "enter");
    ui.wait_says(cx, "jump-place", "1/3").await;
    assert!(ui.is_lit(cx, &ids[5]));
    let late = by(&repo, "Zoe", "zoe@example.com", "z", "Later");
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, &late).await;
    ui.click(cx, "jump-next");
    ui.wait_says(cx, "jump-place", "2/3").await;
    assert!(ui.is_lit(cx, &ids[4]));
    ui.click(cx, "jump-previous");
    assert!(ui.is_lit(cx, &ids[5]));
}

#[gpui_kit::test]
async fn going_to_a_commit_waits_for_the_history_before_it_lists_other_branches(cx: &mut TestAppContext) {
    let (repo, ids) = crowded();
    repo.git(&["checkout", "-q", "-b", "side"]);
    let aside = by(&repo, "Zoe", "zoe@example.com", "z", "Aside");
    repo.git(&["checkout", "-q", "main"]);
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, &aside).await;
    ui.click(cx, "scope-current");
    ui.wait_gone(cx, &aside).await;
    ui.wait_for(cx, &ids[0]).await;
    cx.run_until_parked();
    let state = ui.act(cx, |_, cx| {
        ui.shell.read(cx).workspace().unwrap().read(cx).state.clone()
    });
    // More may still come, for all anybody knows
    ui.act(cx, |_, cx| {
        state.update(cx, |state, _| {
            state.history.begin();
        });
    });
    ui.type_into(cx, "history-jump", "side");
    ui.press(cx, "enter");
    ui.wait(cx, |window, _| {
        let status = window.try_find("jump-status");
        status.is_some_and(|status| status.label().is_some_and(|label| label.contains("side")))
    })
    .await;
    assert_eq!(
        cx.update(|cx| state.read(cx).scope().refs.clone()),
        ScopeRefs::Current
    );
    // Now it is known that the branch is none of them
    ui.act(cx, |_, cx| {
        state.update(cx, |state, cx| state.reload_scope(cx));
    });
    ui.wait_for(cx, &aside).await;
    assert_eq!(
        cx.update(|cx| state.read(cx).scope().refs.clone()),
        ScopeRefs::All
    );
}

#[gpui_kit::test]
async fn typing_an_author_compares_people_in_the_background(cx: &mut TestAppContext) {
    let (repo, _) = crowded();
    let ui = Ui::open_history(cx, &repo).await;
    ui.wait_for(cx, "author:bob@one.example").await;
    ui.type_into(cx, "history-search", "author:bob@one");
    assert!(!ui.is_lit(cx, "author:bob@one.example"));
    ui.wait(cx, |window, _| {
        let chip = window.find("author:bob@one.example");
        chip.selected() == Some(true)
    })
    .await;
    assert!(!ui.is_lit(cx, "author:bob@two.example"));
}
