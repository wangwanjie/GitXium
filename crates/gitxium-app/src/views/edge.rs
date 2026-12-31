//! The line between two parts of a page that can be dragged, wide enough to be grabbed.

use gpui_kit::{
    App, InteractiveElement as _, ParentElement as _, Pixels, Styled as _, TestSupportExt as _,
    base::ObservedElement,
    component::{ActiveTheme as _, h_flex},
    div,
    prelude::FluentBuilder as _,
    px,
};

/// How much of an edge can be grabbed.
const GRIP: Pixels = px(9.);

/// Goes into the part behind it, which must be positioned: at its left when `upright`, otherwise at its top.
pub fn edge(
    name: &'static str,
    upright: bool,
    cx: &App,
) -> ObservedElement<gpui_kit::Stateful<gpui_kit::Div>> {
    let theme = cx.theme();
    let (border, lit) = (theme.border, theme.drag_border);
    let line = div().bg(border).group_hover(name, |this| this.bg(lit));
    h_flex()
        .id(name)
        .test_support()
        .group(name)
        .absolute()
        .justify_center()
        // Not what is below: the edge lies on the last row of a list
        .occlude()
        .map(|this| {
            if upright {
                this.top_0()
                    .left(-GRIP / 2.)
                    .h_full()
                    .w(GRIP)
                    .cursor_col_resize()
                    .child(line.w(px(1.)).h_full())
            } else {
                this.left_0()
                    .top(-GRIP / 2.)
                    .w_full()
                    .h(GRIP)
                    .cursor_row_resize()
                    .child(line.h(px(1.)).w_full())
            }
        })
}
