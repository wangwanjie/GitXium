//! Exchanging changes as patch files. A patch is applied as a whole or not at all, after showing what does not fit.

use std::rc::Rc;

use gitxium_core::patch::{PatchCheck, PatchSource};
use gpui_kit::{
    AppContext as _, ParentElement as _, SharedString, Styled as _,
    component::{
        ActiveTheme as _, WindowExt as _, notification::Notification, scroll::ScrollableElement as _, v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::*;
use crate::dialogs;

/// A patch is read into memory as a whole.
const LARGEST: u64 = 64 << 20;

/// Asks where to save, then writes the patch.
pub fn export_patch(
    repo: &Entity<RepoState>,
    source: PatchSource,
    name: &str,
    window: &mut Window,
    cx: &mut App,
) {
    let core = repo.read(cx).repo.clone();
    let folder = core.root().parent().unwrap_or(core.root()).to_owned();
    let chosen = cx.prompt_for_new_path(&folder, Some(&format!("{name}.patch")));
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let written = cx
                .background_spawn(async move {
                    let patch = core.export_patch(&source)?;
                    std::fs::write(&path, patch)?;
                    Ok::<_, gitxium_core::GitError>(path)
                })
                .await;
            let _ = cx.update(|window, cx| match written {
                Ok(path) => window.push_notification(
                    Notification::success(t!("app.patch.exported", path = path.display())),
                    cx,
                ),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}

/// Asks for a patch file, shows what it changes and what does not fit, and applies it when confirmed.
pub fn import_patch(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let repo = repo.clone();
    let chosen = cx.prompt_for_paths(gpui_kit::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(t!("app.patch.choose").into()),
    });
    window
        .spawn(cx, async move |cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = cx.update(|window, cx| check_patch(&repo, path, window, cx));
        })
        .detach();
}

/// Reads the file once: what was checked is what gets applied, even if the file changes meanwhile.
pub fn check_patch(repo: &Entity<RepoState>, path: PathBuf, window: &mut Window, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let repo = repo.clone();
    let checked = cx.background_spawn(async move {
        if std::fs::metadata(&path)?.len() > LARGEST {
            return Err(gitxium_core::GitError::invalid("the patch file is too large"));
        }
        let patch = std::fs::read(&path)?;
        let check = core.check_patch(&patch, false)?;
        Ok((patch, check))
    });
    window
        .spawn(cx, async move |cx| {
            let checked = checked.await;
            let _ = cx.update(|window, cx| match checked {
                Ok((patch, check)) => confirm_patch(&repo, patch.into(), &check, window, cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}

fn confirm_patch(
    repo: &Entity<RepoState>,
    patch: Rc<[u8]>,
    check: &PatchCheck,
    window: &mut Window,
    cx: &mut App,
) {
    let repo = repo.clone();
    let fits = check.fits();
    let rows: Rc<[(SharedString, Option<SharedString>)]> = check
        .files
        .iter()
        .map(|file| {
            let name = match (file.additions, file.deletions) {
                (Some(added), Some(removed)) => format!("{}  +{added} −{removed}", file.path),
                _ => file.path.clone(),
            };
            (name.into(), file.problem.clone().map(Into::into))
        })
        .chain(
            check
                .problems
                .iter()
                .map(|problem| (problem.clone().into(), None)),
        )
        .collect();
    let failing = check.files.iter().filter(|file| file.problem.is_some()).count();
    let note: SharedString = if fits {
        t!("app.patch.fits", count = check.files.len()).into()
    } else {
        t!("app.patch.does_not_fit", count = failing.max(1)).into()
    };
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let (repo, patch) = (repo.clone(), patch.clone());
        let danger = cx.theme().danger;
        let alert = alert
            .width(rems(34.).to_pixels(window.rem_size()))
            .title(t!("app.patch.title"))
            .child(
                v_flex().gap_3().text_sm().child(note.clone()).child(
                    v_flex()
                        .max_h(rems(18.))
                        .gap_1()
                        .overflow_y_scrollbar()
                        .children(rows.iter().map(|(name, problem)| {
                            v_flex()
                                .child(name.clone())
                                .when_some(problem.clone(), |this, problem| {
                                    this.child(div().text_xs().text_color(danger).child(problem))
                                })
                        })),
                ),
            );
        if !fits {
            return alert.ok_text(t!("app.common.close"));
        }
        alert
            .confirm()
            .ok_text(t!("app.patch.apply"))
            .cancel_text(t!("app.common.cancel"))
            .on_ok(move |_, _, cx| {
                let patch = patch.to_vec();
                run(&repo, Op::new("patch.apply"), cx, move |repo| {
                    repo.apply_patch(&patch, false)
                });
                true
            })
    });
}
