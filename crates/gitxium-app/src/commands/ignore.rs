//! Leaving files out for good: every rule is offered with what it would hide.

use gitxium_core::ignore::{IgnoreKind, IgnorePreview, Ignored};
use gpui_kit::{
    AppContext as _, ParentElement as _, SharedString, Styled as _,
    component::{ActiveTheme as _, WindowExt as _, scroll::ScrollableElement as _, v_flex},
    div, rems,
};

use super::*;
use crate::dialogs;

/// Ignored files listed at most.
const LISTED: usize = 500;

/// Offers the rules for one new file, each with its effect.
pub fn ignore_file(repo: &Entity<RepoState>, path: String, window: &mut Window, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let repo = repo.clone();
    let name = path.clone();
    let previews = cx.background_spawn(async move {
        [IgnoreKind::File, IgnoreKind::Folder, IgnoreKind::Ending]
            .into_iter()
            .filter(|kind| gitxium_core::ignore::ignore_rule(&path, *kind).is_some())
            .map(|kind| core.preview_ignore(&path, kind))
            .collect::<Result<Vec<_>>>()
    });
    window
        .spawn(cx, async move |cx| {
            let previews = previews.await;
            let _ = cx.update(|window, cx| match previews {
                Ok(previews) => offer(&repo, &name, previews, window, cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}

fn describe(preview: &IgnorePreview) -> String {
    let mut text = t!(
        "app.ignore.rule",
        rule = preview.rule,
        count = preview.hidden.len()
    );
    if !preview.tracked.is_empty() {
        text.push_str(&t!("app.ignore.tracked", count = preview.tracked.len()));
    }
    text
}

fn offer(
    repo: &Entity<RepoState>,
    name: &str,
    previews: Vec<IgnorePreview>,
    window: &mut Window,
    cx: &mut App,
) {
    let rules: Vec<(String, String)> = previews
        .iter()
        .map(|preview| (describe(preview), preview.rule.clone()))
        .collect();
    let repo = repo.clone();
    choose(
        t!("app.ignore.title", name = name),
        t!("app.ignore.note"),
        rules.iter().map(|(text, _)| text.clone()).collect(),
        window,
        cx,
        move |chosen, _, cx| {
            let Some((_, rule)) = rules.iter().find(|(text, _)| text == chosen) else {
                return;
            };
            let rule = rule.clone();
            run(&repo, Op::new("ignore.add"), cx, move |repo| {
                repo.add_ignore_rule(&rule)
            });
        },
    );
}

/// Lists what is left out and which rule does it.
pub fn show_ignored(repo: &Entity<RepoState>, window: &mut Window, cx: &mut App) {
    let core = repo.read(cx).repo.clone();
    let ignored = cx.background_spawn(async move { core.ignored(LISTED) });
    window
        .spawn(cx, async move |cx| {
            let ignored = ignored.await;
            let _ = cx.update(|window, cx| match ignored {
                Ok((files, more)) => list(files, more, window, cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}

fn list(files: Vec<Ignored>, more: bool, window: &mut Window, cx: &mut App) {
    let note: SharedString = if files.is_empty() {
        t!("app.ignore.none").into()
    } else if more {
        t!("app.ignore.first", count = files.len()).into()
    } else {
        t!("app.ignore.count", count = files.len()).into()
    };
    let rows: std::rc::Rc<[(SharedString, SharedString)]> = files
        .into_iter()
        .map(|file| {
            let reason = t!(
                "app.ignore.reason",
                pattern = file.pattern,
                file = file.source,
                line = file.line
            );
            (file.path.into(), reason.into())
        })
        .collect();
    window.open_dialog(cx, move |dialog, window, cx| {
        let muted = cx.theme().muted_foreground;
        dialog
            .w(rems(36.).to_pixels(window.rem_size()))
            .title(t!("app.command.ignored"))
            .child(
                v_flex()
                    .gap_3()
                    .text_sm()
                    .child(div().text_color(muted).child(note.clone()))
                    .child(v_flex().max_h(rems(22.)).gap_2().overflow_y_scrollbar().children(
                        rows.iter().map(|(path, reason)| {
                            v_flex()
                                .child(div().child(path.clone()))
                                .child(div().text_xs().text_color(muted).child(reason.clone()))
                        }),
                    )),
            )
    });
}
