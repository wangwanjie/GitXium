//! Handing a folder, a file or a change over to another program.

use std::path::Path;

use gitxium_core::{
    GitError,
    model::DiffSource,
    tools::{Pair, Tool, ToolKind},
};
use gpui_kit::{
    Global,
    component::{WindowExt as _, notification::Notification},
};

use super::*;
use crate::{
    actions::target::{FileSource, Files},
    dialogs,
    settings::settings,
};

const COMPARING: &str = "desktop.tools.comparing";

/// Copies that another program may still show. They go when this application ends.
#[derive(Default)]
struct Shown(Vec<Pair>);

impl Global for Shown {}

pub fn tool_name(kind: ToolKind) -> String {
    match kind {
        ToolKind::Terminal => t!("desktop.tools.terminal"),
        ToolKind::Editor => t!("desktop.tools.editor"),
        ToolKind::Diff => t!("desktop.tools.diff"),
    }
}

/// Nothing suitable is installed or the chosen program is gone: the way out is in the settings.
fn explain(kind: ToolKind, error: GitError, window: &mut Window, cx: &mut App) {
    use gitxium_core::ErrorCode::NotFound;
    if error.code == NotFound {
        let text = t!("desktop.tools.not_found", name = tool_name(kind));
        window.push_notification(Notification::warning(text), cx);
    } else {
        dialogs::show_error(error, window, cx);
    }
}

pub fn open_with(kind: ToolKind, path: PathBuf, window: &mut Window, cx: &mut App) {
    let chosen = settings(cx).desktop.tools.chosen(kind).cloned();
    let work = cx.background_spawn(async move {
        let tool = chosen.map_or_else(|| Tool::default_for(kind), Ok)?;
        tool.open(&path)
    });
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = work.await {
                let _ = cx.update(|window, cx| explain(kind, error, window, cx));
            }
        })
        .detach();
}

/// Opens folders in the terminal program of the system or the one the user has chosen.
pub fn open_terminal_program(folders: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    for folder in folders {
        open_with(ToolKind::Terminal, folder, window, cx);
    }
}

/// Shows something that was named in the output of a program: files in the editor, folders in the file manager. It is
/// never left to the system, which would run a program.
pub fn show_path(path: PathBuf, window: &mut Window, cx: &mut App) {
    let looked = cx.background_spawn(async move { (path.is_dir(), path) });
    window
        .spawn(cx, async move |cx| {
            let (is_folder, path) = looked.await;
            let _ = cx.update(|window, cx| {
                if is_folder {
                    cx.reveal_path(&path);
                } else {
                    open_with(ToolKind::Editor, path, window, cx);
                }
            });
        })
        .detach();
}

pub fn open_files_with(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    let root = repo.read(cx).path();
    if let Some(file) = files.single() {
        // Git's paths always use "/"
        let path = file
            .path
            .split('/')
            .fold(root, |path: PathBuf, part| path.join(part));
        open_with(ToolKind::Editor, path, window, cx);
    }
}

fn change_of(files: &Files) -> DiffSource {
    match &files.source {
        FileSource::Staged => DiffSource::Staged,
        FileSource::Unstaged | FileSource::Conflicts => DiffSource::Unstaged,
        FileSource::Worktree => DiffSource::Worktree,
        FileSource::Commit(id) | FileSource::Tree(id) => DiffSource::Commit { id: id.clone() },
    }
}

/// Shows a change in the chosen diff program.
pub fn compare_with_tool(repo: &Entity<RepoState>, files: &Files, _: &mut Window, cx: &mut App) {
    let Some(file) = files.single().cloned() else {
        return;
    };
    let source = change_of(files);
    let chosen = settings(cx).desktop.tools.chosen(ToolKind::Diff).cloned();
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet(COMPARING), cx, move |repo, cancel, _| {
            let tool = chosen.map_or_else(|| Tool::default_for(ToolKind::Diff), Ok)?;
            let pair = repo.diff_pair(&source, &file.path, file.old_path.as_deref(), cancel)?;
            tool.compare(repo.root(), &pair)?;
            Ok(pair)
        })
    });
    cx.spawn(async move |cx| {
        if let Some(pair) = work.await {
            cx.update(|cx| cx.default_global::<Shown>().0.push(pair));
        }
    })
    .detach();
}

/// Copies are temporary files, and quitting does not run their destructors by itself.
pub fn forget_copies(cx: &mut App) {
    if cx.has_global::<Shown>() {
        cx.global_mut::<Shown>().0.clear();
    }
}

pub fn program_label(tool: &Tool) -> String {
    if tool.name.is_empty() {
        let name = Path::new(&tool.program).file_name();
        name.map_or_else(
            || tool.program.clone(),
            |name| name.to_string_lossy().into_owned(),
        )
    } else {
        tool.name.clone()
    }
}
