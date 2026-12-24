//! Taking one file out of a version: back into the folder, into the index, or somewhere else.

use gitxium_core::impact::Change;
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;
use crate::actions::target::{FileSource, Files};

const EXPORTING: &str = "app.file.exporting";

/// Which version of a file that a commit changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    This,
    /// The one the commit replaced or deleted, under the name it had then.
    Before,
}

/// Revision and path of the only file.
fn find(files: &Files, version: Version) -> Option<(String, String)> {
    let (FileSource::Commit(id) | FileSource::Tree(id)) = &files.source else {
        return None;
    };
    let file = files.single()?;
    Some(match version {
        Version::This => (id.clone(), file.path.clone()),
        Version::Before => (
            format!("{id}^"),
            file.old_path.as_ref().unwrap_or(&file.path).clone(),
        ),
    })
}

pub fn restore_from(
    repo: &Entity<RepoState>,
    files: &Files,
    version: Version,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some((revision, path)) = find(files, version) {
        restore_file(repo, revision, path, window, cx);
    }
}

/// Only stages the version; the file on disk stays.
pub fn restore_staged(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    if let Some((revision, path)) = find(files, Version::This) {
        request(repo, Change::StageFile { revision, path }, window, cx);
    }
}

/// Asks where to save a copy, which has to be outside the repository.
pub fn export_file(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    let Some((revision, path)) = find(files, Version::This) else {
        return;
    };
    let root = repo.read(cx).path();
    let folder = root.parent().unwrap_or(&root);
    let picked = cx.prompt_for_new_path(folder, Some(crate::format::split_path(&path).1));
    let repo = repo.downgrade();
    window
        .spawn(cx, async move |cx| {
            let target = match picked.await {
                Ok(Ok(Some(target))) => target,
                Ok(Err(_)) => {
                    let _ = cx.update(|window, cx| {
                        window.push_notification(Notification::error(t!("app.file.no_picker")), cx);
                    });
                    return;
                }
                _ => return,
            };
            let saved = target.clone();
            let work = repo.update(cx, |state, cx| {
                state.run(Op::quiet(EXPORTING), cx, move |repo, cancel, _| {
                    repo.export_file(&revision, &path, &target, cancel)
                })
            });
            // A failure is reported like that of any other operation
            if let Ok(work) = work
                && work.await.is_some()
            {
                let _ = cx.update(|window, cx| {
                    let text = t!("app.file.exported", path = saved.display());
                    window.push_notification(Notification::success(text), cx);
                });
            }
        })
        .detach();
}
