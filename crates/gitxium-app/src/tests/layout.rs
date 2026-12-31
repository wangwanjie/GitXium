//! What has to stay visible in the smallest window, with long names and with large text.

use gpui_kit::component::Theme;

use super::*;
use crate::actions::{registry, target::Object};

/// The smallest window the application allows.
fn smallest(ui: &Ui, cx: &mut TestAppContext) {
    cx.simulate_window_resize(ui.handle, gpui_kit::size(px(880.), px(560.)));
}

/// Left and right edge.
fn span(ui: &Ui, cx: &mut TestAppContext, name: &str) -> (f32, f32) {
    let name = id(name.to_owned());
    ui.act(cx, |window, _| {
        let bounds = window.find(name).bounds();
        (f32::from(bounds.left()), f32::from(bounds.right()))
    })
}

#[gpui_kit::test]
async fn a_row_of_the_history_keeps_its_subject_and_date(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let commit = repo.commit("one.txt", "1\n", "A subject that is worth reading");
    for name in ["feature/one-long-name", "feature/two-long-name", "feature/three"] {
        repo.git(&["branch", name]);
    }
    let ui = Ui::repo(cx, &repo, false).await;
    smallest(&ui, cx);
    ui.perform(cx, &registry::SHOW_HISTORY);
    ui.wait_for(cx, &commit).await;
    let (_, end) = span(&ui, cx, &commit);
    let row = id(commit);
    let row_name = row.clone();
    let (subject, time) = ui.act(cx, |window, _| {
        let row = window.within(row);
        (
            row.find("commit-subject").bounds(),
            row.find("commit-time").bounds(),
        )
    });
    assert!(subject.size.width > px(30.), "{subject:?}");
    let names = ui.act(cx, |window, _| {
        let row = window.within(row_name);
        let badge = row.try_find("badge:refs/heads/feature/one-long-name");
        badge.map(|badge| badge.bounds())
    });
    assert!(
        names.is_some_and(|badge| badge.right() < subject.left()),
        "{names:?}"
    );
    assert!(f32::from(time.right()) <= end, "{time:?} ends after {end}");
}

#[gpui_kit::test]
async fn the_commit_button_fits_with_large_text(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "commit").await;
    ui.act(cx, |_, cx| Theme::update(cx, |theme| theme.font_size = px(21.)));
    smallest(&ui, cx);
    let (_, end) = span(&ui, cx, "commit");
    let (diff, _) = span(&ui, cx, "diff-lines");
    assert!(end <= diff, "the button ends at {end}, the list at {diff}");
}

#[gpui_kit::test]
async fn whole_file_choices_of_a_conflict_fit(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("note.txt", "base\n", "Base");
    repo.git(&["checkout", "-q", "-b", "other"]);
    let long = "A subject that is much longer than the narrow page beside the two lists can show";
    repo.commit("note.txt", "theirs\n", long);
    repo.git(&["checkout", "-q", "main"]);
    repo.commit("note.txt", "ours\n", "Ours");
    assert!(repo.repo.merge("other", Default::default()).is_err());
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "take-theirs").await;
    smallest(&ui, cx);
    let (_, end) = span(&ui, cx, "take-theirs");
    assert!(end <= 880., "{end}");
}

#[gpui_kit::test]
async fn the_number_of_chosen_files_stays_on_one_line(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, true).await;
    ui.wait_for(cx, "include-all").await;
    smallest(&ui, cx);
    let height = ui.act(cx, |window, _| window.find("include-all").bounds().size.height);
    assert!(height < px(30.), "{height:?}");
}

#[gpui_kit::test]
async fn the_palette_marks_the_best_hit_while_typing(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.press(cx, primary!("k"));
    for letter in ["f", "i", "l", "t", "e", "r"] {
        ui.act(cx, |window, cx| window.input(letter, cx));
    }
    // “Filter history” comes before “Find…”, which only has “filter” among its aliases
    let first = ui.act(cx, |window, _| {
        let row = window.find(gpui_kit::component::IndexPath::new(0));
        (row.label().map(str::to_owned), row.selected())
    });
    assert_eq!(first, (Some("Filter history".into()), Some(true)));
}

#[gpui_kit::test]
async fn the_palette_lists_what_works_first(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, Vec::new(), |_| {}).await;
    ui.wait_for(cx, "home-open").await;
    ui.press(cx, primary!("k"));
    let usable = ui.act(cx, |window, _| {
        use gpui_kit::component::IndexPath;
        (0..8usize)
            .filter_map(|row| Some(window.try_find(IndexPath::new(row))?.disabled() != Some(true)))
            .collect::<Vec<_>>()
    });
    assert!(
        usable.len() > 4 && usable[..4].iter().all(|usable| *usable),
        "{usable:?}"
    );
}

#[gpui_kit::test]
async fn committing_nothing_says_why(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "commit").await;
    ui.type_message(cx, "A message");
    ui.press(cx, primary!("enter"));
    assert_eq!(ui.refusal(cx), "Nothing is staged");
    assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "Second");
}

#[gpui_kit::test]
async fn comparing_without_a_base_has_a_whole_name(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    let commit = Object::Commit(repo.git(&["rev-parse", "HEAD"]));
    let label = ui.act(cx, |_, cx| {
        let shell = ui.shell.read(cx);
        registry::COMPARE_COMMIT.label_for(Some(&commit), &shell.scene(cx))
    });
    assert_eq!(label, "Compare a commit with the base");
}

#[gpui_kit::test]
async fn long_branch_names_use_the_width_of_the_window(cx: &mut TestAppContext) {
    let branch = "feature/someone/20261229-a-long-branch-name";
    let repo = TestRepo::new();
    let commit = repo.commit("one.txt", "1\n", "Short");
    repo.git(&["branch", "-m", branch]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.perform(cx, &registry::SHOW_HISTORY);
    ui.wait_for(cx, &commit).await;
    let badge = format!("badge:refs/heads/{branch}");
    let mut measure = |width: f32| {
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(width), px(700.)));
        let row = id(commit.clone());
        let badge = badge.clone();
        ui.act(cx, |window, _| {
            let button = window.find("branch").bounds();
            assert!(button.right() <= window.find("undo").bounds().left());
            let badge = window.within(row).find(id(badge)).bounds();
            (button.size.width, badge.size.width)
        })
    };
    let (small, wide, wider) = (measure(880.), measure(1800.), measure(2400.));
    assert_eq!(wide, wider, "both are whole");
    assert!(wide.0 >= small.0 && wide.1 > small.1, "{small:?} {wide:?}");
    // More than the 11 rems that cut such a name before
    assert!(wide.1 > px(200.), "{wide:?}");
}

#[gpui_kit::test]
async fn the_lists_beside_a_dialog_scroll_with_large_text(cx: &mut TestAppContext) {
    let repo = changed_repo();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.act(cx, |_, cx| Theme::update(cx, |theme| theme.font_size = px(24.)));
    smallest(&ui, cx);
    let bottoms = |cx: &mut TestAppContext, list: &'static str, entry: gpui_kit::ElementId| {
        ui.act(cx, |window, _| {
            let (list, entry) = (window.find(list).bounds(), window.find(entry).bounds());
            (f32::from(entry.bottom()), f32::from(list.bottom()))
        })
    };
    let wheel = |cx: &mut TestAppContext, list: &'static str| {
        ui.act(cx, |window, cx| {
            window.scroll(list, ScrollDelta::Pixels(point(px(0.), px(-5000.))), cx);
        });
    };

    ui.perform(cx, &registry::SETTINGS);
    ui.wait_for(cx, "settings-sections").await;
    let last = || gpui_kit::ElementId::from("settings-tools");
    let (entry, list) = bottoms(cx, "settings-sections", last());
    assert!(list < 560. && entry > list, "{entry} {list}");
    wheel(cx, "settings-sections");
    let (entry, list) = bottoms(cx, "settings-sections", last());
    assert!(entry <= list + 0.5, "{entry} {list}");
    ui.press(cx, "escape");
    ui.wait_gone(cx, "settings-sections").await;

    ui.perform(cx, &registry::GUIDE);
    ui.wait_for(cx, "guide-steps").await;
    let last = || gpui_kit::ElementId::from(("guide-step", 9usize));
    let (entry, list) = bottoms(cx, "guide-steps", last());
    assert!(list < 560. && entry > list, "{entry} {list}");
    // Going on by keyboard keeps the step in view
    for _ in 0..9 {
        ui.press(cx, "right");
    }
    let (entry, list) = bottoms(cx, "guide-steps", last());
    assert!(entry <= list + 0.5, "{entry} {list}");
}

#[gpui_kit::test]
async fn the_pages_of_simple_mode_give_way_to_the_buttons_beside_them(cx: &mut TestAppContext) {
    let repo = changed_repo();
    repo.git(&["branch", "-m", "feature/someone/20261229-a-long-branch-name"]);
    let ui = Ui::repo(cx, &repo, true).await;
    smallest(&ui, cx);
    for size in [16., 21.] {
        for language in ["en", "zh-Hans", "ja"] {
            ui.act(cx, |_, cx| {
                update_settings(cx, |settings| settings.language = Some(language.into()));
                Theme::update(cx, |theme| theme.font_size = px(size));
            });
            let (_, end) = span(&ui, cx, "redo");
            assert!(end <= 880., "{language} at {size}: {end}");
            let (left, right) = span(&ui, cx, "toolbar-center");
            assert!(right - left > 90., "{language} at {size}: {left} {right}");
        }
    }
}
