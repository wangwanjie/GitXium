//! The header of the commit list, whose columns can be resized, moved and hidden, and the menu for the layout.

use std::{cell::Cell, rc::Rc};

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, DragMoveEvent, Empty, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, WeakEntity, Window, canvas,
    component::{
        ActiveTheme as _, h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{
    super::{common, graph},
    HistoryView,
};
use crate::{
    icons::IconName,
    settings::{settings, update_settings},
    state::{
        HistoryScope,
        history_layout::{Boundary, Column, ColumnLayout, DetailPlace, GAP, HistoryLayout, fit, shrink},
    },
};

pub(super) fn column_name(column: Column) -> String {
    match column {
        Column::Graph => t!("app.columns.graph"),
        Column::Subject => t!("app.columns.subject"),
        Column::Author => t!("app.filter.author"),
        Column::Date => t!("app.columns.date"),
        Column::Id => t!("app.columns.id"),
    }
}

fn key(column: Column) -> &'static str {
    match column {
        Column::Graph => "graph",
        Column::Subject => "subject",
        Column::Author => "author",
        Column::Date => "date",
        Column::Id => "id",
    }
}

fn edit(cx: &mut App, edit: impl FnOnce(&mut HistoryLayout)) {
    update_settings(cx, |settings| edit(&mut settings.history));
}

/// The boundary on the left of a column, on its way to another place.
struct Edge;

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

/// Below the header and the rows, on both sides, in rems.
const PADDING: f32 = 1.;

/// How the columns fit into the list as it was drawn last.
#[derive(Default)]
pub(super) struct Shape {
    /// Those on screen, with the widths they really have.
    columns: Vec<ColumnLayout>,
    /// The most lines beside each other that were seen. It only grows, so that nothing moves back and forth while the
    /// list is scrolled, and starts over with another selection of branches.
    lanes: u16,
    scope: Option<HistoryScope>,
    /// Of the header, once it has been laid out.
    width: Rc<Cell<Option<Pixels>>>,
    /// The boundary being dragged: where the pointer took it, and what is on both sides.
    dragged: Option<(Column, Pixels, Boundary)>,
}

impl Shape {
    pub fn columns(&self) -> &[ColumnLayout] {
        &self.columns
    }

    /// What there is for the columns, in rems. Before the first layout nothing has to give way.
    fn room(&self, window: &Window) -> f32 {
        self.width.get().map_or(f32::from(u16::MAX), |width| {
            width / rems(1.).to_pixels(window.rem_size()) - 2. * PADDING
        })
    }
}

/// Widens the graph when rows turn out to have more lines than there is room for.
pub(super) fn make_room(lanes: u16, view: &WeakEntity<HistoryView>, cx: &mut App) {
    let narrow = view.read_with(cx, |this, _| this.shape.lanes < lanes);
    if narrow.unwrap_or(false) {
        let view = view.clone();
        // The list is just being laid out
        cx.defer(move |cx| {
            let _ = view.update(cx, |this, cx| {
                this.shape.lanes = this.shape.lanes.max(lanes);
                cx.notify();
            });
        });
    }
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
            t!("app.columns.detail_below"),
            layout.detail == DetailPlace::Below,
            |layout| {
                layout.detail = DetailPlace::Below;
            },
        ))
        .item(on(
            t!("app.columns.detail_right"),
            layout.detail == DetailPlace::Right,
            |layout| {
                layout.detail = DetailPlace::Right;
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

    /// Whether neighbours in the list are neighbours in the history. Lines between others would mean nothing.
    pub(super) fn has_graph(&self) -> bool {
        self.matches.is_none() && self.path.is_none()
    }

    /// Decides which columns are on screen and how wide they are, for the header and all rows.
    fn shape_columns(&mut self, window: &Window, cx: &App) {
        let layout = &settings(cx).history;
        let mut columns = layout.shown();
        columns.retain(|known| known.column != Column::Graph || self.has_graph());
        if self.has_graph() {
            let scope = self.repo.read(cx).scope();
            if self.shape.scope.as_ref() != Some(scope) {
                self.shape.scope = Some(scope.clone());
                self.shape.lanes = 0;
            }
            self.shape.lanes = self.shape.lanes.max(self.lanes_on_screen(window, cx));
        }
        for known in &mut columns {
            if known.column == Column::Graph && known.width == 0. {
                known.width = graph::width_for(self.shape.lanes);
            }
        }
        let room = self.shape.room(window);
        if self.shape.dragged.is_some() && cx.has_active_drag() {
            // A column that came or went would move the boundary away from the pointer
            let on_screen = |known: &ColumnLayout| {
                self.shape
                    .columns
                    .iter()
                    .any(|shown| shown.column == known.column)
            };
            columns.retain(on_screen);
            shrink(&mut columns, room);
        } else {
            fit(&mut columns, room);
        }
        self.shape.columns = columns;
    }

    /// Looked up before the rows are laid out, so that the first frame is right already.
    fn lanes_on_screen(&self, window: &Window, cx: &App) -> u16 {
        let Some(rows) = self.rows(cx) else {
            return 0;
        };
        let height = rems(settings(cx).history.row_height()).to_pixels(window.rem_size());
        let scroll = self.scroll.0.borrow();
        let top = (-scroll.base_handle.offset().y / height).max(0.) as usize;
        let shown = scroll.base_handle.bounds().size.height;
        let shown = if shown > px(0.) {
            shown
        } else {
            window.viewport_size().height
        };
        let count = (shown / height).max(0.) as usize + 2;
        (top..top + count)
            .map_while(|ix| rows.graph(ix))
            .map(|row| row.width)
            .max()
            .unwrap_or(0)
    }

    fn grab_boundary(&mut self, column: Column, from: Pixels, window: &Window) {
        let room = self.shape.room(window);
        let boundary = Boundary::before(column, &self.shape.columns, room);
        self.shape.dragged = boundary.map(|boundary| (column, from, boundary));
    }

    fn drag_boundary(&mut self, x: Pixels, window: &Window, cx: &mut Context<Self>) {
        if let Some((_, from, boundary)) = self.shape.dragged {
            let distance = (x - from) / rems(1.).to_pixels(window.rem_size());
            edit(cx, |layout| boundary.move_by(distance, layout));
        }
    }

    pub(super) fn render_header(&mut self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        self.shape_columns(window, cx);
        let columns = &self.shape.columns;
        let cells: Vec<AnyElement> = (0..columns.len())
            .map(|ix| self.render_heading(&columns[ix], ix > 0, cx))
            .collect();
        let (known, owner) = (self.shape.width.clone(), cx.entity().downgrade());
        let measure = canvas(
            move |bounds, _, cx| {
                if known.replace(Some(bounds.size.width)) != Some(bounds.size.width) {
                    // Another width may leave less to some columns
                    cx.defer(move |cx| {
                        let _ = owner.update(cx, |_, cx| cx.notify());
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
        .top_0()
        .left_0();
        h_flex()
            .id("history-header")
            .test_support()
            .relative()
            .flex_none()
            .h(rems(1.6))
            .w_full()
            .px_4()
            .gap_2()
            .child(measure)
            .border_b_1()
            .border_color(cx.theme().border)
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Edge>, window, cx| {
                this.drag_boundary(event.event.position.x, window, cx);
            }))
            .children(cells)
            .into_any_element()
    }

    fn render_heading(&self, known: &ColumnLayout, has_left: bool, cx: &mut Context<Self>) -> AnyElement {
        let column = known.column;
        let name: SharedString = column_name(column).into();
        let highlight = cx.theme().primary;
        let is_dragged =
            cx.has_active_drag() && self.shape.dragged.is_some_and(|(dragged, ..)| dragged == column);
        // Fills the gap between the two columns, with a line right in the middle
        let edge = has_left.then(|| {
            let group: SharedString = format!("column-edge:{}", key(column)).into();
            h_flex()
                .id(group.clone())
                .test_support()
                .group(group.clone())
                .absolute()
                .top_0()
                .h_full()
                .left(rems(-GAP))
                .w(rems(GAP))
                .justify_center()
                .cursor_col_resize()
                .child(
                    div()
                        .w(px(2.))
                        .h_full()
                        .when(is_dragged, |this| this.bg(highlight))
                        .group_hover(group, |this| this.bg(highlight)),
                )
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    cx.listener(move |this, event: &gpui_kit::MouseDownEvent, window, cx| {
                        if event.click_count == 2 {
                            this.shape.dragged = None;
                            if let Some(owner) = Boundary::owner(column, &this.shape.columns) {
                                edit(cx, |layout| layout.reset_width(owner));
                            }
                        } else {
                            this.grab_boundary(column, event.position.x, window);
                        }
                        cx.stop_propagation();
                    }),
                )
                .on_drag(Edge, |_, _, _, cx| cx.new(|_| Empty))
        });
        let label = name.clone();
        super::super::history_row::fitted(div(), known)
            .id(SharedString::from(format!("column:{}", key(column))))
            .test_support()
            .role(gpui_kit::Role::ColumnHeader)
            .aria_label(name.clone())
            .relative()
            .h_full()
            .child(
                h_flex()
                    .id("label")
                    .size_full()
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
