//! How far a stopped rebase, cherry-pick or revert got, shown below the banner about it.

use gitxium_core::{
    model::Ongoing,
    rewrite::CommitTitle,
    sequence::{SequenceProgress, Stop},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, rems,
};

use crate::{format, settings::settings, state::RepoState};

fn stop_text(progress: &SequenceProgress, stop: Stop) -> String {
    match stop {
        Stop::Conflict => t!("app.sequence.stop_conflict"),
        Stop::Ready => t!("app.sequence.stop_ready"),
        Stop::NotStarted => t!("app.sequence.stop_not_started"),
        // Git leaves out an emptied commit when a rebase goes on, but not in the other cases
        Stop::Empty if progress.kind == Ongoing::Rebase => t!("app.sequence.stop_empty_rebase"),
        Stop::Empty => t!("app.sequence.stop_empty"),
    }
}

/// One line with the counts and the commit in progress. Everyday mode does without it.
pub fn panel(repo: &Entity<RepoState>, cx: &App) -> Option<AnyElement> {
    let state = repo.read(cx);
    if settings(cx).simple || state.status()?.ongoing.is_none() {
        return None;
    }
    let progress = state.sequence.value.clone().flatten()?;
    let mut parts = vec![t!("app.sequence.done", count = progress.done.len())];
    if let Some((title, stop)) = &progress.current {
        parts.push(t!("app.sequence.current", name = title.subject));
        parts.push(stop_text(&progress, *stop));
    }
    parts.push(t!("app.sequence.remaining", count = progress.remaining.len()));
    Some(
        h_flex()
            .id("sequence")
            .test_support()
            .role(gpui_kit::Role::Status)
            .flex_none()
            .px_3()
            .py_1()
            .gap_3()
            .mx_2()
            .mb_2()
            .rounded(cx.theme().radius_lg)
            .bg(cx.theme().foreground.opacity(0.06))
            .text_xs()
            .child(div().flex_1().min_w_0().child(parts.join(" · ")))
            .child(
                Button::new("sequence-details")
                    .xsmall()
                    .ghost()
                    .label(t!("app.sequence.details"))
                    .on_click(move |_, window, cx| show_details(&progress, window, cx)),
            )
            .into_any_element(),
    )
}

fn show_details(progress: &SequenceProgress, window: &mut Window, cx: &mut App) {
    let progress = progress.clone();
    window.open_dialog(cx, move |dialog, window, cx| {
        let part = |label: String, titles: &[CommitTitle], note: Option<String>| {
            v_flex()
                .gap_1()
                .child(div().font_medium().child(label))
                .children(titles.iter().map(|title| {
                    div()
                        .truncate()
                        .child(format!("{} {}", format::short_id(&title.id), title.subject))
                }))
                .children(note.map(|note| div().text_color(cx.theme().muted_foreground).child(note)))
        };
        let current = progress.current.as_ref().map(|(title, stop)| {
            part(
                t!("app.sequence.current_title"),
                std::slice::from_ref(title),
                Some(stop_text(&progress, *stop)),
            )
        });
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(36.).to_pixels(window.rem_size()))
            .title(t!("app.sequence.title"))
            .child(
                v_flex()
                    .id("sequence-list")
                    .test_support()
                    .gap_3()
                    .text_sm()
                    .child(
                        div().max_h(rems(24.)).overflow_y_scrollbar().child(
                            v_flex()
                                .gap_3()
                                .child(part(
                                    t!("app.sequence.done", count = progress.done.len()),
                                    &progress.done,
                                    None,
                                ))
                                .children(current)
                                .child(part(
                                    t!("app.sequence.remaining", count = progress.remaining.len()),
                                    &progress.remaining,
                                    None,
                                )),
                        ),
                    )
                    .child(
                        h_flex().justify_end().child(
                            Button::new("sequence-close")
                                .primary()
                                .label(t!("app.common.close"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    ),
            )
    });
}
