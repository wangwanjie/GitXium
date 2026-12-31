//! The question before something is taken away: what happens to which files and versions, what stays as it is, and
//! whether it can be undone. Every such operation uses this one dialog.

use std::{cell::Cell, rc::Rc};

use gitxium_core::impact::{Change, FileEffect, Impact, Limit, RefImpact, SkipReason, WorktreeEffect};
use gitxium_core::{commit::ResetMode, model::JournalEntry};
use gitxium_i18n::t;
use gpui_kit::{
    App, IntoElement as _, ParentElement as _, SharedString, Styled as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, rems,
};

use crate::{commands::is_foreign, format, settings::settings, views::journal::actor_name, windows};

/// Files, versions and steps listed before the rest is only counted.
const MAX_LISTED: usize = 8;

/// A question with labelled facts.
pub struct Question {
    pub title: String,
    pub facts: Vec<(String, Vec<String>)>,
    pub confirm: String,
    /// Styled as something that takes away.
    pub danger: bool,
    /// Ruled out; the facts say why.
    pub blocked: bool,
    /// A second way to go on, with its label.
    pub other: Option<(String, Run)>,
}

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

/// Closing first lets the handler open a follow-up dialog on top.
fn close_and(run: Run) -> impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| {
        let run = run.clone();
        window.defer(cx, move |window, cx| {
            window.close_dialog(cx);
            run(window, cx);
        });
    }
}

/// Asks with the focus on "cancel" unless told otherwise, so that a stray Enter never takes anything away.
pub fn ask(
    question: Question,
    window: &mut Window,
    cx: &mut App,
    on_confirm: impl Fn(&mut Window, &mut App) + 'static,
) {
    let Question {
        title,
        facts,
        confirm,
        danger,
        blocked,
        other,
    } = question;
    let title = windows::question_title(title, window, cx);
    let (title, confirm): (SharedString, SharedString) = (title.into(), confirm.into());
    let facts: Rc<[(SharedString, SharedString)]> = facts
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(label, lines)| (label.into(), lines.join("\n").into()))
        .collect();
    let on_confirm: Run = Rc::new(on_confirm);
    let cancel_focus = cx.focus_handle().tab_stop(true);
    let confirm_focus = cx.focus_handle().tab_stop(true);
    let focus_once = Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if focus_once.replace(false) {
            // Questions also appear after waiting for a remote, when someone may be typing somewhere else. Whatever key
            // comes next must not confirm anything.
            cancel_focus.focus(window, cx);
        }
        let ok = Button::new("ok")
            .track_focus(&confirm_focus)
            .label(confirm.clone())
            .disabled(blocked)
            .on_click(close_and(on_confirm.clone()));
        let other = other
            .clone()
            .map(|(label, run)| Button::new("other").label(label).on_click(close_and(run)));
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(32.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .gap_4()
                    .child(
                        v_flex()
                            .max_h(rems(24.))
                            .overflow_y_scrollbar()
                            .gap_2()
                            .text_sm()
                            .children(facts.iter().map(|(label, text)| {
                                h_flex()
                                    .items_start()
                                    .gap_3()
                                    .child(
                                        div()
                                            .w(rems(6.))
                                            .flex_none()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(label.clone()),
                                    )
                                    .child(div().flex_1().min_w_0().child(text.clone()))
                            })),
                    )
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("cancel")
                                    .track_focus(&cancel_focus)
                                    .label(t!("app.common.cancel"))
                                    .on_click(|_, window, cx| window.close_dialog(cx)),
                            )
                            .children(other)
                            .child(if danger { ok.danger() } else { ok.primary() }),
                    )
                    .into_any_element(),
            )
    });
}

/// `Save version: Fix the title`, with undo and redo naming what they reversed.
pub fn entry_name(entry: &JournalEntry, cx: &App) -> String {
    entry_name_in(entry, settings(cx).simple)
}

pub fn entry_name_in(entry: &JournalEntry, simple: bool) -> String {
    let action = format::action_in(&entry.action, simple);
    let target = if matches!(entry.action.as_str(), "undo" | "redo") {
        format::action_in(&entry.target, simple)
    } else {
        entry.target.clone()
    };
    if target.is_empty() {
        action
    } else {
        t!("app.impact.entry", action = action, name = target)
    }
}

/// Lists the first lines and counts the rest.
pub fn listed(lines: impl IntoIterator<Item = String>, count: usize) -> Vec<String> {
    let mut shown: Vec<String> = lines
        .into_iter()
        .take(MAX_LISTED)
        .map(|line| format!("  {line}"))
        .collect();
    if count > shown.len() {
        shown.push(format!(
            "  {}",
            t!("app.publish.more", count = count - shown.len())
        ));
    }
    shown
}

pub fn question(impact: &Impact, cx: &App) -> Question {
    let simple = settings(cx).simple;
    let name = &impact.target;
    let step = impact.reverts.last().map(|entry| entry_name(entry, cx));
    let (title, effect, confirm) = match &impact.change {
        Change::Discard { staged, .. } => (
            match impact.files.as_slice() {
                [only] => t!("app.impact.discard_one", name = only.path),
                _ => t!(
                    "app.impact.discard_many",
                    count = impact.counts.total().max(impact.counts.staged)
                ),
            },
            if *staged {
                t!("app.impact.discard_effect")
            } else {
                t!("app.impact.discard_unstaged_effect")
            },
            if simple {
                t!("app.simple.discard")
            } else {
                format::action("discard", cx)
            },
        ),
        Change::RestoreVersion { .. } => (
            t!("app.impact.version_title", name = name),
            t!("app.impact.version_effect"),
            t!("app.simple.restore_version"),
        ),
        Change::RestoreFile { path, .. } => (
            t!("app.impact.file_title", name = path),
            t!("app.impact.file_effect"),
            t!("app.compare.restore_file"),
        ),
        Change::RestoreFiles { paths, .. } => (
            t!("past.files.restore_title", count = paths.len()),
            t!("past.files.restore_effect"),
            t!("past.files.restore_confirm"),
        ),
        Change::StageFiles { paths, .. } => (
            t!("past.files.stage_title", count = paths.len()),
            t!("past.files.stage_effect"),
            t!("app.file.restore_index"),
        ),
        Change::StageFile { path, .. } => (
            t!("app.impact.stage_title", name = path),
            t!("app.impact.stage_effect"),
            t!("app.file.restore_index"),
        ),
        Change::Reset { mode, .. } => (
            t!("app.impact.reset_title", name = name),
            match mode {
                ResetMode::Soft => t!("app.impact.reset_soft"),
                ResetMode::Mixed => t!("app.impact.reset_mixed"),
                ResetMode::Hard => t!("app.impact.reset_hard"),
            },
            format::action("reset", cx),
        ),
        Change::Undo { .. } => (
            t!("app.impact.undo_title", name = step.unwrap_or_default()),
            t!("app.impact.undo_effect"),
            t!("app.common.undo"),
        ),
        Change::RestoreSnapshot { .. } => (
            t!(
                "app.impact.snapshot_title",
                name = step.unwrap_or_else(|| name.clone())
            ),
            t!("app.impact.snapshot_effect"),
            t!("app.impact.snapshot_confirm"),
        ),
        Change::DeleteBranch { .. } | Change::DeleteTag { .. } => (
            t!("app.impact.delete_title", name = name),
            t!("app.impact.delete_effect"),
            t!("app.common.delete"),
        ),
        Change::DeleteRemoteBranch { remote, .. } => (
            t!("app.branch.delete_remote_title", name = name),
            t!("app.branch.delete_remote_effect", remote = remote),
            t!("app.common.delete"),
        ),
    };
    let mut effects = vec![];
    if let Some(blocker) = impact.blocked_by() {
        effects.push(t!(
            "app.impact.blocked",
            name = blocker.branch.clone().unwrap_or_default(),
            path = blocker.path.display()
        ));
    } else {
        effects.push(effect);
    }
    if matches!(impact.change, Change::Undo { .. })
        && let Some(entry) = impact.reverts.last().filter(|entry| is_foreign(entry))
    {
        effects.push(t!(
            "app.undo.foreign_effect",
            actor = actor_name(entry.actor),
            time = format::relative(entry.time)
        ));
    }
    if impact.ends_operation {
        effects.push(t!("app.impact.ends_operation"));
    }
    if impact.other {
        effects.push(t!("app.impact.other"));
    }
    let undo = if !impact.undoable {
        t!("app.confirm.remote_not_undoable")
    } else {
        t!("app.impact.undoable")
    };
    let mut facts = vec![
        (t!("app.confirm.effect"), effects),
        (t!("app.impact.label_files"), files(impact, simple)),
        (t!("app.impact.label_skipped"), skipped(impact)),
    ];
    if matches!(impact.change, Change::RestoreSnapshot { .. }) {
        let count = impact.reverts.len();
        let names = impact.reverts.iter().map(|entry| entry_name(entry, cx));
        facts.push((t!("app.impact.label_steps"), listed(names, count)));
    }
    facts.extend([
        (t!("app.impact.label_versions"), versions(impact)),
        (t!("app.impact.label_worktrees"), worktrees(impact)),
        (t!("app.impact.label_remote"), remote(impact)),
        (t!("app.confirm.undo"), vec![undo]),
    ]);
    Question {
        title,
        facts,
        confirm,
        danger: true,
        blocked: impact.blocked_by().is_some(),
        other: None,
    }
}

fn files(impact: &Impact, simple: bool) -> Vec<String> {
    let counts = &impact.counts;
    let mut lines = vec![];
    if counts.overwritten > 0 {
        lines.push(t!("app.impact.overwritten", count = counts.overwritten));
    }
    if counts.deleted > 0 {
        lines.push(t!("app.impact.deleted", count = counts.deleted));
    }
    if counts.added > 0 {
        lines.push(t!("app.impact.added", count = counts.added));
    }
    if counts.uncommitted > 0 {
        lines.push(t!("app.impact.uncommitted", count = counts.uncommitted));
    }
    if counts.staged > 0 && !simple {
        lines.push(t!("app.impact.staged", count = counts.staged));
    }
    let names = impact.files.iter().map(|file| {
        let name = &file.path;
        match file.effect {
            FileEffect::Added => t!("app.impact.file_added", name = name),
            FileEffect::Overwritten => t!("app.impact.file_overwritten", name = name),
            FileEffect::Deleted => t!("app.impact.file_deleted", name = name),
        }
    });
    lines.extend(listed(names, counts.total()));
    if !lines.is_empty() && impact.limits.contains(&Limit::IgnoredFiles) {
        lines.push(t!("app.impact.ignored"));
    }
    lines
}

fn skipped(impact: &Impact) -> Vec<String> {
    let names = impact.skipped.iter().map(|file| match file.reason {
        SkipReason::Conflicted => t!("app.impact.conflicted", name = file.path),
        SkipReason::NestedRepository => t!("app.impact.nested", name = file.path),
    });
    listed(names, impact.skipped.len())
}

fn short_name(name: &str) -> &str {
    name.strip_prefix("refs/heads/")
        .or_else(|| name.strip_prefix("refs/tags/"))
        .or_else(|| name.strip_prefix("refs/remotes/"))
        .unwrap_or(name)
}

fn versions(impact: &Impact) -> Vec<String> {
    let mut lines = vec![];
    if let Some((from, to)) = &impact.head {
        let place = |text: &String| {
            text.strip_prefix("ref: ").map_or_else(
                || format::short_id(text).to_owned(),
                |name| short_name(name).to_owned(),
            )
        };
        lines.push(t!("app.impact.switches", from = place(from), to = place(to)));
    }
    for reference in &impact.refs {
        describe_ref(reference, &mut lines);
    }
    lines
}

fn describe_ref(reference: &RefImpact, lines: &mut Vec<String>) {
    let name = short_name(&reference.name);
    match (&reference.from, &reference.to) {
        (None, _) => lines.push(t!("app.impact.ref_returns", name = name)),
        (Some(_), None) => lines.push(t!("app.impact.ref_removed", name = name)),
        (Some(_), Some(to)) => {
            lines.push(t!("app.impact.ref_moves", name = name, id = format::short_id(to)));
        }
    }
    if reference.leaving > 0 && reference.to.is_some() {
        lines.push(t!("app.impact.leaving", count = reference.leaving));
    }
    if reference.orphaned > 0 {
        lines.push(t!("app.impact.orphaned", count = reference.orphaned));
    }
    let subjects = reference.commits.iter().map(|commit| commit.subject.clone());
    lines.extend(listed(subjects, reference.leaving));
}

fn worktrees(impact: &Impact) -> Vec<String> {
    impact
        .worktrees
        .iter()
        .filter_map(|worktree| {
            let path = worktree.path.display();
            let name = worktree.branch.clone().unwrap_or_default();
            Some(match worktree.effect {
                // Already the first thing the dialog says
                WorktreeEffect::Blocks => return None,
                WorktreeEffect::Keeps => t!("app.impact.worktree_keeps", name = name, path = path),
                WorktreeEffect::Returns => t!("app.impact.worktree_returns", path = path),
                WorktreeEffect::Removed => t!("app.impact.worktree_removed", path = path),
            })
        })
        .collect()
}

fn remote(impact: &Impact) -> Vec<String> {
    let mut lines = vec![];
    if impact.remote.published > 0 {
        lines.push(t!("app.impact.remote_keeps", count = impact.remote.published));
    } else if impact.remote.sent_since {
        lines.push(t!("app.impact.remote_sent"));
    }
    for remote in &impact.remote.default_of {
        lines.push(t!("app.branch.delete_default", remote = remote));
    }
    if impact.remote.upstream_gone && impact.refs.iter().any(|reference| reference.orphaned > 0) {
        lines.push(t!("app.branch.delete_gone"));
    }
    lines
}
