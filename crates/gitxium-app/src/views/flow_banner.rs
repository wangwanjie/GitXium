//! Says that finishing a Git Flow branch has stopped, and how to go on.

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
    },
    div,
};

use crate::{
    actions::{perform, registry},
    state::RepoState,
};

pub fn panel(repo: &Entity<RepoState>, cx: &App) -> Option<AnyElement> {
    let pending = repo.read(cx).flow.value.as_ref()?.pending.clone()?;
    let text = match (&pending.target, pending.conflicts) {
        (Some(target), 1..) => t!(
            "repo.flow.stopped",
            name = pending.branch,
            target = target,
            count = pending.conflicts
        ),
        _ => t!("repo.flow.unfinished", name = pending.branch),
    };
    Some(
        h_flex()
            .id("flow-pending")
            .test_support()
            .role(gpui_kit::Role::Status)
            .flex_none()
            .px_3()
            .py_1()
            .gap_2()
            .mx_2()
            .mb_2()
            .rounded(cx.theme().radius_lg)
            .bg(cx.theme().foreground.opacity(0.06))
            .text_sm()
            .child(div().flex_1().min_w_0().child(text))
            .child(
                Button::new("flow-continue")
                    .xsmall()
                    .primary()
                    .label(t!("repo.flow.continue"))
                    .on_click(|_, window, cx| perform(&registry::FLOW_CONTINUE, None, window, cx)),
            )
            .child(
                Button::new("flow-abort")
                    .xsmall()
                    .label(t!("repo.flow.abort"))
                    .on_click(|_, window, cx| perform(&registry::FLOW_ABORT, None, window, cx)),
            )
            .into_any_element(),
    )
}
