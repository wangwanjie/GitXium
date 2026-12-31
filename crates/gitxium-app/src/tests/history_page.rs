//! The history with its details and a diff on one page: where they are, what the keys do, and how it all moves.

use gpui_kit::Bounds;

use super::{preview::label, *};
use crate::{actions::registry, desktop::Motion, state::history_layout::DetailPlace};

impl Ui {
    pub(super) fn place_detail(&self, cx: &mut TestAppContext, place: DetailPlace) {
        self.act(cx, |_, cx| {
            update_settings(cx, |settings| settings.history.detail = place);
        });
    }

    pub(super) fn area(&self, cx: &mut TestAppContext, name: &str) -> Bounds<gpui_kit::Pixels> {
        let name = id(name.to_owned());
        self.act(cx, |window, _| window.find(name).bounds())
    }

    /// Commit and path of the diff on screen.
    pub(super) fn on_show(&self, cx: &mut TestAppContext) -> Option<(String, String)> {
        self.act(cx, |_, cx| shown(self, cx))
    }

    pub(super) async fn wait_diff(&self, cx: &mut TestAppContext, commit: &str, path: &str) {
        let wanted = Some((commit.to_owned(), path.to_owned()));
        self.wait(cx, |_, cx| shown(self, cx) == wanted).await;
    }

    /// The highlighted files of the commit on show.
    fn lit_files(&self, cx: &mut TestAppContext) -> Vec<usize> {
        self.act(cx, |window, _| {
            let is_lit = |ix: &usize| {
                let row = window.try_find(("commit-file-row", *ix));
                row.and_then(|row| row.selected()) == Some(true)
            };
            (0..8).filter(is_lit).collect()
        })
    }

    pub(super) fn press_all(&self, cx: &mut TestAppContext, keys: &[&str]) {
        for key in keys {
            self.press(cx, key);
        }
    }
}

fn shown(ui: &Ui, cx: &App) -> Option<(String, String)> {
    let workspace = ui.shell.read(cx).workspace()?;
    let diff = workspace.read(cx).shown_diff(cx)?;
    let target = diff.read(cx).target()?.clone();
    match target.source {
        gitxium_core::model::DiffSource::Commit { id } => Some((id, target.path)),
        _ => None,
    }
}

/// Commits, latest last: three files, no file, and one file.
fn varied() -> (TestRepo, [String; 3]) {
    let repo = TestRepo::new();
    for name in ["a", "b", "c"] {
        repo.write(name, "new\n");
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Three files"]);
    let three = repo.git(&["rev-parse", "HEAD"]);
    repo.git(&["commit", "-q", "--allow-empty", "-m", "Nothing"]);
    let nothing = repo.git(&["rev-parse", "HEAD"]);
    let one = repo.commit("d", "d\n", "One file");
    (repo, [three, nothing, one])
}

pub(super) async fn open(cx: &mut TestAppContext, repo: &TestRepo, motion: Motion) -> Ui {
    let ui = Ui::open(cx, vec![repo.path().to_owned()], |settings| {
        settings.simple = false;
        settings.desktop.motion = motion;
    })
    .await;
    ui.wait_for(cx, "workspace").await;
    ui.press(cx, primary!("2"));
    ui.wait_for(cx, "history-list").await;
    ui
}

#[gpui_kit::test]
async fn the_details_are_moved_with_the_switch_and_stay_there(cx: &mut TestAppContext) {
    let (repo, [.., one]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &one, "d").await;
    let places = ["detail-below", "detail-right", "detail-hidden"];
    assert_eq!(ui.selected(cx, &places), ["detail-below"]);
    let switch = ui.area(cx, "detail-right");
    let (list, detail, files) = (
        ui.area(cx, "history-list"),
        ui.area(cx, "history-detail"),
        ui.area(cx, "commit-files-list"),
    );
    assert!(list.bottom() <= detail.top() + px(1.), "{list:?} {detail:?}");
    let diff = ui.area(cx, "edge-info-width");
    assert!(files.right() <= diff.right() && diff.right() < detail.right());

    ui.click(cx, "detail-right");
    assert_eq!(ui.selected(cx, &places), ["detail-right"]);
    let (list, detail) = (ui.area(cx, "history-list"), ui.area(cx, "history-detail"));
    assert!(list.right() <= detail.left() + px(1.), "{list:?} {detail:?}");
    let edge = ui.area(cx, "edge-info-height");
    assert!(ui.area(cx, "commit-files-list").bottom() <= edge.bottom());
    // It does not run away from the pointer
    assert_eq!(ui.area(cx, "detail-right"), switch);
    assert_eq!(ui.on_show(cx), Some((one.clone(), "d".into())));

    ui.click(cx, "detail-hidden");
    assert!(!ui.shows(cx, "history-detail") && !ui.shows(cx, "commit-files-list"));
    assert!(ui.shows(cx, &one), "the list is still there");
    // Nobody sees a diff, so no command may act on one
    ui.wait(cx, |_, cx| shown(&ui, cx).is_none()).await;
    let file = ui.config.path().join("settings.json");
    ui.wait(cx, |_, _| {
        let saved: Settings = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        saved.history.detail == DetailPlace::Hidden
    })
    .await;
    ui.click(cx, "detail-below");
    ui.wait_diff(cx, &one, "d").await;
}

#[gpui_kit::test]
async fn panels_slide_and_go_on_from_where_they_are(cx: &mut TestAppContext) {
    let (repo, [.., one]) = varied();
    let ui = open(cx, &repo, Motion::Full).await;
    ui.wait_diff(cx, &one, "d").await;
    let pass = |cx: &mut TestAppContext, millis: u64| {
        cx.executor().advance_clock(Duration::from_millis(millis));
        ui.act(cx, |_, _| {});
    };
    pass(cx, 500);
    let below = ui.area(cx, "history-list").bottom();
    ui.click(cx, "detail-right");
    pass(cx, 60);
    let width = |cx: &mut TestAppContext| ui.area(cx, "history-list").size.width;
    let (early, list) = (width(cx), ui.area(cx, "history-list").bottom());
    assert!(list > below, "the panel below is on its way out");
    pass(cx, 60);
    let later = width(cx);
    assert!(later < early, "{later:?} {early:?}");
    // Changed again halfway: it turns around without a jump
    ui.click(cx, "detail-hidden");
    let turned = width(cx);
    assert!((turned - later).abs() < px(40.), "{later:?} {turned:?}");
    pass(cx, 60);
    assert!(width(cx) > turned);
    pass(cx, 500);
    assert!(!ui.shows(cx, "history-detail"));

    // Without animations it is there at once
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| settings.desktop.motion = Motion::Reduced);
    });
    ui.click(cx, "detail-right");
    let there = width(cx);
    pass(cx, 500);
    assert_eq!(width(cx), there);
}

#[gpui_kit::test]
async fn the_first_file_of_every_commit_is_shown(cx: &mut TestAppContext) {
    let (repo, [three, nothing, one]) = varied();
    repo.git(&["checkout", "-qb", "side", &three]);
    repo.commit("side", "s\n", "On the side");
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["merge", "-q", "--no-ff", "-m", "Merge side", "side"]);
    let merge = repo.git(&["rev-parse", "HEAD"]);
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &merge, "side").await;
    ui.click(cx, &three);
    ui.wait_diff(cx, &three, "a").await;
    assert_eq!(ui.lit_files(cx), [0]);
    ui.click(cx, &nothing);
    ui.wait_for(cx, "no-files").await;
    assert_eq!(ui.on_show(cx), None);
    // There is nothing to go to
    ui.press_all(cx, &["enter", "down"]);
    ui.wait_diff(cx, &three, "a").await;
    ui.click(cx, &one);
    ui.wait_diff(cx, &one, "d").await;
    assert!(ui.shows(cx, &one) && ui.shows(cx, &three));
}

#[gpui_kit::test]
async fn arrow_keys_show_file_after_file(cx: &mut TestAppContext) {
    let (repo, [three, ..]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_for(cx, &three).await;
    ui.click(cx, &three);
    ui.wait_diff(cx, &three, "a").await;
    // On from the list to the files
    ui.press(cx, "enter");
    assert!(ui.is_focused(cx, "commit-files-list"));
    for (key, path, row) in [
        ("down", "b", 1),
        ("down", "c", 2),
        ("down", "c", 2),
        ("up", "b", 1),
    ] {
        ui.press(cx, key);
        ui.wait_diff(cx, &three, path).await;
        assert_eq!(ui.lit_files(cx), [row]);
        assert!(ui.is_focused(cx, "commit-files-list"), "after {key}");
    }
    let selected = id(three.clone());
    assert_eq!(
        ui.act(cx, |window, _| window.find(selected).selected()),
        Some(true),
        "the commit stays"
    );
    // A range is chosen for a command, not to look at
    ui.press(cx, "shift-down");
    cx.executor().advance_clock(Duration::from_millis(500));
    assert_eq!(ui.lit_files(cx), [1, 2]);
    assert_eq!(ui.on_show(cx), Some((three.clone(), "b".into())));
    ui.press(cx, "up");
    ui.wait_diff(cx, &three, "b").await;

    // Into the diff and back to the list, one step at a time
    ui.press(cx, "enter");
    ui.wait(cx, |window, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap();
        let diff = workspace.read(cx).shown_diff(cx).unwrap();
        diff.read(cx).has_focus(window, cx)
    })
    .await;
    ui.press(cx, "escape");
    assert!(ui.is_focused(cx, "history-view"));
    assert!(ui.shows(cx, "history-detail"));
}

#[gpui_kit::test]
async fn only_the_last_diff_of_a_quick_run_is_read(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    let ids: Vec<String> = (0..12)
        .map(|n| repo.commit(&format!("f{n}"), "x\n", &format!("Commit {n}")))
        .collect();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &ids[11], "f11").await;
    ui.click(cx, &ids[11]);
    ui.press_all(cx, &["down"; 11]);
    let mut seen = Vec::new();
    let last = Some((ids[0].clone(), "f0".to_owned()));
    ui.wait(cx, |_, cx| {
        let now = shown(&ui, cx);
        if seen.last() != Some(&now) {
            seen.push(now.clone());
        }
        now == last
    })
    .await;
    assert!(seen.len() <= 2, "{seen:?}");

    // The same for files
    for n in 0..8 {
        repo.write(&format!("many{n}"), "x\n");
    }
    repo.git(&["add", "-A"]);
    repo.git(&["commit", "-qm", "Many"]);
    let many = repo.git(&["rev-parse", "HEAD"]);
    ui.press(cx, primary!("r"));
    ui.wait_for(cx, &many).await;
    ui.click(cx, &many);
    ui.wait_diff(cx, &many, "many0").await;
    ui.press(cx, "enter");
    ui.press_all(cx, &["down"; 7]);
    // Highlighted at once, read when the keys rest
    assert_eq!(ui.lit_files(cx), [7]);
    let path = ui.on_show(cx).unwrap().1;
    assert!(["many0", "many1"].contains(&path.as_str()), "{path}");
    ui.wait_diff(cx, &many, "many7").await;
}

#[gpui_kit::test]
async fn everything_has_a_place_in_the_smallest_window(cx: &mut TestAppContext) {
    let (repo, [three, ..]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_for(cx, &three).await;
    ui.click(cx, &three);
    ui.wait_diff(cx, &three, "a").await;
    ui.act(cx, |_, cx| {
        update_settings(cx, |settings| {
            settings.sidebar_width = 420.;
            settings.detail_width = 5000.;
            settings.history.detail_height = 5000.;
            settings.history.info_width = f32::MAX;
            settings.history.info_height = 5000.;
        });
    });
    for (width, height) in [(880., 560.), (640., 420.)] {
        cx.simulate_window_resize(ui.handle, gpui_kit::size(px(width), px(height)));
        for place in ["detail-below", "detail-right"] {
            ui.click(cx, place);
            ui.act(cx, |_, _| {});
            let (list, detail) = (ui.area(cx, "history-list"), ui.area(cx, "history-detail"));
            assert!(
                list.size.width > px(100.) && list.size.height > px(50.),
                "{place} {list:?}"
            );
            assert!(
                detail.size.width > px(100.) && detail.size.height > px(50.),
                "{place} {detail:?}"
            );
        }
        // The second one is smaller than any window gets by itself
        let switch = ui.area(cx, "detail-hidden");
        assert!(width < 880. || switch.right() <= px(width), "{switch:?}");
    }
}

#[gpui_kit::test]
async fn dragged_edges_stay_where_they_were_put(cx: &mut TestAppContext) {
    let (repo, [.., one]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &one, "d").await;
    let drag = |cx: &mut TestAppContext, edge: &str, x: f32, y: f32| {
        let from = ui.area(cx, edge).center();
        ui.act(cx, |window, cx| window.drag(from, from + point(px(x), px(y)), cx));
        ui.act(cx, |_, _| {});
        let to = ui.area(cx, edge).center();
        ((to.x - from.x).into(), (to.y - from.y).into())
    };
    let near = |moved: (f32, f32), wanted: (f32, f32)| {
        let is_near = (moved.0 - wanted.0).abs() < 3. && (moved.1 - wanted.1).abs() < 3.;
        assert!(is_near, "{moved:?} {wanted:?}");
    };
    near(drag(cx, "edge-below", 0., -60.), (0., -60.));
    near(drag(cx, "edge-info-width", 50., 0.), (50., 0.));
    ui.click(cx, "detail-right");
    near(drag(cx, "edge-right", -70., 0.), (-70., 0.));
    near(drag(cx, "edge-info-height", 0., 40.), (0., 40.));
    let before = ui.act(cx, |_, cx| settings(cx).history.clone());
    assert!((before.detail_height - 440.).abs() < 3., "{before:?}");
    assert!((before.info_width - 430.).abs() < 3., "{before:?}");
    // Never over the list
    drag(cx, "edge-right", -5000., 0.);
    assert!(ui.area(cx, "history-list").size.width > px(200.));
}

#[gpui_kit::test]
async fn without_details_a_diff_covers_the_list_as_before(cx: &mut TestAppContext) {
    let (repo, [three, _, one]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.click(cx, "detail-hidden");
    ui.wait_for(cx, &three).await;
    ui.click(cx, &three);
    // At once, before the files are known
    ui.press(cx, "enter");
    ui.wait_for(cx, "close-diff").await;
    ui.wait_diff(cx, &three, "a").await;
    assert!(!ui.shows(cx, "history-list"));
    ui.press(cx, "down");
    assert_eq!(ui.on_show(cx), Some((three.clone(), "b".into())));
    ui.press(cx, "escape");
    assert!(ui.shows(cx, "history-list") && !ui.shows(cx, "close-diff"));
    ui.press(cx, "enter");
    ui.wait_for(cx, "close-diff").await;
    // The open file moves into its place next to the list
    ui.perform(cx, &registry::DETAIL_PLACE);
    ui.wait_for(cx, "history-detail").await;
    assert!(ui.shows(cx, "history-list"));
    assert_eq!(ui.on_show(cx).unwrap().0, three);
    ui.click(cx, &one);
    ui.wait_diff(cx, &one, "d").await;
}

#[gpui_kit::test]
async fn a_diff_next_to_the_list_fills_the_window_and_comes_back(cx: &mut TestAppContext) {
    let (repo, [three, _, one]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_for(cx, &three).await;
    ui.click(cx, &three);
    ui.wait_diff(cx, &three, "a").await;
    ui.act(cx, |window, cx| window.click(("commit-file-row", 1usize), cx));
    ui.wait_diff(cx, &three, "b").await;
    let toggle = |cx: &mut TestAppContext| {
        ui.act(cx, |window, cx| {
            let workspace = ui.shell.read(cx).workspace().unwrap().clone();
            workspace.update(cx, |workspace, cx| workspace.toggle_full_diff(window, cx));
        });
    };
    toggle(cx);
    ui.wait_for(cx, "full-diff").await;
    ui.press(cx, "escape");
    ui.wait_for(cx, "history-list").await;
    assert_eq!(ui.on_show(cx), Some((three.clone(), "b".into())));

    // Space previews the commit from the list, and the file from the files
    ui.click(cx, &three);
    ui.press(cx, "space");
    ui.wait_for(cx, "quick-preview").await;
    ui.press(cx, "escape");
    ui.press_all(cx, &["enter", "space"]);
    ui.wait(cx, |window, _| {
        window.try_find("preview-title").is_some() && label(window, "preview-title").starts_with('b')
    })
    .await;
    ui.press(cx, "escape");

    // Going back leads to the commit with the file that was open
    ui.press(cx, primary!("4"));
    ui.wait_for(cx, "journal-view").await;
    ui.act(cx, |window, cx| {
        let workspace = ui.shell.read(cx).workspace().unwrap().clone();
        workspace.update(cx, |workspace, cx| workspace.reveal(&one, window, cx));
    });
    ui.wait_diff(cx, &one, "d").await;
    ui.click(cx, "go-back");
    ui.wait_for(cx, "journal-view").await;
    ui.click(cx, "go-back");
    ui.wait_diff(cx, &three, "b").await;
    ui.wait(cx, |window, _| {
        let row = window.try_find(("commit-file-row", 1usize));
        row.and_then(|row| row.selected()) == Some(true)
    })
    .await;
}

#[gpui_kit::test]
async fn resting_on_a_message_tells_more_about_the_commit(cx: &mut TestAppContext) {
    let (repo, [three, ..]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_for(cx, &three).await;
    let row = id(three);
    ui.act(cx, |window, cx| window.within(row).hover("commit-subject", cx));
    assert!(!ui.shows(cx, "commit-card"));
    ui.wait_for(cx, "commit-card").await;
    assert!(ui.act(cx, |window, _| {
        label(window, "commit-card").contains("Three files")
    }));
}

#[gpui_kit::test]
async fn the_card_does_not_cover_the_menu_of_a_commit(cx: &mut TestAppContext) {
    let (repo, [three, ..]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_for(cx, &three).await;
    let row = id(three);
    ui.act(cx, |window, cx| {
        window.within(row.clone()).hover("commit-subject", cx);
        window.within(row.clone()).right_click("commit-subject", cx);
    });
    for _ in 0..20 {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        assert!(!ui.shows(cx, "commit-card"));
    }
    // Once the menu is closed, resting there tells more again
    ui.press(cx, "escape");
    let elsewhere = id("history-search");
    ui.act(cx, |window, cx| window.hover(elsewhere, cx));
    ui.act(cx, |window, cx| window.within(row).hover("commit-subject", cx));
    ui.wait_for(cx, "commit-card").await;
}

#[gpui_kit::test]
async fn the_highlight_follows_the_pointer_over_the_files(cx: &mut TestAppContext) {
    let (repo, [three, ..]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_for(cx, &three).await;
    ui.click(cx, &three);
    ui.wait_diff(cx, &three, "a").await;
    // The first one is selected, which is highlight enough
    for (row, lit) in [(1usize, Some("b")), (2, Some("c")), (0, None)] {
        ui.act(cx, |window, cx| window.hover(("commit-file-row", row), cx));
        let pointed = ui.act(cx, |_, cx| {
            let workspace = ui.shell.read(cx).workspace().unwrap();
            workspace.read(cx).pointed_file(cx)
        });
        assert_eq!(pointed, lit.map(|path| id(path).into()), "row {row}");
    }
}

#[gpui_kit::test]
async fn a_file_of_the_commit_before_does_not_keep_its_diff(cx: &mut TestAppContext) {
    let (repo, [three, _, one]) = varied();
    let ui = open(cx, &repo, Motion::Reduced).await;
    ui.wait_diff(cx, &one, "d").await;
    // The files on screen are the old ones until the commit has been read
    ui.act(cx, |window, cx| {
        window.click(id(three.clone()), cx);
        window.render_frame(cx);
        window.click(("commit-file-row", 0usize), cx);
    });
    ui.wait_diff(cx, &three, "a").await;
    cx.run_until_parked();
    assert_eq!(ui.on_show(cx), Some((three, "a".to_owned())));
}
