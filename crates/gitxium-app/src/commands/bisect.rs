//! Finding the commit that broke something.

use std::path::Path;

use gitxium_core::bisect::{BisectPlan, BisectSession, BisectVerdict};

use super::*;
use crate::{actions::ShowBisect, format};

/// Bisect operations; while one runs, the buttons of a search must not start another.
pub fn is_bisecting(repo: &RepoState) -> bool {
    repo.running
        .iter()
        .any(|running| running.op.name.starts_with("bisect.") || running.op.name.starts_with("app.bisect."))
}

/// Asks for a good and a bad version, shows what the search involves and starts it in a folder of its own.
pub fn start_bisect(repo: &Entity<RepoState>, good: Option<String>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    prompt(
        Prompt {
            title: t!("app.bisect.start_title"),
            note: Some(t!("app.bisect.start_note")),
            fields: vec![
                Field::new(t!("app.bisect.good_version"))
                    .value(good.unwrap_or_default())
                    .placeholder(t!("app.bisect.version_hint")),
                Field::new(t!("app.bisect.bad_version")).value("HEAD"),
            ],
            toggles: Vec::new(),
            submit: t!("app.bisect.check"),
        },
        window,
        cx,
        move |answers, window, cx| {
            let (good, bad) = (answers.text(0).to_owned(), answers.text(1).to_owned());
            let op = Op::quiet("app.bisect.checking");
            let work = repo.update(cx, |state, cx| {
                state.run(op, cx, move |repo, _, _| repo.inspect_bisect(&good, &bad))
            });
            let repo = repo.clone();
            window
                .spawn(cx, async move |cx| {
                    let Some(plan) = work.await else {
                        return;
                    };
                    let _ = cx.update(|window, cx| confirm_bisect(&repo, plan, window, cx));
                })
                .detach();
        },
    );
}

fn confirm_bisect(repo: &Entity<RepoState>, plan: BisectPlan, window: &mut Window, cx: &mut App) {
    let version = |commit: &gitxium_core::rescue::CommitSummary| {
        format!("{} {}", format::short_id(&commit.id), commit.subject)
    };
    let scope = [
        t!("app.bisect.confirm_good", version = version(&plan.good)),
        t!("app.bisect.confirm_bad", version = version(&plan.bad)),
        t!(
            "app.bisect.confirm_scope",
            count = plan.commits,
            steps = plan.steps
        ),
    ]
    .join("\n");
    let repo = repo.clone();
    confirm(
        Confirmation {
            title: t!("app.bisect.start_title"),
            effect: t!("app.bisect.confirm_effect", path = plan.path.display()),
            scope,
            undo: t!("app.bisect.confirm_undo"),
            confirm: t!("app.bisect.start"),
        },
        window,
        cx,
        move |window, cx| {
            let plan = plan.clone();
            // Checking out a large repository takes a while
            let op = Op {
                long: true,
                ..Op::new("bisect.start")
            };
            let work = repo.update(cx, |state, cx| {
                state.run(op, cx, move |repo, cancel, _| repo.start_bisect(&plan, cancel))
            });
            window
                .spawn(cx, async move |cx| {
                    if work.await.is_some() {
                        let _ = cx.update(|window, cx| window.dispatch_action(Box::new(ShowBisect), cx));
                    }
                })
                .detach();
        },
    );
}

/// `commit` is the version the verdict is about, so that a click can never judge another one.
pub fn mark_bisect(
    repo: &Entity<RepoState>,
    path: &Path,
    commit: String,
    verdict: BisectVerdict,
    cx: &mut App,
) {
    if is_bisecting(repo.read(cx)) {
        return;
    }
    let path = path.to_owned();
    run(repo, Op::quiet("bisect.mark"), cx, move |repo| {
        repo.mark_bisect(&path, &commit, verdict)
    });
}

pub fn undo_bisect_mark(repo: &Entity<RepoState>, path: &Path, cx: &mut App) {
    if is_bisecting(repo.read(cx)) {
        return;
    }
    let path = path.to_owned();
    run(repo, Op::quiet("app.bisect.undo_mark"), cx, move |repo| {
        repo.undo_bisect_mark(&path)
    });
}

/// Ends a search. Files changed in its folder are mentioned first, because they leave together with it.
pub fn end_bisect(repo: &Entity<RepoState>, session: &BisectSession, window: &mut Window, cx: &mut App) {
    if is_bisecting(repo.read(cx)) {
        return;
    }
    let op = Op {
        // The end is recorded where it takes place, and undo only looks at this worktree
        undoable: session.own || session.here,
        ..Op::new("bisect.end")
    };
    let path = session.path.clone();
    let work = repo.update(cx, |state, cx| {
        let path = path.clone();
        state.run(Op::quiet("app.bisect.checking"), cx, move |repo, _, _| {
            repo.bisect_changes(&path)
        })
    });
    let repo = repo.clone();
    window
        .spawn(cx, async move |cx| {
            let Some(changes) = work.await else {
                return;
            };
            let _ = cx.update(|window, cx| {
                let end = move |force: bool, cx: &mut App| {
                    let path = path.clone();
                    run(&repo, op.clone(), cx, move |repo| repo.end_bisect(&path, force));
                };
                if changes == 0 {
                    end(false, cx);
                    return;
                }
                confirm(
                    Confirmation {
                        title: t!("app.bisect.end_title"),
                        effect: t!("app.bisect.end_effect"),
                        scope: t!("app.bisect.end_scope", count = changes),
                        undo: t!("app.bisect.end_undo"),
                        confirm: t!("app.bisect.end"),
                    },
                    window,
                    cx,
                    move |_, cx| end(true, cx),
                );
            });
        })
        .detach();
}
