//! The header of the commit list, whose columns can be resized, moved and hidden, and the menu for the layout.

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DragMoveEvent, Empty, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{super::common, HistoryView};
use crate::{
    icons::IconName,
    settings::{settings, update_settings},
    state::history_layout::{Column, ColumnLayout, DetailPlace, HistoryLayout},
};

pub(super) fn column_name(column: Column) -> String {
    match column {
        Column::Subject => t!("app.columns.subject"),
        Column::Author => t!("app.filter.author"),
        Column::Date => t!("app.columns.date"),
        Column::Id => t!("app.columns.id"),
    }
}

fn key(column: Column) -> &'static str {
    match column {
        Column::Subject => "subject",
        Column::Author => "author",
        Column::Date => "date",
        Column::Id => "id",
    }
}

fn edit(cx: &mut App, edit: impl FnOnce(&mut HistoryLayout)) {
    update_settings(cx, |settings| edit(&mut settings.history));
}

/// The edge of a column under the pointer.
struct Edge(Column);

/// A header on its way to another place.
struct Moving(Column);

struct MovingLabel(SharedString);

impl Render for MovingLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .text_xs()
            .child(self.0.clone())
    }
}

/// How a column is resized: where the pointer started, and which way makes it wider.
#[derive(Clone, Copy)]
pub(super) struct Resizing {
    from: Pixels,
    width: f32,
    grows_right: bool,
}

/// Columns, rows and details, for the button and for a right click on the header.
fn layout_menu(menu: PopupMenu, clicked: Option<Column>, cx: &App) -> PopupMenu {
    let layout = &settings(cx).history;
    let on = |label: String, checked: bool, change: fn(&mut HistoryLayout)| {
        PopupMenuItem::new(label)
            .checked(checked)
            .on_click(move |_, _, cx| edit(cx, change))
    };
    let mut menu = menu.label(t!("app.columns.title"));
    for known in layout.columns() {
        let column = known.column;
        menu = menu.item(
            PopupMenuItem::new(column_name(column))
                .checked(known.shown)
                // Without the message there would be nothing to recognize a commit by
                .disabled(column == Column::Subject)
                .on_click(move |_, _, cx| edit(cx, |layout| layout.toggle(column))),
        );
    }
    if let Some(column) = clicked {
        let step = |label: String, right: bool| {
            let possible = layout.clone().step(column, right);
            PopupMenuItem::new(label)
                .disabled(!possible)
                .on_click(move |_, _, cx| {
                    edit(cx, |layout| {
                        layout.step(column, right);
                    });
                })
        };
        menu = menu
            .separator()
            .item(step(t!("app.columns.left"), false))
            .item(step(t!("app.columns.right"), true));
    }
    menu.separator()
        .label(t!("app.columns.rows"))
        .item(on(t!("app.columns.comfortable"), !layout.compact, |layout| {
            layout.compact = false
        }))
        .item(on(t!("app.columns.compact"), layout.compact, |layout| {
            layout.compact = true
        }))
        .separator()
        .label(t!("app.columns.detail"))
        .item(on(
            t!("app.columns.detail_right"),
            layout.detail == DetailPlace::Right,
            |layout| {
                layout.detail = DetailPlace::Right;
            },
        ))
        .item(on(
            t!("app.columns.detail_below"),
            layout.detail == DetailPlace::Below,
            |layout| {
                layout.detail = DetailPlace::Below;
            },
        ))
        .item(on(
            t!("app.columns.detail_hidden"),
            layout.detail == DetailPlace::Hidden,
            |layout| {
                layout.detail = DetailPlace::Hidden;
            },
        ))
        .separator()
        .item(on(t!("app.columns.dim"), layout.dim, |layout| layout.dim ^= true))
        .item(on(t!("app.columns.reset"), false, |layout| {
            *layout = HistoryLayout::default()
        }))
}

/// The next place for the details, for the command.
pub fn next_detail_place(cx: &mut App) {
    edit(cx, |layout| {
        layout.detail = match layout.detail {
            DetailPlace::Right => DetailPlace::Below,
            DetailPlace::Below => DetailPlace::Hidden,
            DetailPlace::Hidden => DetailPlace::Right,
        };
    });
}

impl HistoryView {
    pub(super) fn render_layout_button(&self, _: &mut Context<Self>) -> impl IntoElement + use<> {
        common::icon_button("history-layout", IconName::Columns2, t!("app.columns.button"))
            .dropdown_menu(|menu, _, cx| layout_menu(menu, None, cx))
    }

    /// Remembers where a column is before its edge is dragged.
    fn grab_edge(&mut self, column: Column, from: Pixels, cx: &App) {
        let shown = settings(cx).history.shown();
        let place = |wanted| shown.iter().position(|known| known.column == wanted);
        self.resizing = shown
            .iter()
            .find(|known| known.column == column)
            .map(|known| Resizing {
                from,
                width: known.width,
                // Columns behind the message are pushed to the right end, so their left edge moves
                grows_right: place(column) < place(Column::Subject),
            });
    }

    fn drag_edge(&mut self, column: Column, x: Pixels, window: &Window, cx: &mut Context<Self>) {
        let Some(resizing) = self.resizing else {
            return;
        };
        let moved = (x - resizing.from) / rems(1.).to_pixels(window.rem_size());
        let width = resizing.width + if resizing.grows_right { moved } else { -moved };
        edit(cx, |layout| layout.resize(column, width));
    }

    pub(super) fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let columns = settings(cx).history.shown();
        let subject = columns.iter().position(|known| known.column == Column::Subject);
        let cells = columns.iter().enumerate().map(|(ix, known)| {
            let edge_right = Some(ix) < subject;
            self.render_heading(known, edge_right, cx)
        });
        let cells: Vec<AnyElement> = cells.collect();
        h_flex()
            .id("history-header")
            .test_support()
            .flex_none()
            .h(rems(1.6))
            .w_full()
            .px_2()
            .gap_2()
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Edge>, window, cx| {
                let column = event.drag(cx).0;
                this.drag_edge(column, event.event.position.x, window, cx);
            }))
            .children(cells)
            .into_any_element()
    }

    fn render_heading(&self, known: &ColumnLayout, edge_right: bool, cx: &mut Context<Self>) -> AnyElement {
        let column = known.column;
        let name: SharedString = column_name(column).into();
        let highlight = cx.theme().primary;
        let edge = (column != Column::Subject).then(|| {
            div()
                .id(SharedString::from(format!("column-edge:{}", key(column))))
                .test_support()
                .absolute()
                .top_0()
                .h_full()
                .w(px(9.))
                .map(|this| {
                    if edge_right {
                        this.right(px(-8.))
                    } else {
                        this.left(px(-8.))
                    }
                })
                .cursor_col_resize()
                .hover(|this| this.bg(highlight.opacity(0.35)))
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    cx.listener(move |this, event: &gpui_kit::MouseDownEvent, _, cx| {
                        this.grab_edge(column, event.position.x, cx);
                        cx.stop_propagation();
                    }),
                )
                .on_drag(Edge(column), |_, _, _, cx| cx.new(|_| Empty))
        });
        let label = name.clone();
        div()
            .id(SharedString::from(format!("column:{}", key(column))))
            .test_support()
            .role(gpui_kit::Role::ColumnHeader)
            .aria_label(name.clone())
            .relative()
            .h_full()
            .map(|this| {
                if column == Column::Subject {
                    this.flex_1().min_w_0()
                } else {
                    this.flex_none().w(rems(known.width))
                }
            })
            .child(
                h_flex()
                    .id("label")
                    .size_full()
                    .when(column == Column::Date, |this| this.justify_end())
                    .child(div().min_w_0().truncate().child(name))
                    .on_drag(Moving(column), move |_, _, _, cx| {
                        cx.new(|_| MovingLabel(label.clone()))
                    }),
            )
            .drag_over::<Moving>(move |style, _, _, _| style.bg(highlight.opacity(0.15)))
            .on_drop(cx.listener(move |_, moving: &Moving, _, cx| {
                edit(cx, |layout| layout.place(moving.0, column));
            }))
            .children(edge)
            .context_menu(move |menu, _, cx| layout_menu(menu, Some(column), cx))
            .into_any_element()
    }
}
