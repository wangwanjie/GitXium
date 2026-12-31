//! Rows of the commit list and the commands for one commit.

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, Context, Entity, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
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
    commands::custom_items,
    format,
    state::{
        HistoryRow, RefIndex, RepoState,
        history_layout::{Column, ColumnLayout},
    },
};

/// How much is left of a commit that the current branch does not contain.
const DIMMED: f32 = 0.5;

pub fn render_row(
    item: &HistoryRow,
    refs: &RefIndex,
    selected: bool,
    dimmed: bool,
    height: f32,
    cx: &App,
) -> gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let theme = cx.theme();
    let names: Vec<&str> = refs.at(&item.commit.id).map(|info| info.name.as_str()).collect();
    h_flex()
        .id(SharedString::from(item.commit.id.clone()))
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(format!(
            "{} {} {}{}",
            item.commit.subject,
            item.commit.author,
            names.join(" "),
            // Colors alone would keep it from those who cannot see them
            if dimmed {
                t!("app.columns.not_in_branch")
            } else {
                String::new()
            }
        ))
        .aria_selected(selected)
        .h(rems(height))
        .w_full()
        .px_2()
        .gap_2()
        .rounded(theme.radius)
        .text_sm()
        .when(selected, |this| this.bg(common::selection(cx)))
        .when(!selected, |this| this.hover(|this| this.bg(theme.list_hover)))
}

/// `graph` goes in front of the message, wherever that column is, and `lane` is the color the commit has in it.
pub fn render_columns(
    item: &HistoryRow,
    refs: &RefIndex,
    columns: &[ColumnLayout],
    graph: Option<AnyElement>,
    lane: Option<Hsla>,
    dimmed: bool,
    cx: &App,
) -> impl IntoElement {
    let mut graph = graph;
    let cells: Vec<AnyElement> = columns
        .iter()
        .map(|known| {
            render_cell(
                item,
                refs,
                known,
                graph.take_if(|_| known.column == Column::Subject),
                lane,
                dimmed,
                cx,
            )
        })
        .collect();
    h_flex().flex_1().min_w_0().h_full().gap_2().children(cells)
}

/// The width of a column, the same for the header and every row, whatever names a row carries. In a narrow list the
/// author gives way before the message does.
pub fn fitted<E: gpui_kit::Styled>(cell: E, known: &ColumnLayout) -> E {
    match known.column {
        Column::Subject => cell
            .flex_grow(1.)
            .flex_shrink(1.)
            .flex_basis(rems(14.))
            .min_w_0()
            .overflow_hidden(),
        Column::Author => cell.w(rems(known.width)).flex_shrink(3.).min_w_0(),
        Column::Date | Column::Id => cell.w(rems(known.width)).flex_none(),
    }
}

fn render_cell(
    item: &HistoryRow,
    refs: &RefIndex,
    known: &ColumnLayout,
    graph: Option<AnyElement>,
    lane: Option<Hsla>,
    dimmed: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let commit = &item.commit;
    let cell = fitted(div(), known)
        .when(dimmed, |this| this.opacity(DIMMED))
        .truncate()
        .text_color(theme.muted_foreground);
    match known.column {
        Column::Subject => render_subject(item, refs, known, graph, lane, dimmed, cx),
        Column::Author => cell.child(commit.author.to_string()).into_any_element(),
        Column::Date => cell
            .id("commit-time")
            .test_support()
            .text_right()
            .text_xs()
            .child(format::relative(commit.time))
            .into_any_element(),
        Column::Id => cell
            .text_xs()
            .font_family(theme.mono_font_family.clone())
            .child(format::short_id(&commit.id).to_owned())
            .into_any_element(),
    }
}

fn render_subject(
    item: &HistoryRow,
    refs: &RefIndex,
    known: &ColumnLayout,
    graph: Option<AnyElement>,
    lane: Option<Hsla>,
    dimmed: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let commit = &item.commit;
    let badges: Vec<_> = refs
        .at(&commit.id)
        .take(3)
        .map(|info| common::ref_badge(info, lane, cx))
        .collect();
    let has_names = !badges.is_empty();
    let hidden = refs.at(&commit.id).count().saturating_sub(3);
    let names = h_flex()
        .min_w_0()
        .max_w(relative(0.6))
        .overflow_hidden()
        .gap_2()
        .when(dimmed, |this| this.opacity(DIMMED))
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
    let summary = h_flex()
        .flex_1()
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
                .when(dimmed, |this| this.opacity(DIMMED))
                .when(commit.subject.is_empty(), |this| {
                    this.text_color(theme.muted_foreground)
                })
                .child(if commit.subject.is_empty() {
                    t!("app.history.no_subject")
                } else {
                    commit.subject.clone()
                }),
        );
    fitted(h_flex(), known)
        .h_full()
        .gap_2()
        // The lanes stay as they are: lines of the current branch pass through these rows
        .children(graph)
        .child(summary)
        .into_any_element()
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
        &registry::COMMIT_TERMINAL,
    ]
    .into_iter()
    .fold(menu, |menu, command| menu.item(item(command, &target, cx)))
    .separator();
    let menu = [
        &registry::CHERRY_PICK,
        &registry::REVERT,
        &registry::INTEGRATE_COMMIT,
        &registry::MOVE_COMMITS,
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
                &registry::CORRECT_AUTHOR,
            ]
            .into_iter()
            .fold(menu, |menu, command| menu.item(item(command, &rewrite, cx)))
            .separator()
            .item(item(&registry::ORGANIZE, &rewrite, cx))
        })
        .separator();
    let (reset, export) = (target.clone(), target.clone());
    let menu = menu
        .submenu(t!("app.history.reset"), window, cx, move |menu, _, cx| {
            menu.item(item(&registry::RESET_SOFT, &reset, cx))
                .item(item(&registry::RESET_MIXED, &reset, cx))
                .item(item(&registry::RESET_HARD, &reset, cx))
        })
        .item(item(&registry::RESTORE_VERSION, &target, cx))
        .separator()
        .item(item(&registry::COPY_SHORT_COMMIT, &target, cx))
        .item(item(&registry::COPY_COMMIT, &target, cx))
        .item(item(&registry::COPY_MESSAGE, &target, cx))
        .item(item(&registry::COPY_LINK, &target, cx))
        .submenu(t!("app.archive.export"), window, cx, move |menu, _, cx| {
            menu.item(item(&registry::EXPORT_COMMIT, &export, cx)).item(item(
                &registry::ARCHIVE_COMMIT,
                &export,
                cx,
            ))
        })
        .separator()
        .item(item(&registry::EXPLAIN_COMMIT, &target, cx))
        .item(item(&registry::WEB_COMMIT, &target, cx));
    custom_items(menu, &target, cx)
}
