//! Files that should not bother anybody: changes that stay on this computer, files that should not be tracked, changes
//! nobody can see, and locks left behind.

use std::sync::Arc;

use futures::{FutureExt as _, future::Shared};
use gitxium_core::{
    ErrorCode, GitError,
    local_files::{LocalFile, LocalState},
    lock::{LockFile, LockState},
    model::{Oid, Ongoing},
    untrack::{UntrackGroup, UntrackPreview, UntrackReason},
};
use gpui_kit::{
    Task,
    component::{Sizable as _, WindowExt as _, button::Button, notification::Notification},
};

use super::*;
use crate::{
    dialogs,
    impact::{self, Question, listed},
    state::Retry,
    views::{
        local_files as view,
        sheet::{self, Check, Part, Sheet},
    },
};

type Work = dyn Fn(&Repository, &Cancel, &mut (dyn FnMut(Progress) + Send)) -> Result<()> + Send + Sync;

/// Runs work that can be done once more after whatever was in its way is gone.
pub(super) fn run_repeatable(
    repo: &Entity<RepoState>,
    op: Op,
    cx: &mut App,
    work: impl Fn(&Repository, &Cancel, &mut (dyn FnMut(Progress) + Send)) -> Result<()> + Send + Sync + 'static,
) {
    attempt(repo, op, Arc::new(work), cx);
}

fn attempt(repo: &Entity<RepoState>, op: Op, work: Arc<Work>, cx: &mut App) {
    let (again, same) = (op.clone(), work.clone());
    let retry = retry(repo, move |repo, cx| {
        attempt(repo, again.clone(), same.clone(), cx)
    });
    repo.update(cx, |state, cx| {
        state
            .run_or_retry(op, Some(retry), cx, move |core, cancel, progress| {
                work(core, cancel, progress)
            })
            .detach();
    });
}

/// Starts an operation again, unless the repository was closed meanwhile.
pub(super) fn retry(
    repo: &Entity<RepoState>,
    again: impl Fn(&Entity<RepoState>, &mut App) + 'static,
) -> Retry {
    let repo = repo.downgrade();
    Retry::new(move |cx| {
        if let Some(repo) = repo.upgrade() {
            again(&repo, cx);
        }
    })
}

/// What an operation was started on. Repeating it anywhere else would do something nobody has asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    branch: Option<String>,
    head: Option<Oid>,
    ongoing: Option<Ongoing>,
    /// Tell one unfinished operation from the next one of the same kind.
    merged: Option<Oid>,
    replayed: Option<(Oid, Option<Oid>, Option<Oid>)>,
}

impl Place {
    fn read(repo: &Repository) -> Result<Self> {
        let status = repo.status()?;
        let replayed = repo.sequence_progress()?.map(|progress| {
            let current = progress.current.map(|(title, _)| title.id);
            (progress.original, progress.onto, current)
        });
        Ok(Self {
            // There is none unless a merge is stopped
            merged: repo.resolve("MERGE_HEAD").ok(),
            branch: status.branch,
            head: status.head,
            ongoing: status.ongoing,
            replayed,
        })
    }
}

/// A failed operation that can be repeated as long as the repository is where it was. The report of the failure stays
/// on screen, so any amount of time and work may be in between.
#[derive(Clone)]
pub struct Again {
    retry: Retry,
    /// `None` when it could not be read.
    failed_at: Shared<Task<Option<Place>>>,
}

impl Again {
    /// Has to be called as soon as the operation has failed.
    pub fn new(repo: &Entity<RepoState>, retry: Retry, cx: &App) -> Self {
        let core = repo.read(cx).repo.clone();
        let failed_at = cx
            .background_spawn(async move { Place::read(&core).ok() })
            .shared();
        Self { retry, failed_at }
    }

    /// Repeats it, or says why not. `prepare` only runs right before it is repeated.
    fn run(&self, repo: &Entity<RepoState>, prepare: impl FnOnce(&mut RepoState) + 'static, cx: &mut App) {
        let (repo, again) = (repo.clone(), self.clone());
        let core = repo.read(cx).repo.clone();
        cx.spawn(async move |cx| {
            let failed_at = again.failed_at.await;
            let now = cx.background_spawn(async move { Place::read(&core).ok() }).await;
            cx.update(|cx| {
                let state = repo.read(cx);
                let reason = if state.changing().is_some() || state.is_busy() {
                    t!("local.again.busy")
                } else if failed_at.is_none() || failed_at != now {
                    t!("local.again.changed")
                } else {
                    repo.update(cx, |state, _| prepare(state));
                    again.retry.run(cx);
                    return;
                };
                windows::present(&repo, cx, move |window, cx| windows::refuse(reason, window, cx));
            });
        })
        .detach();
    }
}

fn needs_a_look(state: LocalState) -> bool {
    state == LocalState::Overlaps || state.is_waiting()
}

/// How many files kept on this computer only need a decision.
pub fn local_files_to_look_at(files: &[LocalFile]) -> usize {
    files.iter().filter(|file| needs_a_look(file.state)).count()
}

/// After local files made way: says which of them did not come back as they were. The rest goes without saying.
pub fn look_after_local_files(repo: &Entity<RepoState>, cx: &mut App) {
    let (repo, core) = (repo.clone(), repo.read(cx).repo.clone());
    cx.spawn(async move |cx| {
        let files = cx.background_spawn(async move { core.local_files() }).await;
        cx.update(|cx| tell_about(&repo, files.unwrap_or_default(), cx));
    })
    .detach();
}

fn tell_about(repo: &Entity<RepoState>, files: Vec<LocalFile>, cx: &mut App) {
    let open: Vec<&LocalFile> = files.iter().filter(|file| needs_a_look(file.state)).collect();
    let Some(first) = open.first() else {
        return;
    };
    let text = match open.len() {
        1 => t!("local.look_one", name = first.path),
        count => t!("local.look_many", count = count),
    };
    let shown = repo.clone();
    let notice = Notification::warning(text)
        .autohide(false)
        .action(move |_, _, cx| {
            let repo = shown.clone();
            Button::new("show-local-files")
                .small()
                .label(t!("local.show"))
                .on_click(cx.listener(move |notice, _, window, cx| {
                    notice.dismiss(window, cx);
                    show_local_files(&repo, window, cx);
                }))
        });
    windows::tell(repo, notice, cx);
}

// ---- Changes kept on this computer ----

pub fn keep_local(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run(repo, Op::new("local.keep"), cx, move |repo| {
        repo.keep_local(&paths)
    });
}

pub fn track_again(repo: &Entity<RepoState>, path: String, cx: &mut App) {
    run(repo, Op::new("local.track"), cx, move |repo| {
        repo.track_again(std::slice::from_ref(&path))
    });
}

pub fn put_back_local(repo: &Entity<RepoState>, path: String, cx: &mut App) {
    run(repo, Op::new("local.put_back"), cx, move |repo| {
        repo.put_back_local(std::slice::from_ref(&path))
    });
}

pub fn show_local_files(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    view::open(repo, window, cx);
}

// ---- Going on after a refusal ----

/// Whether there is more to offer than the words of the error.
pub fn has_way_on(error: &GitError) -> bool {
    // A branch that moved meanwhile is reported as locked too, without any file to look for
    let names_file = error.message.contains(".lock'");
    error.code == ErrorCode::LocalFilesInTheWay || error.code == ErrorCode::Locked && names_file
}

/// `op` is the operation that was refused.
pub fn show_way_on(
    repo: &Entity<RepoState>,
    op: &'static str,
    error: GitError,
    retry: Option<Again>,
    window: &mut Window,
    cx: &mut App,
) {
    if error.code == ErrorCode::Locked {
        check_lock(repo, Some(error), retry, cx);
        return;
    }
    let names = Repository::local_files_in_the_way(&error);
    let mut effect = vec![t!("local.way.effect")];
    if retry.is_none() {
        // It was started in a dialog with choices of its own, which only the user can repeat
        effect.push(t!("local.way.repeat"));
    }
    let question = Question {
        title: t!("local.way.title"),
        facts: vec![
            (t!("app.impact.label_files"), listed(names.clone(), names.len())),
            (t!("local.way.why"), vec![t!("local.way.cause")]),
            (t!("app.confirm.effect"), effect),
            (t!("app.confirm.undo"), vec![t!("app.impact.undoable")]),
        ],
        confirm: if retry.is_some() {
            t!("local.way.confirm")
        } else {
            t!("local.way.prepare")
        },
        danger: false,
        blocked: false,
        other: None,
    };
    let repo = repo.clone();
    impact::ask(question, window, cx, move |window, cx| {
        let names = names.clone();
        let prepare = move |state: &mut RepoState| state.set_aside_for(op, names);
        match &retry {
            Some(retry) => retry.run(&repo, prepare, cx),
            None => {
                repo.update(cx, |state, _| prepare(state));
                window.push_notification(Notification::info(t!("local.way.repeat")), cx);
            }
        }
    });
}

/// Looks for a lock, on request or after an error.
pub fn check_lock(repo: &Entity<RepoState>, error: Option<GitError>, retry: Option<Again>, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let asked = error.clone();
    let looked = cx.background_spawn(async move { core.lock_file(asked.as_ref()) });
    present_when(
        repo.clone(),
        async move { Some(looked.await) },
        cx,
        move |repo, looked, window, cx| match looked {
            Ok(Some(lock)) => ask_about_lock(repo, lock, error, retry, window, cx),
            Ok(None) => match retry {
                // It was released in the meantime
                Some(retry) => retry.run(repo, |_| {}, cx),
                None => window.push_notification(Notification::info(t!("local.lock.none")), cx),
            },
            Err(error) => dialogs::show_error(error, window, cx),
        },
    );
}

fn age(seconds: u64) -> String {
    match seconds {
        0..60 => t!("local.lock.seconds", count = seconds),
        60..3600 => t!("app.time.minutes", count = seconds / 60),
        3600..86_400 => t!("app.time.hours", count = seconds / 3600),
        _ => t!("app.time.days", count = seconds / 86_400),
    }
}

fn ask_about_lock(
    repo: &Entity<RepoState>,
    lock: LockFile,
    error: Option<GitError>,
    retry: Option<Again>,
    window: &mut Window,
    cx: &mut App,
) {
    let removable = matches!(lock.state, LockState::LeftOver | LockState::Unclear);
    let finding = match lock.state {
        LockState::LeftOver => t!("local.lock.left_over"),
        LockState::Unclear => t!("local.lock.unclear"),
        LockState::Fresh => t!("local.lock.fresh"),
        LockState::InUse => t!("local.lock.in_use"),
    };
    let mut facts = vec![
        (t!("local.lock.finding"), vec![finding]),
        (
            t!("local.lock.file"),
            vec![t!(
                "local.lock.created",
                name = lock.path.display(),
                time = age(lock.age)
            )],
        ),
        (
            t!("local.lock.programs"),
            listed(lock.commands.iter().cloned(), lock.commands.len()),
        ),
    ];
    if removable {
        facts.push((t!("app.confirm.effect"), vec![t!("local.lock.effect")]));
    }
    let question = Question {
        title: if removable {
            t!("local.lock.title")
        } else {
            t!("local.lock.busy_title")
        },
        facts,
        confirm: match (removable, retry.is_some()) {
            (true, true) => t!("local.lock.remove_and_retry"),
            (true, false) => t!("local.lock.remove"),
            (false, _) => t!("local.lock.look_again"),
        },
        danger: lock.state == LockState::Unclear,
        blocked: false,
        other: None,
    };
    let repo = repo.clone();
    impact::ask(question, window, cx, move |_, cx| {
        if !removable {
            check_lock(&repo, error.clone(), retry.clone(), cx);
            return;
        }
        let (seen, unclear) = (lock.clone(), lock.state == LockState::Unclear);
        let removed = repo.update(cx, |state, cx| {
            let op = Op {
                undoable: false,
                ..Op::new("lock.remove")
            };
            state.run(op, cx, move |repo, _, _| repo.remove_lock(&seen, unclear))
        });
        let (repo, retry) = (repo.clone(), retry.clone());
        cx.spawn(async move |cx| {
            if removed.await.is_some()
                && let Some(retry) = retry
            {
                cx.update(|cx| retry.run(&repo, |_| {}, cx));
            }
        })
        .detach();
    });
}

// ---- Files that should not be tracked ----

/// Lists tracked files that are ignored or rarely belong in a repository.
pub fn show_untrack(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let found = cx.background_spawn(async move { core.untrack_suggestions() });
    present_when(
        repo.clone(),
        async move { Some(found.await) },
        cx,
        |repo, found, window, cx| match found {
            Ok(groups) if groups.is_empty() => {
                window.push_notification(Notification::info(t!("local.untrack.none")), cx);
            }
            Ok(groups) => choose_groups(repo, groups, window, cx),
            Err(error) => dialogs::show_error(error, window, cx),
        },
    );
}

fn choose_groups(repo: &Entity<RepoState>, groups: Vec<UntrackGroup>, window: &mut Window, cx: &mut App) {
    let items = groups
        .iter()
        .map(|group| Check {
            label: group.path.clone(),
            detail: match group.reason {
                UntrackReason::Secret => t!("local.untrack.secret", count = group.files),
                UntrackReason::Generated => t!("local.untrack.generated", count = group.files),
                UntrackReason::Ignored => t!("local.untrack.ignored", count = group.files),
            },
            warning: (group.reason == UntrackReason::Secret).then(|| t!("local.untrack.secrets")),
            checked: false,
            blocked: None,
        })
        .collect();
    let repo = repo.clone();
    sheet::open(
        Sheet {
            title: t!("local.untrack.title"),
            parts: vec![
                Part::Note(t!("local.untrack.effect")),
                Part::Note(t!("local.untrack.others")),
                Part::Checks {
                    label: t!("app.impact.label_files"),
                    items,
                    required: true,
                },
            ],
            submit: t!("local.untrack.confirm"),
            danger: false,
        },
        window,
        cx,
        move |entered, _, cx| {
            let chosen: Vec<&UntrackGroup> = entered
                .checks(2)
                .iter()
                .filter_map(|ix| groups.get(*ix))
                .collect();
            let paths = chosen.iter().map(|group| group.path.clone()).collect();
            let mut rules: Vec<String> = chosen.iter().filter_map(|group| group.rule.clone()).collect();
            rules.dedup();
            stop_tracking(&repo, paths, rules, cx);
        },
    );
}

fn stop_tracking(repo: &Entity<RepoState>, paths: Vec<String>, rules: Vec<String>, cx: &mut App) {
    run(repo, Op::new("untrack"), cx, move |repo| {
        repo.stop_tracking(&paths, &rules).map(drop)
    });
}

/// Asks before chosen files leave the next version. With `rule`, that one was just chosen to ignore them, which also
/// works without.
pub fn untrack(repo: &Entity<RepoState>, paths: Vec<String>, rule: Option<String>, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let asked = paths.clone();
    let looked = cx.background_spawn(async move { core.preview_untrack(&asked) });
    present_when(
        repo.clone(),
        async move { Some(looked.await) },
        cx,
        move |repo, looked, window, cx| match looked {
            Ok(preview) => ask_untrack(repo, paths, rule, &preview, window, cx),
            Err(error) => dialogs::show_error(error, window, cx),
        },
    );
}

fn ask_untrack(
    repo: &Entity<RepoState>,
    paths: Vec<String>,
    rule: Option<String>,
    preview: &UntrackPreview,
    window: &mut Window,
    cx: &mut App,
) {
    let rules = match &rule {
        Some(rule) => vec![rule.clone()],
        None => preview.rules.clone(),
    };
    let mut effects = vec![t!("local.untrack.effect")];
    if !rules.is_empty() {
        effects.push(t!("local.untrack.rules", rules = rules.join("  ")));
    }
    let mut others = vec![t!("local.untrack.others")];
    if preview.secrets {
        others.push(t!("local.untrack.secrets"));
    }
    let only_rule = rule.map(|rule| {
        let repo = repo.clone();
        let run: impact::Run = std::rc::Rc::new(move |_, cx| {
            let rule = rule.clone();
            run(&repo, Op::new("ignore.add"), cx, move |repo| {
                repo.add_ignore_rule(&rule)
            });
        });
        (t!("local.untrack.only_ignore"), run)
    });
    let question = Question {
        title: t!("local.untrack.ask", count = preview.count),
        facts: vec![
            (t!("app.confirm.effect"), effects),
            (
                t!("app.impact.label_files"),
                listed(preview.files.iter().cloned(), preview.count),
            ),
            (t!("local.untrack.label_others"), others),
            (t!("app.confirm.undo"), vec![t!("app.impact.undoable")]),
        ],
        confirm: t!("local.untrack.confirm"),
        danger: false,
        blocked: false,
        other: only_rule,
    };
    let repo = repo.clone();
    impact::ask(question, window, cx, move |_, cx| {
        stop_tracking(&repo, paths.clone(), rules.clone(), cx);
    });
}

// ---- Changes nobody can see ----

pub fn show_phantoms(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    view::open_phantoms(repo, window, cx);
}

pub fn restore_line_endings(repo: &Entity<RepoState>, paths: Vec<String>, cx: &mut App) {
    run(repo, Op::new("phantom.line_endings"), cx, move |repo| {
        repo.restore_line_endings(&paths).map(drop)
    });
}

pub fn ignore_file_mode(repo: &Entity<RepoState>, cx: &mut App) {
    run(
        repo,
        Op::new("phantom.file_mode"),
        cx,
        Repository::ignore_file_mode,
    );
}
