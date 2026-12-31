//! Putting text on the clipboard. Messages are read from git first, because the lists only hold subjects.

use gpui_kit::{
    ClipboardItem, Task,
    component::{WindowExt as _, notification::Notification},
};

use super::*;
use crate::dialogs;

/// The copy that is still being read. A later copy replaces it, so that a slow one cannot overwrite the clipboard.
#[derive(Default)]
struct Reading(Option<Task<()>>);

impl gpui_kit::Global for Reading {}

pub fn copy(text: String, window: &mut Window, cx: &mut App) {
    struct Copied;
    cx.default_global::<Reading>().0 = None;
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    let notice = Notification::info(t!("app.history.copied"));
    window.push_notification(notice.id::<Copied>(), cx);
}

/// Copies the full messages of these commits, separated by an empty line.
pub fn copy_commit_messages(
    repo: &Entity<RepoState>,
    commits: Vec<String>,
    window: &mut Window,
    cx: &mut App,
) {
    copy_read(repo, t!("app.reason.no_message"), window, cx, move |repo| {
        let mut messages = repo.commit_messages(&commits)?;
        messages.retain(|message| !message.trim().is_empty());
        Ok(Some(messages.join("\n\n")).filter(|text| !text.is_empty()))
    });
}

pub fn copy_tag_message(repo: &Entity<RepoState>, tag: String, window: &mut Window, cx: &mut App) {
    copy_read(repo, t!("app.reason.no_tag_message"), window, cx, move |repo| {
        repo.tag_message(&tag)
    });
}

/// Copies what `read` finds. With nothing to copy the clipboard keeps its content, and `missing` says why.
fn copy_read(
    repo: &Entity<RepoState>,
    missing: String,
    window: &mut Window,
    cx: &mut App,
    read: impl FnOnce(&Repository) -> Result<Option<String>> + Send + 'static,
) {
    let core = repo.read(cx).repo.clone();
    let found = cx.background_spawn(async move { read(&core) });
    let task = window.spawn(cx, async move |cx| {
        let found = found.await;
        // Fails only when the window is gone, and with it whoever asked
        let _ = cx.update(|window, cx| match found {
            Ok(Some(text)) => {
                // This task is finishing, so it must not be dropped by `copy` while it runs
                if let Some(task) = cx.default_global::<Reading>().0.take() {
                    task.detach();
                }
                copy(text, window, cx);
            }
            Ok(None) => windows::refuse(missing, window, cx),
            Err(error) => dialogs::show_error(error, window, cx),
        });
    });
    cx.default_global::<Reading>().0 = Some(task);
}
