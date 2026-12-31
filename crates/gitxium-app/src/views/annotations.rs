//! Remarks on lines of a diff, collected to hand them to an agent.

use gitxium_core::{
    annotate::{Annotation, Origin, Remark, as_text},
    handover::Decision,
    model::DiffSource,
    view::FileView,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        diff::{DiffLineRange, DiffSide},
        h_flex,
        notification::Notification,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, rems,
};

use super::{
    common,
    hosting::compose::{self, Compose},
};
use crate::{
    commands::{self, inspect},
    dialogs::choose,
    format,
    icons::IconName,
    state::{Op, RepoState, patch::copy_lines},
};

/// Names a diff the way an agent can find it again.
pub fn source_name(source: &DiffSource) -> String {
    match source {
        DiffSource::Unstaged => "unstaged changes".into(),
        DiffSource::Staged => "staged changes".into(),
        DiffSource::Worktree => "uncommitted changes".into(),
        DiffSource::Commit { id } => format!("commit {}", format::short_id(id)),
        DiffSource::Range { from, to, .. } => format!("{from}..{to}"),
        DiffSource::Local { commit, .. } => match commit {
            Some(id) => format!("compared with {}", format::short_id(id)),
            None => "unstaged changes".into(),
        },
        DiffSource::Restoring { id } => format!("going back to {}", format::short_id(id)),
    }
}

/// The selected lines as the beginning of a remark. `None` when they are not in the diff.
fn about(
    file: &FileView,
    range: &DiffLineRange,
    (source, origin): (String, Option<Origin>),
) -> Option<Remark> {
    // The signs come with the numbered copy: a path, then `number sign text`
    let copied = copy_lines(file, range, true);
    let code: Vec<String> = copied
        .lines()
        .skip(1)
        .filter_map(|line| Some(line.trim_start().split_once(' ')?.1.replacen(' ', "", 1)))
        .collect();
    if code.is_empty() {
        return None;
    }
    let (a, b) = (range.start(), range.end());
    // Across both sides only the line where the selection ends has a clear number
    let (low, high) = if range.side() == range.end_side() {
        (a.min(b), a.max(b))
    } else {
        (b, b)
    };
    Some(Remark {
        source,
        path: file.diff.change.path.clone(),
        old: range.end_side() == DiffSide::Original,
        start: u32::try_from(low).ok()?,
        end: u32::try_from(high).ok()?,
        code,
        text: String::new(),
        origin,
    })
}

/// Asks for a remark about the selected lines and keeps it. `source` names the diff, and where it came from if a
/// platform sent it.
pub fn add(
    repo: &Entity<RepoState>,
    file: &FileView,
    range: &DiffLineRange,
    source: (String, Option<Origin>),
    window: &mut Window,
    cx: &mut App,
) {
    let Some(remark) = about(file, range, source) else {
        window.push_notification(Notification::warning(t!("app.reason.no_lines")), cx);
        return;
    };
    let repo = repo.clone();
    let spec = Compose {
        title: t!("hosting.note.add_title", name = remark.path, line = remark.start),
        note: Some(t!("hosting.note.add_note")),
        text: Some((t!("hosting.note.text"), String::new())),
        needs_text: true,
        submit: t!("app.common.add"),
        ..Compose::default()
    };
    compose::open(
        spec,
        window,
        cx,
        |_, _| {},
        move |composed, _, cx| {
            let remark = Remark {
                text: composed.text,
                ..remark.clone()
            };
            change(&repo, cx, move |repo| repo.annotate(remark).map(drop));
        },
    );
}

pub(super) fn change(
    repo: &Entity<RepoState>,
    cx: &mut App,
    work: impl FnOnce(&gitxium_core::Repository) -> gitxium_core::Result<()> + Send + 'static,
) {
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet("annotate"), cx, move |repo, _, _| {
            work(repo)?;
            repo.annotations()
        })
    });
    let repo = repo.downgrade();
    cx.spawn(async move |cx| {
        if let Some(all) = work.await {
            let _ = repo.update(cx, |state, cx| {
                state.annotations = all;
                cx.notify();
            });
        }
    })
    .detach();
}

struct AnnotationsView {
    repo: Entity<RepoState>,
}

pub fn open(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let view = cx.new(|cx| {
        cx.observe(&repo, |_, _, cx| cx.notify()).detach();
        AnnotationsView { repo }
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(42.).to_pixels(window.rem_size()))
            .title(t!("hosting.note.title"))
            .child(view.clone())
    });
}

/// A button with the number of remarks, for the head of a diff. Nothing while there are none.
pub fn button(repo: &Entity<RepoState>, cx: &App) -> Option<Button> {
    let count = repo.read(cx).annotations.len();
    let repo = repo.clone();
    (count > 0).then(|| {
        Button::new("open-annotations")
            .small()
            .ghost()
            .icon(IconName::Pencil)
            .label(count.to_string())
            .tooltip(t!("hosting.note.title"))
            .accessibility_label(t!("hosting.note.title"))
            .on_click(move |_, window, cx| open(&repo, window, cx))
    })
}

impl AnnotationsView {
    fn text(&self, cx: &App) -> String {
        let state = self.repo.read(cx);
        let branch = state.status().and_then(|status| status.branch.as_deref());
        as_text(&state.repo.name(), branch, &state.annotations)
    }

    fn edit(&self, annotation: &Annotation, window: &mut Window, cx: &mut App) {
        let (repo, id) = (self.repo.clone(), annotation.id);
        let spec = Compose {
            title: t!("hosting.note.edit_title"),
            text: Some((t!("hosting.note.text"), annotation.remark.text.clone())),
            needs_text: true,
            submit: t!("app.common.save"),
            ..Compose::default()
        };
        compose::open(
            spec,
            window,
            cx,
            |_, _| {},
            move |composed, _, cx| {
                change(&repo, cx, move |repo| repo.edit_annotation(id, &composed.text));
            },
        );
    }

    /// Leaves the remarks as a note for whoever works on a task.
    fn send_to_task(&self, window: &mut Window, cx: &mut App) {
        let text = self.text(cx);
        window.close_dialog(cx);
        let repo = self.repo.clone();
        window.defer(cx, move |window, cx| {
            inspect(
                &repo,
                window,
                cx,
                |repo| repo.tasks(),
                move |repo, tasks, window, cx| {
                    if tasks.is_empty() {
                        window.push_notification(Notification::info(t!("hosting.note.no_tasks")), cx);
                        return;
                    }
                    let names = tasks.into_iter().map(|task| task.id).collect();
                    let repo = repo.clone();
                    choose(
                        t!("hosting.note.task_title"),
                        t!("hosting.note.task_note"),
                        names,
                        window,
                        cx,
                        move |id, _, cx| {
                            let (id, text) = (id.to_owned(), text.clone());
                            let op = Op {
                                undoable: false,
                                ..Op::new("handover.reply")
                            };
                            commands::run(&repo, op, cx, move |repo| {
                                repo.reply_to_task(&id, Some(Decision::ChangesWanted), &text)
                                    .map(drop)
                            });
                        },
                    );
                },
            );
        });
    }

    fn render_row(&self, annotation: &Annotation, cx: &mut Context<Self>) -> AnyElement {
        let remark = &annotation.remark;
        let lines = if remark.start == remark.end {
            remark.start.to_string()
        } else {
            format!("{}–{}", remark.start, remark.end)
        };
        let (id, changed) = (annotation.id, annotation.clone());
        v_flex()
            .id(SharedString::from(format!("annotation:{id}")))
            .test_support()
            .aria_label(remark.text.clone())
            .py_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_2()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("{}:{lines} · {}", remark.path, remark.source)),
                    )
                    .child(
                        common::icon_button("annotation-edit", IconName::Pencil, t!("hosting.note.edit"))
                            .on_click(
                                cx.listener(move |this, _, window, cx| this.edit(&changed, window, cx)),
                            ),
                    )
                    .child(
                        common::icon_button("annotation-remove", IconName::Trash, t!("app.common.remove"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                change(&this.repo, cx, move |repo| repo.remove_annotations(&[id]));
                            })),
                    ),
            )
            .child(div().text_sm().child(remark.text.clone()))
            .into_any_element()
    }
}

impl Render for AnnotationsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let all = self.repo.read(cx).annotations.clone();
        let rows: Vec<_> = all
            .iter()
            .map(|annotation| self.render_row(annotation, cx))
            .collect();
        let none = all.is_empty();
        let ids: Vec<u64> = all.iter().map(|annotation| annotation.id).collect();
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(if none {
                        t!("hosting.note.empty")
                    } else {
                        t!("hosting.note.note")
                    }),
            )
            .child(v_flex().max_h(rems(24.)).overflow_y_scrollbar().children(rows))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("annotations-clear")
                            .label(t!("hosting.note.clear"))
                            .disabled(none)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let ids = ids.clone();
                                change(&this.repo, cx, move |repo| repo.remove_annotations(&ids));
                            })),
                    )
                    .child(
                        Button::new("annotations-task")
                            .label(t!("hosting.note.to_task"))
                            .disabled(none)
                            .on_click(cx.listener(|this, _, window, cx| this.send_to_task(window, cx))),
                    )
                    .child(
                        Button::new("annotations-copy")
                            .primary()
                            .label(t!("hosting.note.copy"))
                            .disabled(none)
                            .on_click(cx.listener(|this, _, window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(this.text(cx)));
                                crate::hosting::copied(window, cx);
                            })),
                    ),
            )
    }
}
