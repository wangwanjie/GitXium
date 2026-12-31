//! Handing a folder, a file or a change over to another program.

use std::path::Path;

use gitxium_core::{
    GitError,
    model::DiffSource,
    tools::{Tool, ToolKind},
    version_copy::{Opener, opener_on_disk},
};
use gpui_kit::{
    Global,
    component::{WindowExt as _, notification::Notification},
};

use super::*;
use crate::{
    actions::{
        perform, registry,
        scene::Scene,
        target::{FileSource, Files, Object, Target},
    },
    desktop::OpenFiles,
    dialogs,
    settings::settings,
};

const COMPARING: &str = "desktop.tools.comparing";

/// Copies that another program may still show. They go when this application ends.
#[derive(Default)]
struct Shown(Vec<Box<dyn std::any::Any>>);

impl Global for Shown {}

pub fn tool_name(kind: ToolKind) -> String {
    match kind {
        ToolKind::Terminal => t!("desktop.tools.terminal"),
        ToolKind::Editor => t!("desktop.tools.editor"),
        ToolKind::Diff => t!("desktop.tools.diff"),
    }
}

/// The editor that is used as long as none was chosen.
#[derive(Default)]
struct FoundEditor(Option<String>);

impl Global for FoundEditor {}

/// Looks for the installed editors once, so that menus can name the one that will open.
pub fn find_editor(cx: &mut App) {
    // Names in tests must not depend on what is installed
    if cfg!(test) {
        return;
    }
    let work = cx.background_spawn(async { Tool::default_for(ToolKind::Editor) });
    cx.spawn(async move |cx| {
        if let Ok(tool) = work.await {
            cx.update(|cx| {
                cx.set_global(FoundEditor(Some(program_label(&tool))));
                cx.refresh_windows();
            });
        }
    })
    .detach();
}

/// What the program is called that opens files, as far as it is known.
pub fn editor_name(cx: &App) -> Option<String> {
    let chosen = settings(cx).desktop.tools.chosen(ToolKind::Editor);
    chosen
        .map(program_label)
        .or_else(|| cx.try_global::<FoundEditor>()?.0.clone())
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
        open_with(ToolKind::Editor, path_on_disk(root, &file.path), window, cx);
    }
}

/// A double click on a file in a list. It is about the file on disk, also in the list of an older version.
pub fn open_clicked(repo: &Entity<RepoState>, files: Files, window: &mut Window, cx: &mut App) {
    let object = Object::Files(files);
    if settings(cx).desktop.open_files == OpenFiles::Editor {
        perform(
            &registry::EDIT_OUTSIDE,
            Some(Target::new(repo, object)),
            window,
            cx,
        );
        return;
    }
    let check = registry::OPEN_FILE.check(&Scene::of(Some(repo.read(cx)), cx), Some(&object));
    if let Err(reason) = check {
        windows::refuse(reason, window, cx);
        return;
    }
    let Object::Files(files) = &object else {
        return;
    };
    let Some(file) = files.single() else {
        return;
    };
    let path = path_on_disk(repo.read(cx).path(), &file.path);
    let looked = cx.background_spawn(async move { opener_on_disk(&path).map(|opener| (opener, path)) });
    window
        .spawn(cx, async move |cx| {
            let looked = looked.await;
            let _ = cx.update(|window, cx| match looked {
                Ok((Opener::System, path)) => cx.open_with_system(&path),
                Ok((Opener::Editor, path)) => open_with(ToolKind::Editor, path, window, cx),
                Ok((Opener::Folder, path)) => {
                    cx.reveal_path(&path);
                    window.push_notification(Notification::info(t!("app.file.shown_in_folder")), cx);
                }
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}

/// Git's paths always use "/".
fn path_on_disk(root: PathBuf, path: &str) -> PathBuf {
    path.split('/').fold(root, |folder, part| folder.join(part))
}

fn change_of(files: &Files) -> DiffSource {
    match &files.source {
        FileSource::Staged => DiffSource::Staged,
        FileSource::Unstaged | FileSource::Conflicts => DiffSource::Unstaged,
        FileSource::Worktree => DiffSource::Worktree,
        FileSource::Commit(id) | FileSource::Tree(id) => DiffSource::Commit { id: id.clone() },
    }
}

/// Shows a change in the chosen program, or in a merge window of our own as long as none was chosen.
pub fn compare_with_tool(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    let Some(file) = files.single().cloned() else {
        return;
    };
    let source = change_of(files);
    let Some(tool) = settings(cx).desktop.tools.chosen(ToolKind::Diff).cloned() else {
        merge_change(repo, source, file.path, file.old_path, window, cx);
        return;
    };
    let work = repo.update(cx, |state, cx| {
        state.run(Op::quiet(COMPARING), cx, move |repo, cancel, _| {
            let pair = repo.diff_pair(&source, &file.path, file.old_path.as_deref(), cancel)?;
            tool.compare(repo.root(), &pair)?;
            Ok(pair)
        })
    });
    cx.spawn(async move |cx| {
        if let Some(pair) = work.await {
            cx.update(|cx| keep_copy(pair, cx));
        }
    })
    .detach();
}

/// Keeps a copy for as long as another program may show it.
pub fn keep_copy(copy: impl std::any::Any, cx: &mut App) {
    cx.default_global::<Shown>().0.push(Box::new(copy));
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
