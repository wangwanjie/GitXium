//! Rows of the commit list and the commands for one commit.

use gitxium_i18n::t;
use gpui_kit::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{ActiveTheme as _, h_flex, menu::PopupMenu},
    div,
    prelude::FluentBuilder as _,
    relative, rems,
};

use super::common;
use crate::{
    actions::{
        item,
        registry::{self, Command},
        target::{Object, Target},
    },
    format,
    state::{HistoryRow, RepoState, repo::RefIndex},
};

pub const ROW_HEIGHT: f32 = 1.87;

pub fn render_row(
    item: &HistoryRow,
    refs: &RefIndex,
    selected: bool,
    cx: &App,
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let theme = cx.theme();
    let names: Vec<&str> = refs.at(&item.commit.id).map(|info| info.name.as_str()).collect();
    h_flex()
        .id(SharedString::from(item.commit.id.clone()))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(format!(
            "{} {} {}",
            item.commit.subject,
            item.commit.author,
            names.join(" ")
        ))
        .aria_selected(selected)
        .h(rems(ROW_HEIGHT))
        .w_full()
        .px_2()
        .gap_2()
        .text_sm()
        .when(selected, |this| this.bg(common::selection(cx)))
        .when(!selected, |this| this.hover(|this| this.bg(theme.list_hover)))
}

pub fn render_columns(item: &HistoryRow, refs: &RefIndex, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let commit = &item.commit;
    let badges: Vec<_> = refs
        .at(&commit.id)
        .take(3)
        .map(|info| common::ref_badge(info, cx))
        .collect();
    let has_names = !badges.is_empty();
    let hidden = refs.at(&commit.id).count().saturating_sub(3);
    // In a narrow list the author gives way before the subject does
    let author = div()
        .w(rems(7.))
        .flex_shrink(3.)
        .min_w_0()
        .truncate()
        .text_color(theme.muted_foreground)
        .child(commit.author.to_string());
    let names = h_flex()
        .min_w_0()
        .max_w(relative(0.6))
        .overflow_hidden()
        .gap_2()
        .children(badges)
        .when(hidden > 0, |this| {
            this.child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(format!("+{hidden}")),
            )
        });
    // The same width in every row, whatever names it carries, so that the columns stay aligned
    let summary = h_flex()
        .flex_grow(1.)
        .flex_shrink(1.)
        .flex_basis(rems(14.))
        .min_w_0()
        .overflow_hidden()
        .gap_2()
        .when(has_names, |this| this.child(names))
        .child(
            div()
                .id("commit-subject")
                .test_support()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(commit.subject.is_empty(), |this| {
                    this.text_color(theme.muted_foreground)
                })
                .child(if commit.subject.is_empty() {
                    t!("app.history.no_subject")
                } else {
                    commit.subject.clone()
                }),
        );
    h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .gap_2()
        .child(summary)
        .child(author)
        .child(
            div()
                .id("commit-time")
                .test_support()
                .w(rems(5.8))
                .flex_none()
                .text_right()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format::relative(commit.time)),
        )
}

/// Comparing needs several entries, which would push the everyday ones off the screen.
pub fn compare_menu(
    menu: PopupMenu,
    commands: [&'static Command; 3],
    target: &Target,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let target = target.clone();
    menu.submenu(t!("app.compare.page_title"), window, cx, move |menu, _, cx| {
        commands
            .iter()
            .fold(menu, |menu, command| menu.item(item(command, &target, cx)))
    })
}

/// Commands for one commit.
pub fn commit_menu(
    menu: PopupMenu,
    repo: &Entity<RepoState>,
    id: &str,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let target = Target::new(repo, Object::Commit(id.to_owned()));
    // The longest menu there is; by default half of the window cuts a row in two
    let menu = menu.max_h(window.viewport_size().height * 0.9);
    let menu = [&registry::PREVIEW_COMMIT, &registry::BROWSE_COMMIT]
        .into_iter()
        .fold(menu.label(format::short_id(id).to_owned()), |menu, command| {
            menu.item(item(command, &target, cx))
        });
    let compare = [
        &registry::COMPARE_BASE_COMMIT,
        &registry::COMPARE_COMMIT,
        &registry::COMPARE_COMMIT_FOLDER,
    ];
    let menu = compare_menu(menu, compare, &target, window, cx).separator();
    let menu = [
        &registry::CHECKOUT_COMMIT,
        &registry::COMMIT_BRANCH,
        &registry::COMMIT_TAG,
        &registry::BISECT_FROM,
    ]
    .into_iter()
    .fold(menu, |menu, command| menu.item(item(command, &target, cx)))
    .separator();
    let menu = [
        &registry::CHERRY_PICK,
        &registry::REVERT,
        &registry::INTEGRATE_COMMIT,
    ]
    .into_iter()
    .fold(menu, |menu, command| menu.item(item(command, &target, cx)));
    let rewrite = target.clone();
    let menu = menu
        .submenu(t!("app.history.rewrite"), window, cx, move |menu, _, cx| {
            [
                &registry::REWORD,
                &registry::SQUASH,
                &registry::FIXUP,
                &registry::SPLIT_COMMIT,
                &registry::DROP_COMMIT,
                &registry::AMEND_INTO,
            ]
            .into_iter()
            .fold(menu, |menu, command| menu.item(item(command, &rewrite, cx)))
            .separator()
            .item(item(&registry::ORGANIZE, &rewrite, cx))
        })
        .separator();
    let reset = target.clone();
    menu.submenu(t!("app.history.reset"), window, cx, move |menu, _, cx| {
        menu.item(item(&registry::RESET_SOFT, &reset, cx))
            .item(item(&registry::RESET_MIXED, &reset, cx))
            .item(item(&registry::RESET_HARD, &reset, cx))
    })
    .item(item(&registry::RESTORE_VERSION, &target, cx))
    .separator()
    .item(item(&registry::COPY_SHORT_COMMIT, &target, cx))
    .item(item(&registry::COPY_COMMIT, &target, cx))
    .item(item(&registry::EXPORT_COMMIT, &target, cx))
}
