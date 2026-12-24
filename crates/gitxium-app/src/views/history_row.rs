//! Rows of the commit list and the commands for one commit.

use gitxium_core::{commit::ResetMode, integrate::MergeMode};
use gitxium_i18n::t;
use gpui_kit::{
    App, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, h_flex,
        menu::{PopupMenu, PopupMenuItem},
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{common, compare::compare_items};
use crate::{
    commands::{self, CompareEnd},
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
    let hidden = refs.at(&commit.id).count().saturating_sub(3);
    h_flex()
        .flex_1()
        .min_w_0()
        .h_full()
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
        })
        .child(
            div()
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
        )
        .child(
            div()
                .w(rems(7.))
                .flex_none()
                .truncate()
                .text_color(theme.muted_foreground)
                .child(commit.author.to_string()),
        )
        .child(
            div()
                .w(rems(5.8))
                .flex_none()
                .text_right()
                .text_xs()
                .text_color(theme.muted_foreground)
                .child(format::relative(commit.time)),
        )
}

/// Commands for one commit.
pub fn commit_menu(
    menu: PopupMenu,
    repo: &Entity<RepoState>,
    id: &str,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let short = format::short_id(id).to_owned();
    let on = {
        let (repo, id) = (repo.clone(), id.to_owned());
        move |label: String, run: fn(&Entity<RepoState>, String, &mut Window, &mut App)| {
            let (repo, id) = (repo.clone(), id.clone());
            PopupMenuItem::new(label).on_click(move |_, window, cx| run(&repo, id.clone(), window, cx))
        }
    };
    let reset = on.clone();
    menu.label(short)
        .item(on(t!("app.command.preview"), |repo, id, _, cx| {
            commands::preview_commit(repo, id, cx);
        }))
        .map(|menu| compare_items(menu, repo, CompareEnd::commit(id), cx))
        .item(on(t!("app.history.checkout"), |repo, id, _, cx| {
            commands::checkout_commit(repo, id, cx);
        }))
        .item(on(t!("app.history.branch_here"), |repo, id, window, cx| {
            commands::create_branch(repo, Some(id), window, cx);
        }))
        .item(on(t!("app.history.tag_here"), |repo, id, window, cx| {
            commands::create_tag(repo, Some(id), window, cx);
        }))
        .separator()
        .item(on(t!("app.history.cherry_pick"), |repo, id, _, cx| {
            commands::cherry_pick(repo, vec![id], cx);
        }))
        .item(on(t!("app.history.revert"), |repo, id, _, cx| {
            commands::revert(repo, vec![id], cx);
        }))
        .item(on(t!("app.history.merge"), |repo, id, _, cx| {
            commands::merge(repo, id, MergeMode::Auto, cx);
        }))
        .item(on(t!("app.history.rebase"), |repo, id, _, cx| {
            commands::rebase(repo, id, cx)
        }))
        .separator()
        .submenu(t!("app.history.reset"), window, cx, move |menu, _, _| {
            menu.item(reset(t!("app.history.reset_soft"), |repo, id, _, cx| {
                commands::reset(repo, id, ResetMode::Soft, cx);
            }))
            .item(reset(t!("app.history.reset_mixed"), |repo, id, _, cx| {
                commands::reset(repo, id, ResetMode::Mixed, cx);
            }))
            .item(
                reset(t!("app.history.reset_hard"), |repo, id, _, cx| {
                    commands::reset(repo, id, ResetMode::Hard, cx);
                })
                .danger(),
            )
        })
        .item(on(t!("app.history.restore_version"), |repo, id, _, cx| {
            commands::restore_version(repo, id, cx);
        }))
        .separator()
        .item(on(t!("app.history.copy_id"), |_, id, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(id));
        }))
}
