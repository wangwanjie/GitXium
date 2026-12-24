//! Notifications about finished operations and about changes made by others.

use gitxium_core::{ErrorCode, model::JournalEntry};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, IntoElement as _, ParentElement as _, WeakEntity, Window,
    component::{
        Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        notification::Notification,
    },
};

use crate::{
    commands, dialogs, format,
    state::{Completion, RepoState},
    views::{journal::actor_name, toolbar, workspace::Workspace},
};

/// Marks success notices, so a new one replaces the previous instead of piling up.
struct SuccessNotice;
struct ExternalNotice;

/// Reports how an operation ended, with "undo" or the details one click away.
pub fn notify_finished(
    state: &Entity<RepoState>,
    workspace: &WeakEntity<Workspace>,
    completion: &Completion,
    window: &mut Window,
    cx: &mut App,
) {
    let name = toolbar::op_name(completion.op.name, cx);
    if let Some(error) = completion.error.clone() {
        // The commit box asks for the missing name and email itself
        let asked = error.code == ErrorCode::IdentityMissing
            && matches!(completion.op.name, "commit" | "commit.amend");
        if asked || error.code == ErrorCode::Cancelled {
            return;
        }
        let title = t!("app.notice.failed", name = name);
        let message = format!("{}\n{}", format::error_title(&error), format::error_hint(&error));
        window.push_notification(
            Notification::error(message)
                .title(title)
                .autohide(false)
                .action(move |_, _, _| {
                    let error = error.clone();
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
    let repo = state.clone();
    let mut notice = Notification::success(t!("app.notice.done", name = name)).id::<SuccessNotice>();
    if let Some(entry) = completion.entry.clone() {
        notice = notice.content(view_record(workspace.clone(), entry));
    }
    // After a redo, undo is about the step that came back and not about the entry of the redo
    let entry = completion.entry.clone().filter(|_| completion.op.name != "redo");
    let undo = completion.op.name != "undo";
    // Without an entry nothing changed, and "undo" would take back an earlier step
    let offers_undo = completion.op.undoable && completion.entry.is_some();
    let notice = if offers_undo && completion.op.name != "checkpoint" {
        notice
            .action(move |_, _, cx| {
                let (repo, entry) = (repo.clone(), entry.clone());
                Button::new("notice-undo")
                    .small()
                    .label(if undo {
                        t!("app.common.undo")
                    } else {
                        t!("app.common.redo")
                    })
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        notice.dismiss(window, cx);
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

/// A link from a notice to the journal entry, where the step and everything around it can be taken back.
fn view_record(
    workspace: WeakEntity<Workspace>,
    entry: String,
) -> impl Fn(&mut Notification, &mut Window, &mut Context<Notification>) -> AnyElement + 'static {
    move |_, _, cx| {
        let (workspace, entry) = (workspace.clone(), entry.clone());
        h_flex()
            .child(
                Button::new("notice-record")
                    .xsmall()
                    .link()
                    .label(t!("app.notice.view_record"))
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        notice.dismiss(window, cx);
                        let (workspace, entry) = (workspace.clone(), entry.clone());
                        window.defer(cx, move |window, cx| {
                            let _ = workspace.update(cx, |workspace, cx| {
                                workspace.reveal_entry(&entry, window, cx);
                            });
                        });
                    })),
            )
            .into_any_element()
    }
}

pub fn notify_external(entry: &JournalEntry, window: &mut Window, cx: &mut App) {
    let text = t!(
        "app.notice.external",
        actor = actor_name(entry.actor),
        action = format::action(&entry.action, cx)
    );
    window.push_notification(Notification::info(text).id::<ExternalNotice>(), cx);
}
