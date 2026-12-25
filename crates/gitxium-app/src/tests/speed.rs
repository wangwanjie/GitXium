//! Measurements for docs/PERFORMANCE.md. They print numbers and check nothing, so they run on request:
//! `CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo test -p gitxium-app speed -- --ignored --nocapture --test-threads=1`

use super::*;
use crate::{commands, state::merging::Goal};

const LINES: usize = 50_000;

/// Every how many lines two versions differ.
fn numbered(word: &str, every: usize) -> String {
    (0..LINES)
        .map(|ix| {
            let word = if ix % every == 0 { word } else { "same" };
            format!("    let value_{ix} = compute({ix}, \"{word}\");\n")
        })
        .collect()
}

fn report(name: &str, mut times: Vec<Duration>) {
    times.sort_unstable();
    let at = |part: usize| times[(times.len() * part / 100).min(times.len() - 1)];
    println!(
        "{name}: median {:?}, 99% {:?}, worst {:?}",
        at(50),
        at(99),
        at(100)
    );
}

/// Every line of a long file is changed.
#[gpui_kit::test]
#[ignore = "a measurement"]
async fn a_diff_of_only_changed_lines(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("big.rs", &numbered("old", 1), "Base");
    repo.write("big.rs", numbered("new", 1));
    let begin = Instant::now();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "diff-body").await;
    println!(
        "diff, from opening the repository until everything has ended: {:?}",
        begin.elapsed()
    );
}

#[gpui_kit::test]
#[ignore = "a measurement"]
async fn merging_long_files(cx: &mut TestAppContext) {
    let ui = Ui::open(cx, vec![], |_| {}).await;
    let folder = tempfile::tempdir().unwrap();
    for (name, every, with_base) in [
        ("some", 40, false),
        ("alternating", 2, false),
        ("all", 1, false),
        ("conflicts", 2, true),
    ] {
        let (left, right) = (folder.path().join("left.rs"), folder.path().join("right.rs"));
        std::fs::write(&left, numbered("old", every)).unwrap();
        std::fs::write(&right, numbered("new", every)).unwrap();
        let base = with_base.then(|| folder.path().join("base.rs"));
        if let Some(base) = &base {
            std::fs::write(base, numbered("base", every)).unwrap();
        }
        let request = commands::merge_paths(base, left, right, Goal::Choose);
        let reading = Instant::now();
        drop(request.prepare().unwrap());
        println!("{name}: read and compared {:?}", reading.elapsed());
        let begin = Instant::now();
        let window = ui.merge(cx, request).await;
        window
            .wait(cx, |window, _| window.try_find("merge-left").is_some())
            .await;
        println!(
            "{name}: from the request to the first frame {:?}",
            begin.elapsed()
        );
        let frames = |cx: &mut TestAppContext, count: usize, act: &dyn Fn(&mut Window, &mut App)| {
            (0..count)
                .map(|_| {
                    let begin = Instant::now();
                    cx.update_window(window.0, |_, window, cx| {
                        act(window, cx);
                        window.render_frame(cx);
                    })
                    .unwrap();
                    begin.elapsed()
                })
                .collect::<Vec<_>>()
        };
        report(
            &format!("{name}: scrolling"),
            frames(cx, 200, &|window, cx| {
                window.scroll("merge-left", ScrollDelta::Pixels(point(px(0.), px(-400.))), cx);
            }),
        );
        report(
            &format!("{name}: next difference"),
            frames(cx, 50, &|window, cx| window.press("f7", cx)),
        );
        window.click(cx, "merge-result");
        report(
            &format!("{name}: typing"),
            frames(cx, 50, &|window, cx| window.input("x", cx)),
        );
        report(
            &format!("{name}: take left"),
            frames(cx, 1, &|window, cx| window.click("merge-take-left", cx)),
        );
        window.act(cx, |window, _| window.remove_window());
        cx.run_until_parked();
    }
}
