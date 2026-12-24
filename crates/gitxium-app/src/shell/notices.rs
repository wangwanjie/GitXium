//! Notifications about finished operations and about changes made by others.

use gitxium_core::{ErrorCode, model::JournalEntry};
use gitxium_i18n::{action_name, t};
use gpui_kit::{
    App, Entity, Window,
    component::{Sizable as _, WindowExt as _, button::Button, notification::Notification},
};

use crate::{
    commands, dialogs, format,
    state::{Completion, RepoState},
    views::{journal::actor_name, toolbar},
};

/// Marks success notices, so a new one replaces the previous instead of piling up.
struct SuccessNotice;
struct ExternalNotice;

/// Reports how an operation ended, with "undo" or the details one click away.
pub fn notify_finished(
    state: &Entity<RepoState>,
    completion: &Completion,
    window: &mut Window,
    cx: &mut App,
) {
    let name = toolbar::op_name(completion.op.name);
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
    let notice = Notification::success(t!("app.notice.done", name = name)).id::<SuccessNotice>();
    let undo = completion.op.name != "undo";
    let notice = if completion.op.undoable && completion.op.name != "checkpoint" {
        notice
            .action(move |_, _, cx| {
                let repo = repo.clone();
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
                            commands::undo(&repo, cx);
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

pub fn notify_external(entry: &JournalEntry, window: &mut Window, cx: &mut App) {
    let text = t!(
        "app.notice.external",
        actor = actor_name(entry.actor),
        action = action_name(&entry.action)
    );
    window.push_notification(Notification::info(text).id::<ExternalNotice>(), cx);
}
