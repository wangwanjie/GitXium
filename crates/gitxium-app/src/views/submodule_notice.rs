//! Says that submodules are missing after a repository was opened, and gets them with one click.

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
    commands::{init_missing_submodules, missing_submodules, silence_submodules},
    icons::IconName,
    settings::settings,
    state::RepoState,
};

pub fn banner(repo: &Entity<RepoState>, cx: &App) -> Option<AnyElement> {
    let state = repo.read(cx);
    let missing = missing_submodules(repo, cx).len();
    if missing == 0 || settings(cx).is_silent_about_submodules(&state.path()) {
        return None;
    }
    let (init, quiet) = (repo.clone(), repo.clone());
    Some(
        h_flex()
            .id("submodules-missing")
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
            .child(Icon::new(IconName::FolderGit2).text_color(cx.theme().warning))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(t!("repo.submodule.notice", count = missing)),
            )
            .child(
                Button::new("submodules-quiet")
                    .small()
                    .label(t!("repo.submodule.notice_quiet"))
                    .on_click(move |_, _, cx| silence_submodules(&quiet, cx)),
            )
            .child(
                Button::new("submodules-init")
                    .small()
                    .primary()
                    .label(t!("repo.submodule.notice_init"))
                    .disabled(state.is_busy())
                    .on_click(move |_, _, cx| init_missing_submodules(&init, cx)),
            )
            .into_any_element(),
    )
}
