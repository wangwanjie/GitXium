//! Exchanging changes as patch files. A patch is applied as a whole or not at all, after showing what does not fit.

use gitxium_core::patch::PatchSource;
use gpui_kit::{AppContext as _, component::notification::Notification};

use super::*;
use crate::{
    dialogs,
    views::patch_import::{self, Loaded},
};

/// A patch is read into memory as a whole.
const LARGEST: u64 = 64 << 20;

/// Asks where to save, then writes the patch.
pub fn export_patch(repo: &Entity<RepoState>, source: PatchSource, name: &str, _: &mut Window, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let repo = repo.clone();
    let folder = core.root().parent().unwrap_or(core.root()).to_owned();
    let chosen = cx.prompt_for_new_path(&folder, Some(&format!("{name}.patch")));
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(path))) = chosen.await else {
            return;
        };
        let written = cx
            .background_spawn(async move {
                core.save_patch(&source, &path)?;
                Ok::<_, gitxium_core::GitError>(path)
            })
            .await;
        cx.update(|cx| match written {
            Ok(path) => {
                let text = t!("app.patch.exported", path = path.display());
                windows::tell(&repo, Notification::success(text), cx);
            }
            Err(error) => windows::present(&repo, cx, |window, cx| dialogs::show_error(error, window, cx)),
        });
    })
    .detach();
}

/// Asks for a patch file, shows what it changes and what does not fit, and applies it when confirmed.
pub fn import_patch(repo: &Entity<RepoState>, _: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let chosen = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(t!("app.patch.choose").into()),
    });
    cx.spawn(async move |cx| {
        let Ok(Ok(Some(paths))) = chosen.await else {
            return;
        };
        if let Some(path) = paths.into_iter().next() {
            cx.update(|cx| check_patch(&repo, path, cx));
        }
    })
    .detach();
}

/// Reads the file once: what was checked is what gets applied, even if the file changes meanwhile.
pub fn check_patch(repo: &Entity<RepoState>, path: PathBuf, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let repo = repo.clone();
    let loaded = cx.background_spawn(async move {
        if std::fs::metadata(&path)?.len() > LARGEST {
            return Err(gitxium_core::GitError::invalid("the patch file is too large"));
        }
        Loaded::read(&core, std::fs::read(&path)?)
    });
    present_when(
        repo,
        async move { Some(loaded.await) },
        cx,
        |repo, loaded, window, cx| match loaded {
            Ok(loaded) => patch_import::open(repo, loaded, window, cx),
            Err(error) => dialogs::show_error(error, window, cx),
        },
    );
}

/// Exports commits: a single one to a file, several to one file or to a file each.
pub fn export_commits(repo: &Entity<RepoState>, commits: Vec<String>, window: &mut Window, cx: &mut App) {
    if let [only] = commits.as_slice() {
        let name = crate::format::short_id(only).to_owned();
        export_patch(repo, PatchSource::Commit { id: only.clone() }, &name, window, cx);
        return;
    }
    let repo = repo.clone();
    let (together, apart) = (t!("patch.one_file"), t!("patch.many_files"));
    let first = together.clone();
    choose(
        t!("patch.export_title", count = commits.len()),
        t!("patch.export_note"),
        vec![together, apart],
        window,
        cx,
        move |choice, window, cx| {
            if choice == first {
                let name = format!("{}-commits", commits.len());
                let ids = commits.clone();
                export_patch(&repo, PatchSource::Commits { ids }, &name, window, cx);
            } else {
                export_series(&repo, commits.clone(), cx);
            }
        },
    );
}

fn export_series(repo: &Entity<RepoState>, commits: Vec<String>, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        let Some(folder) = pick_folder(t!("patch.choose_folder"), cx).await else {
            return;
        };
        let shown = folder.clone();
        let written = cx
            .background_spawn(async move { core.save_patch_series(&commits, &folder) })
            .await;
        cx.update(|cx| match written {
            Ok(files) => {
                let text = t!("patch.exported_many", count = files.len(), path = shown.display());
                windows::tell(&repo, Notification::success(text), cx);
            }
            Err(error) => windows::present(&repo, cx, |window, cx| dialogs::show_error(error, window, cx)),
        });
    })
    .detach();
}
