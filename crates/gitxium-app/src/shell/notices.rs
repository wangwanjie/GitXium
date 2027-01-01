//! Notifications about finished operations and about changes made by others.

use gitxium_core::{ErrorCode, GitError, fixes, model::JournalEntry};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement as _, ParentElement as _, SharedString, Styled as _,
    WeakEntity, Window,
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
        v_flex,
    },
    prelude::FluentBuilder as _,
};

use super::Shell;
use crate::{
    commands, dialogs, format,
    state::{Completion, RepoState, WATCHING},
    views::{journal::actor_name, workspace::Workspace},
};

/// Marks success notices, so a new one replaces the previous instead of piling up.
struct SuccessNotice;
struct ExternalNotice;
/// Marks a failure by what it says, so the same one is shown once.
struct FailureNotice;

/// Where a notice comes from.
pub struct Source {
    pub state: Entity<RepoState>,
    pub workspace: WeakEntity<Workspace>,
    pub shell: WeakEntity<Shell>,
    /// Name of the repository when another tab is in front, so that nobody takes the notice for that one's.
    pub background: Option<String>,
}

impl Source {
    fn title(&self, text: String) -> String {
        match &self.background {
            Some(name) => format!("{name}: {text}"),
            None => text,
        }
    }
}

/// Reports how an operation ended, with "undo" or the details one click away.
pub fn notify_finished(source: Source, completion: &Completion, window: &mut Window, cx: &mut App) {
    let name = format::operation(&completion.op, cx);
    if completion.set_aside {
        commands::look_after_local_files(&source.state, cx);
    }
    if let Some(error) = completion.error.clone() {
        // The commit box asks for the missing name and email itself
        let asked = error.code == ErrorCode::IdentityMissing
            && matches!(completion.op.name, "commit" | "commit.amend");
        if asked || error.code == ErrorCode::Cancelled {
            return;
        }
        crate::diagnostics::note(Some(completion.op.name), &error, cx);
        let title = source.title(t!("app.notice.failed", name = name));
        let message = if completion.op.name == WATCHING {
            t!("app.watch.failed")
        } else {
            format!("{}\n{}", format::error_title(&error), format::error_hint(&error))
        };
        let (repo, op) = (source.state, completion.op.name);
        let retry = completion.retry.clone().filter(|_| commands::has_way_on(&error));
        let retry = retry.map(|retry| commands::Again::new(&repo, retry, cx));
        let (refused_in, refusal) = (repo.clone(), error.clone());
        let same = SharedString::from(format!("{title}\n{message}\n{}", error.message));
        window.push_notification(
            Notification::error(message)
                .id1::<FailureNotice>(same)
                .title(title)
                .autohide(false)
                .when(fixes::names_files(&error), |notice| {
                    notice.content(move |notice, _, cx| offer_removal(notice, &refused_in, &refusal, cx))
                })
                .action(move |_, _, cx| {
                    let error = error.clone();
                    if commands::has_way_on(&error) {
                        let (repo, retry) = (repo.clone(), retry.clone());
                        return Button::new("error-way-on")
                            .small()
                            .label(t!("local.way_on"))
                            .on_click(cx.listener(move |notice, _, window, cx| {
                                notice.dismiss(window, cx);
                                commands::show_way_on(&repo, op, error.clone(), retry.clone(), window, cx);
                            }));
                    }
                    Button::new("error-details")
                        .small()
                        .label(t!("app.common.show_details"))
                        .on_click(move |_, window, cx| dialogs::show_error(error.clone(), window, cx))
                }),
            cx,
        );
        return;
    }
    if completion.op.quiet {
        return;
    }
    let text = source.title(t!("app.notice.done", name = name));
    let (repo, shell) = (source.state, source.shell);
    let mut notice = Notification::success(text).id::<SuccessNotice>();
    if let Some(entry) = completion.entry.clone() {
        let (shell, repo) = (shell.clone(), repo.downgrade());
        notice = notice.content(view_record(shell, repo, source.workspace, entry));
    }
    // After a redo, undo is about the step that came back and not about the entry of the redo
    let entry = completion.entry.clone().filter(|_| completion.op.name != "redo");
    let undo = completion.op.name != "undo";
    // Without an entry nothing changed, and "undo" would take back an earlier step
    let offers_undo = completion.op.undoable && completion.entry.is_some();
    let notice = if offers_undo && completion.op.name != "checkpoint" {
        notice
            .action(move |_, _, cx| {
                let (repo, shell, entry) = (repo.clone(), shell.clone(), entry.clone());
                Button::new("notice-undo")
                    .small()
                    .label(if undo {
                        t!("app.common.undo")
                    } else {
                        t!("app.common.redo")
                    })
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        notice.dismiss(window, cx);
                        // Whatever is asked next has to be seen over the repository it is about
                        let _ = shell.update(cx, |shell, cx| {
                            shell.show_repo(&repo.downgrade(), window, cx);
                        });
                        if undo {
                            // The step this notice is about, never a newer one by someone else
                            match entry.clone() {
                                Some(id) => commands::undo_entry(&repo, id, window, cx),
                                None => commands::undo(&repo, window, cx),
                            }
                        } else {
                            commands::redo(&repo, cx);
                        }
                    }))
            })
            // An action normally pins a notice, but undo stays available in the toolbar
            .autohide(true)
    } else {
        notice
    };
    window.push_notification(notice, cx);
}

/// Names the file a server refused, with the way to take it out of the commits.
fn offer_removal(
    _: &Notification,
    repo: &Entity<RepoState>,
    error: &GitError,
    cx: &mut Context<Notification>,
) -> AnyElement {
    let named = fixes::refused_paths(error);
    let text = if named.is_empty() {
        t!("fixes.refused.unnamed")
    } else {
        t!("fixes.refused.named", files = named.join(", "))
    };
    let (repo, error) = (repo.clone(), error.clone());
    v_flex()
        .gap_2()
        .child(text)
        .child(
            h_flex().child(
                Button::new("take-out-refused")
                    .small()
                    .label(t!("fixes.file.command"))
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        notice.dismiss(window, cx);
                        commands::take_out_refused(&repo, error.clone(), window, cx);
                    })),
            ),
        )
        .into_any_element()
}

/// A link from a notice to the journal entry, where the step and everything around it can be taken back.
fn view_record(
    shell: WeakEntity<Shell>,
    repo: WeakEntity<RepoState>,
    workspace: WeakEntity<Workspace>,
    entry: String,
) -> impl Fn(&mut Notification, &mut Window, &mut Context<Notification>) -> AnyElement + 'static {
    move |_, _, cx| {
        let (shell, repo) = (shell.clone(), repo.clone());
        let (workspace, entry) = (workspace.clone(), entry.clone());
        h_flex()
            .child(
                Button::new("notice-record")
                    .xsmall()
                    .link()
                    .label(t!("app.notice.view_record"))
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        notice.dismiss(window, cx);
                        let (shell, repo) = (shell.clone(), repo.clone());
                        let (workspace, entry) = (workspace.clone(), entry.clone());
                        window.defer(cx, move |window, cx| {
                            let _ = shell.update(cx, |shell, cx| shell.show_repo(&repo, window, cx));
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.reveal_entry(&entry, window, cx);
                            });
                        });
                    })),
            )
            .into_any_element()
    }
}

pub fn notify_external(source: Source, entry: &JournalEntry, window: &mut Window, cx: &mut App) {
    let text = source.title(t!(
        "app.notice.external",
        actor = actor_name(entry.actor),
        action = format::action(&entry.action, cx)
    ));
    window.push_notification(Notification::info(text).id::<ExternalNotice>(), cx);
}
