//! Pulling many local branches, and deleting those whose upstream is gone.

use super::*;
use crate::{
    actions::registry,
    views::sheet::{self, Check, Part, Sheet},
};

fn branches(repo: &TestRepo) -> String {
    repo.git(&["for-each-ref", "--format=%(refname:short)", "refs/heads"])
}

/// `side` is one commit behind. The remote has deleted `done` and `own`, which nobody has fetched yet, and `own` has a
/// commit that is nowhere else.
fn tracking() -> TestRepo {
    let repo = TestRepo::new();
    let old = repo.commit("a", "1\n", "one");
    let origin = repo.add_origin();
    repo.git(&["checkout", "-q", "-b", "own"]);
    repo.commit("own", "own\n", "Only here");
    repo.git(&["checkout", "-q", "-b", "side", "main"]);
    repo.commit("a", "2\n", "two");
    repo.git(&["branch", "done", "main"]);
    repo.git(&["push", "-q", "-u", "origin", "side", "done", "own"]);
    repo.git(&["checkout", "-q", "main"]);
    repo.git(&["update-ref", "refs/heads/side", &old]);
    for name in ["done", "own"] {
        repo.git(&["-C", &origin.to_string_lossy(), "branch", "-D", name]);
    }
    repo
}

#[gpui_kit::test]
async fn gone_branches_are_fetched_listed_and_asked_about_twice(cx: &mut TestAppContext) {
    let repo = tracking();
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/own").await;
    ui.perform(cx, &registry::DELETE_GONE);
    // Nothing is known to be gone, so asking the remote is what is offered
    ui.wait_for(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait_for(cx, "sheet-check:done").await;
    let ticked = |cx: &mut TestAppContext, name: &str| {
        let name = id(format!("sheet-check:{name}"));
        ui.act(cx, |window, _| window.find(name).checked() == Some(true))
    };
    assert!(ticked(cx, "done") && !ticked(cx, "own"));
    assert!(ui.act(cx, |window, _| window.try_find("sheet-check:side").is_none()));
    ui.click(cx, "sheet-check:own");
    // The first question fades out while the list is there already
    ui.wait_gone(cx, "ok").await;
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "ok").await;
    assert_eq!(
        branches(&repo),
        "done\nmain\nown\nside",
        "the first answer deletes nothing"
    );
    // The question slides in where the list was
    ui.wait_visible(cx, "ok").await;
    ui.click(cx, "ok");
    ui.wait(cx, |_, _| branches(&repo) == "main\nside").await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait(cx, |_, _| branches(&repo) == "done\nmain\nown\nside")
        .await;
}

#[gpui_kit::test]
async fn giving_up_at_the_second_question_keeps_every_branch(cx: &mut TestAppContext) {
    let repo = tracking();
    repo.git(&["fetch", "-q", "--prune"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "section:Branches").await;
    ui.open_menu(cx, "section:Branches");
    ui.choose(cx, "Delete branches whose upstream is gone");
    ui.wait_for(cx, "sheet-check:done").await;
    ui.click(cx, "sheet-submit");
    ui.wait_for(cx, "cancel").await;
    ui.click(cx, "cancel");
    ui.wait_gone(cx, "cancel").await;
    ui.settle(cx).await;
    assert_eq!(branches(&repo), "done\nmain\nown\nside");
}

#[gpui_kit::test]
async fn all_local_branches_are_pulled_and_the_result_is_told(cx: &mut TestAppContext) {
    let repo = tracking();
    let (old, new) = (
        repo.git(&["rev-parse", "side"]),
        repo.git(&["rev-parse", "origin/side"]),
    );
    let side = || repo.git(&["rev-parse", "side"]);
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "section:Branches").await;
    ui.open_menu(cx, "section:Branches");
    ui.choose(cx, "Pull all local branches");
    ui.wait_for(cx, "sheet-row:done").await;
    assert_eq!(side(), new);
    for name in ["own", "side"] {
        ui.wait_for(cx, &format!("sheet-row:{name}")).await;
    }
    // Branches with nothing new are part of the count only
    assert!(ui.act(cx, |window, _| window.try_find("sheet-row:main").is_none()));
    // There is nothing to decide
    assert!(ui.act(cx, |window, _| window.try_find("sheet-cancel").is_none()));
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet-submit").await;
    ui.wait_visible(cx, "notice-undo").await;
    ui.click(cx, "notice-undo");
    ui.wait(cx, |_, _| side() == old).await;
}

#[gpui_kit::test]
async fn long_lists_lay_out_only_what_is_visible(cx: &mut TestAppContext) {
    use std::{cell::RefCell, rc::Rc};
    const COUNT: usize = 3000;
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let ui = Ui::repo(cx, &repo, false).await;
    let items = || -> Vec<Check> {
        let item = |ix: usize| Check {
            label: format!("b{ix}"),
            detail: "What there is to know".into(),
            warning: ix.is_multiple_of(7).then(|| "What to think about".into()),
            blocked: (ix == COUNT - 2).then(|| "It has to stay".into()),
            ..Check::default()
        };
        (0..COUNT).map(item).collect()
    };
    let laid_out = |cx: &mut TestAppContext, kind: &str| {
        ui.act(cx, |window, _| {
            let there = |ix: &usize| window.try_find(id(format!("{kind}:b{ix}"))).is_some();
            (0..COUNT).filter(there).collect::<Vec<_>>()
        })
    };
    let few = |rows: &[usize]| assert!((3..40).contains(&rows.len()), "{} rows", rows.len());

    ui.act(cx, |window, cx| {
        let label = String::new();
        sheet::tell(
            "Told".into(),
            vec![Part::Rows {
                label,
                items: items(),
            }],
            window,
            cx,
        );
    });
    ui.wait_visible(cx, "sheet-row:b0").await;
    few(&laid_out(cx, "sheet-row"));
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet-submit").await;

    let entered = Rc::new(RefCell::new(vec![]));
    let result = entered.clone();
    ui.act(cx, |window, cx| {
        let sheet = Sheet {
            title: "Asked".into(),
            parts: vec![Part::Checks {
                label: String::new(),
                items: items(),
                required: true,
            }],
            submit: "Go".into(),
            danger: false,
        };
        sheet::open(sheet, window, cx, move |entered, _, _| {
            *result.borrow_mut() = entered.checks(0).to_vec();
        });
    });
    ui.wait_visible(cx, "sheet-check:b0").await;
    few(&laid_out(cx, "sheet-check"));
    // Rows that do not exist yet are reached with the keyboard, and one that has to stay is not ticked
    ui.click(cx, "sheet-check:b1");
    for key in ["down", "space", "end", "space", "up", "space"] {
        ui.press(cx, key);
    }
    let rows = laid_out(cx, "sheet-check");
    few(&rows);
    assert_eq!(rows.last(), Some(&(COUNT - 1)));
    ui.click(cx, "sheet-submit");
    ui.wait_gone(cx, "sheet-submit").await;
    assert_eq!(*entered.borrow(), [1, 2, COUNT - 1]);
}

#[gpui_kit::test]
async fn enter_does_not_close_a_form_that_is_not_complete(cx: &mut TestAppContext) {
    let repo = TestRepo::new();
    repo.commit("a", "a", "one");
    let ui = Ui::repo(cx, &repo, false).await;
    ui.wait_for(cx, "refs/heads/main").await;
    ui.perform(cx, &registry::CREATE_BRANCH);
    ui.wait_for(cx, "dialog").await;
    ui.press(cx, "enter");
    let start = Instant::now();
    ui.wait(cx, |_, _| start.elapsed() > Duration::from_millis(500))
        .await;
    assert!(ui.shows(cx, "dialog"));
    ui.act(cx, |window, cx| window.input("topic", cx));
    ui.press(cx, "enter");
    ui.wait_for(cx, "refs/heads/topic").await;
    ui.wait_gone(cx, "dialog").await;
}
