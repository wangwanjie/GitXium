//! Comparing files and folders that need not belong to a repository. Each comparison gets a window of its own.

use gitxium_core::pairs::{Pair, PairSide, file_name};
use gpui_kit::component::notification::Notification;

use super::*;
use crate::{actions::target::Files, views::pair_window};

/// Asks for one file or folder; `None` when nothing was chosen.
pub(super) fn pick(
    folders: bool,
    title: String,
    window: &mut Window,
    cx: &mut App,
    then: impl FnOnce(PathBuf, &mut Window, &mut App) + 'static,
) {
    let picked = cx.prompt_for_paths(PathPromptOptions {
        files: !folders,
        directories: folders,
        multiple: false,
        prompt: Some(title.into()),
    });
    window
        .spawn(cx, async move |cx| {
            let answer = picked.await;
            let _ = cx.update(|window, cx| match answer {
                Ok(Ok(Some(mut paths))) => {
                    if let Some(path) = paths.pop() {
                        then(path, window, cx);
                    }
                }
                Ok(Err(_)) => {
                    use gpui_kit::component::WindowExt as _;
                    window.push_notification(Notification::error(t!("app.file.no_picker")), cx);
                }
                _ => {}
            });
        })
        .detach();
}

fn pick_two(folders: bool, window: &mut Window, cx: &mut App) {
    pick(
        folders,
        t!("diff.pair.pick_old"),
        window,
        cx,
        move |old, window, cx| {
            pick(
                folders,
                t!("diff.pair.pick_new"),
                window,
                cx,
                move |new, _, cx| {
                    pair_window::open_paths(old, new, cx);
                },
            );
        },
    );
}

pub fn compare_any_files(window: &mut Window, cx: &mut App) {
    pick_two(false, window, cx);
}

pub fn compare_any_folders(window: &mut Window, cx: &mut App) {
    pick_two(true, window, cx);
}

pub(super) fn full_path(repo: &Entity<RepoState>, files: &Files, cx: &App) -> Option<PathBuf> {
    Some(repo.read(cx).path().join(&files.single()?.path))
}

/// The chosen file on disk is the old side, the file picked now the new one.
pub fn compare_file_with(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    if let Some(path) = full_path(repo, files, cx) {
        pick(
            false,
            t!("diff.pair.pick_new"),
            window,
            cx,
            move |other, _, cx| {
                pair_window::open_paths(path, other, cx);
            },
        );
    }
}

pub fn compare_file_with_clipboard(
    repo: &Entity<RepoState>,
    files: &Files,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(path) = full_path(repo, files, cx) else {
        return;
    };
    let text = cx.read_from_clipboard().and_then(|item| item.text());
    let Some(text) = text.filter(|text| !text.is_empty()) else {
        windows::refuse(t!("diff.pair.no_clipboard"), window, cx);
        return;
    };
    let pair = Pair {
        name: file_name(&path),
        old: PairSide::File(path),
        new: PairSide::Text(text),
    };
    pair_window::open_pair(pair, cx);
}
