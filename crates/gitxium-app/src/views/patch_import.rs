//! Bringing in a patch file: as changes on disk or, when it carries commits, as those commits. Every choice is checked
//! before it can be carried out.

use std::sync::Arc;

use gitxium_core::{
    GitError, Repository, Result,
    mailbox::{PatchMail, is_mailbox},
    patch::{ApplyOptions, PatchCheck},
};
use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        dialog::DialogId,
        h_flex,
        radio::{Radio, RadioGroup},
        scroll::ScrollableElement as _,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::rebase_plan::warning;
use crate::{
    commands, format,
    settings::settings,
    state::{Op, RepoState},
};

/// Commits listed before the rest is only counted.
const MAX_LISTED: usize = 8;

/// A patch as it was read, so that what is checked is what gets applied even if the file changes.
pub struct Loaded {
    patch: Arc<[u8]>,
    mails: Vec<PatchMail>,
    check: PatchCheck,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Mode {
    /// Makes the commits the patch carries.
    commits: bool,
    reverse: bool,
    three_way: bool,
}

impl Mode {
    fn options(self) -> ApplyOptions {
        ApplyOptions {
            staged: self.commits,
            reverse: self.reverse && !self.commits,
            three_way: self.three_way,
        }
    }
}

impl Loaded {
    pub fn read(repo: &Repository, patch: Vec<u8>) -> Result<Self> {
        let mails = if is_mailbox(&patch) {
            repo.read_mailbox(&patch)?
        } else {
            vec![]
        };
        let mode = Mode {
            commits: !mails.is_empty(),
            ..Mode::default()
        };
        let check = repo.check_patch_with(&patch, mode.options())?;
        Ok(Self {
            patch: patch.into(),
            mails,
            check,
        })
    }
}

pub struct PatchView {
    repo: Entity<RepoState>,
    patch: Arc<[u8]>,
    mails: Vec<PatchMail>,
    mode: Mode,
    /// `None` while the present choice is being checked.
    check: Option<std::result::Result<PatchCheck, GitError>>,
    checking: Task<()>,
    dialog: Option<DialogId>,
}

pub fn open(repo: &Entity<RepoState>, loaded: Loaded, window: &mut Window, cx: &mut App) {
    let view = cx.new(|_| PatchView {
        repo: repo.clone(),
        mode: Mode {
            commits: !loaded.mails.is_empty(),
            ..Mode::default()
        },
        patch: loaded.patch,
        mails: loaded.mails,
        check: Some(Ok(loaded.check)),
        checking: Task::ready(()),
        dialog: None,
    });
    let shown = view.clone();
    let id = window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(38.).to_pixels(window.rem_size()))
            .title(t!("app.patch.title"))
            .on_ok(|_, _, _| false)
            .child(shown.clone())
    });
    view.update(cx, |view, _| view.dialog = Some(id));
}

impl PatchView {
    fn set_mode(&mut self, mode: Mode, cx: &mut Context<Self>) {
        self.mode = mode;
        self.check = None;
        let (repo, patch) = (self.repo.read(cx).repo.clone(), self.patch.clone());
        let check = cx.background_spawn(async move { repo.check_patch_with(&patch, mode.options()) });
        // Replacing the task drops the answer for the choice before
        self.checking = cx.spawn(async move |this, cx| {
            let check = check.await;
            let _ = this.update(cx, |this, cx| {
                this.check = Some(check);
                cx.notify();
            });
        });
        cx.notify();
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.dialog.take() {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn apply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A second click while the dialog fades out must not start it again
        if self.dialog.is_none() {
            return;
        }
        self.close(window, cx);
        let (patch, mode) = (self.patch.clone(), self.mode);
        let name = match mode {
            Mode { commits: true, .. } => "patch.am",
            Mode { reverse: true, .. } => "patch.reverse",
            _ => "patch.apply",
        };
        commands::run(&self.repo.clone(), Op::new(name), cx, move |repo| {
            if mode.commits {
                repo.apply_mailbox(&patch, mode.three_way)
            } else {
                repo.apply_patch_with(&patch, mode.options())
            }
        });
    }

    fn render_mails(&self, cx: &App) -> impl IntoElement + use<> {
        let more = self.mails.len().saturating_sub(MAX_LISTED);
        v_flex()
            .text_color(cx.theme().muted_foreground)
            .children(self.mails.iter().take(MAX_LISTED).map(|mail| {
                div()
                    .truncate()
                    .child(format!("{} · {}", mail.subject, mail.author))
            }))
            .when(more > 0, |this| this.child(t!("app.publish.more", count = more)))
    }
}

impl Render for PatchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.mode;
        let simple = settings(cx).simple;
        let fits = matches!(&self.check, Some(Ok(check)) if check.fits());
        // With a merge, files that changed since are combined instead of refused
        let ready = fits;
        let note = match &self.check {
            None => t!("patch.checking"),
            Some(Err(error)) => format::error_details(error),
            Some(Ok(check)) if !check.fits() => {
                let failing = check.files.iter().filter(|file| file.problem.is_some()).count();
                t!("app.patch.does_not_fit", count = failing.max(1))
            }
            Some(Ok(_)) if mode.commits => t!("patch.commits_effect", count = self.mails.len()),
            Some(Ok(check)) if mode.three_way => t!("patch.merge_effect", count = check.files.len()),
            Some(Ok(check)) => t!("app.patch.fits", count = check.files.len()),
        };
        let (files, problems) = match &self.check {
            Some(Ok(check)) => (check.files.clone(), check.problems.clone()),
            _ => (vec![], vec![]),
        };
        let danger = cx.theme().danger;
        v_flex()
            .id("patch-view")
            .test_support()
            .gap_3()
            .text_sm()
            .when(!self.mails.is_empty(), |this| {
                this.child(
                    RadioGroup::vertical("patch-mode")
                        .selected_index(Some(usize::from(!mode.commits)))
                        .child(
                            Radio::new("patch-commits")
                                .label(t!("patch.as_commits", count = self.mails.len())),
                        )
                        .child(Radio::new("patch-changes").label(t!("patch.as_changes")))
                        .on_click(cx.listener(move |this, ix: &usize, _, cx| {
                            this.set_mode(
                                Mode {
                                    commits: *ix == 0,
                                    ..this.mode
                                },
                                cx,
                            );
                        })),
                )
                .child(self.render_mails(cx))
            })
            .when(!simple, |this| {
                this.child(
                    Checkbox::new("patch-merge")
                        .label(t!("patch.three_way"))
                        .checked(mode.three_way)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            let mode = Mode {
                                three_way: *checked,
                                ..this.mode
                            };
                            this.set_mode(mode, cx);
                        })),
                )
                .child(
                    Checkbox::new("patch-reverse")
                        .label(if mode.commits {
                            t!("patch.reverse_changes_only")
                        } else {
                            t!("patch.reverse")
                        })
                        .checked(mode.reverse && !mode.commits)
                        .disabled(mode.commits)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            let mode = Mode {
                                reverse: *checked,
                                ..this.mode
                            };
                            this.set_mode(mode, cx);
                        })),
                )
            })
            .child(
                div()
                    .id("patch-note")
                    .test_support()
                    .aria_label(note.clone())
                    .child(note),
            )
            .children(problems.into_iter().map(|problem| warning(problem, cx)))
            .child(
                v_flex()
                    .max_h(rems(16.))
                    .gap_1()
                    .overflow_y_scrollbar()
                    .children(files.into_iter().map(|file| {
                        let name = match (file.additions, file.deletions) {
                            (Some(added), Some(removed)) => {
                                format!("{}  +{added} −{removed}", file.path)
                            }
                            _ => file.path.clone(),
                        };
                        v_flex().child(name).children(
                            file.problem
                                .map(|text| div().text_xs().text_color(danger).child(text)),
                        )
                    })),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .when(ready, |this| {
                        this.child(
                            Button::new("cancel")
                                .label(t!("app.common.cancel"))
                                .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                        )
                    })
                    .child(if ready {
                        Button::new("ok")
                            .primary()
                            .label(match mode {
                                Mode { commits: true, .. } => {
                                    t!("patch.make_commits", count = self.mails.len())
                                }
                                Mode { reverse: true, .. } => t!("patch.apply_reverse"),
                                _ => t!("app.patch.apply"),
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.apply(window, cx)))
                    } else {
                        Button::new("ok")
                            .label(t!("app.common.close"))
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx)))
                    }),
            )
    }
}
