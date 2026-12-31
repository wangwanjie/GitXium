//! Taking files out of a version: back into the folder, into the index, or somewhere else.

use gitxium_core::{Repository, impact::Change, runner::Cancel, tools::ToolKind, version_copy::Opener};
use gpui_kit::component::{WindowExt as _, notification::Notification};

use super::*;
use crate::actions::target::{FileSource, Files};

const EXPORTING: &str = "app.file.exporting";
const OPENING: &str = "app.file.opening_version";

/// Which version of a file that a commit changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    This,
    /// The one the commit replaced or deleted, under the name it had then.
    Before,
}

/// Revision and paths of the files in it.
fn find(files: &Files, version: Version) -> Option<(String, Vec<String>)> {
    let (FileSource::Commit(id) | FileSource::Tree(id)) = &files.source else {
        return None;
    };
    let all = files.files.iter();
    Some(match version {
        Version::This => (id.clone(), all.map(|file| file.path.clone()).collect()),
        Version::Before => (
            format!("{id}^"),
            all.map(|file| file.old_path.as_ref().unwrap_or(&file.path).clone())
                .collect(),
        ),
    })
}

/// The same for commands that take one file.
fn find_one(files: &Files) -> Option<(String, String)> {
    let (revision, mut paths) = find(files, Version::This)?;
    paths
        .pop()
        .filter(|_| paths.is_empty())
        .map(|path| (revision, path))
}

pub fn restore_from(
    repo: &Entity<RepoState>,
    files: &Files,
    version: Version,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some((revision, mut paths)) = find(files, version) {
        let change = match paths.len() {
            0 => return,
            1 => Change::RestoreFile {
                revision,
                path: paths.remove(0),
            },
            _ => Change::RestoreFiles { revision, paths },
        };
        request(repo, change, window, cx);
    }
}

/// Only stages the versions; the files on disk stay.
pub fn restore_staged(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    if let Some((revision, mut paths)) = find(files, Version::This) {
        let change = match paths.len() {
            0 => return,
            1 => Change::StageFile {
                revision,
                path: paths.remove(0),
            },
            _ => Change::StageFiles { revision, paths },
        };
        request(repo, change, window, cx);
    }
}

/// Opens a temporary copy of the version in another program.
pub fn open_version(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    if let Some((revision, path)) = find_one(files) {
        open_copy(repo, move |_, _| Ok((revision, path)), window, cx);
    }
}

/// The same for a commit in the history of a file, which may have had another name then.
pub fn open_version_of(
    repo: &Entity<RepoState>,
    commit: String,
    path: String,
    window: &mut Window,
    cx: &mut App,
) {
    let find = move |repo: &Repository, cancel: &Cancel| {
        let then = repo.path_in_commit(&commit, &path, cancel)?;
        Ok((commit, then))
    };
    open_copy(repo, find, window, cx);
}

fn open_copy(
    repo: &Entity<RepoState>,
    find: impl FnOnce(&Repository, &Cancel) -> gitxium_core::Result<(String, String)> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet(OPENING), cx, move |repo, cancel, _| {
            let (revision, path) = find(repo, cancel)?;
            repo.version_copy(&revision, &path, cancel)
        })
    });
    window
        .spawn(cx, async move |cx| {
            // A failure is reported like that of any other operation
            let Some(copy) = work.await else {
                return;
            };
            let _ = cx.update(|window, cx| {
                match copy.opener {
                    Opener::Editor => open_with(ToolKind::Editor, copy.path.clone(), window, cx),
                    Opener::System => cx.open_with_system(&copy.path),
                    Opener::Folder => {
                        cx.reveal_path(&copy.path);
                        window.push_notification(Notification::info(t!("app.file.version_is_program")), cx);
                    }
                }
                keep_copy(copy, cx);
            });
        })
        .detach();
}

/// Asks where to save copies, which has to be outside the repository. Several go into a folder, below their own folders.
pub fn export_files(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    if files.files.len() == 1 {
        export_file(repo, files, window, cx);
        return;
    }
    let Some((revision, paths)) = find(files, Version::This) else {
        return;
    };
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let Some(folder) = pick_folder(t!("past.files.export_to"), cx).await else {
            return;
        };
        let (saved, count) = (folder.clone(), paths.len());
        let work = repo.update(cx, |state, cx| {
            state.run(Op::quiet(EXPORTING), cx, move |repo, cancel, _| {
                repo.export_files(&revision, &paths, &folder, cancel)
            })
        });
        // A failure is reported like that of any other operation
        if work.await.is_some() {
            let text = t!("past.files.exported", count = count, path = saved.display());
            cx.update(|cx| windows::tell(&repo, Notification::success(text), cx));
        }
    })
    .detach();
}

fn export_file(repo: &Entity<RepoState>, files: &Files, _: &mut Window, cx: &mut App) {
    let Some((revision, path)) = find_one(files) else {
        return;
    };
    let root = repo.read(cx).path();
    let folder = root.parent().unwrap_or(&root);
    let picked = cx.prompt_for_new_path(folder, Some(crate::format::split_path(&path).1));
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let target = match picked.await {
            Ok(Ok(Some(target))) => target,
            Ok(Err(_)) => {
                let notice = Notification::error(t!("app.file.no_picker"));
                cx.update(|cx| windows::tell(&repo, notice, cx));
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
        if work.await.is_some() {
            let text = t!("app.file.exported", path = saved.display());
            cx.update(|cx| windows::tell(&repo, Notification::success(text), cx));
        }
    })
    .detach();
}
