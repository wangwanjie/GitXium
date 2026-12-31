//! Reminds of changes that were left on the current branch, and puts them back with one click. Read from the stashes,
//! so it is still there after a restart.

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement as _, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
    },
    div,
};

use crate::{
    actions::{
        perform, registry,
        target::{Object, Target},
    },
    format,
    icons::IconName,
    state::RepoState,
};

pub fn banner(repo: &Entity<RepoState>, cx: &App) -> Option<AnyElement> {
    let state = repo.read(cx);
    let stash = state.waiting()?;
    let status = state.status()?;
    // Whatever is unfinished comes first, and has a banner of its own
    let settled = status.ongoing.is_none() && status.conflicts.is_empty();
    let text = t!("branch_sync.waiting.banner", time = format::relative(stash.time));
    let target = Target::new(repo, Object::Stash(stash.clone()));
    Some(
        h_flex()
            .id("changes-waiting")
            .test_support()
            .role(gpui_kit::Role::Status)
            .flex_none()
            .px_3()
            .py_2()
            .gap_3()
            .mx_2()
            .mb_2()
            .rounded(cx.theme().radius_lg)
            .bg(cx.theme().foreground.opacity(0.06))
            .text_sm()
            .child(Icon::new(IconName::Archive).text_color(cx.theme().warning))
            .child(div().flex_1().min_w_0().child(text))
            .child(
                Button::new("waiting-look")
                    .small()
                    .label(t!("branch_sync.waiting.look"))
                    .on_click(move |_, window, cx| {
                        perform(&registry::PREVIEW_STASH, Some(target.clone()), window, cx);
                    }),
            )
            .child(
                Button::new("waiting-put-back")
                    .small()
                    .primary()
                    .label(t!("branch_sync.waiting.put_back"))
                    .disabled(!settled || state.is_busy())
                    .on_click(|_, window, cx| perform(&registry::PUT_BACK, None, window, cx)),
            )
            .into_any_element(),
    )
}
