//! A dialog that only lists something.

use std::rc::Rc;

use gitxium_i18n::t;
use gpui_kit::{
    App, InteractiveElement as _, ParentElement as _, SharedString, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        scroll::ScrollableElement as _,
        v_flex,
    },
    div, rems,
};

/// Headings with the lines below them.
pub fn open(
    title: String,
    note: Option<String>,
    sections: Vec<(String, Vec<String>)>,
    window: &mut Window,
    cx: &mut App,
) {
    let title: SharedString = title.into();
    let note: Option<SharedString> = note.map(Into::into);
    let sections = Rc::new(sections);
    window.open_dialog(cx, move |dialog, window, cx| {
        let muted = cx.theme().muted_foreground;
        let parts = sections.iter().map(|(heading, lines)| {
            v_flex()
                .gap_1()
                .child(div().font_medium().child(heading.clone()))
                .children(lines.iter().map(|line| div().child(line.clone())))
        });
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(36.).to_pixels(window.rem_size()))
            .title(title.clone())
            .child(
                v_flex()
                    .id("listing")
                    .test_support()
                    .gap_3()
                    .text_sm()
                    .children(note.clone().map(|note| div().text_color(muted).child(note)))
                    .child(
                        div()
                            .max_h(rems(24.))
                            .overflow_y_scrollbar()
                            .child(v_flex().gap_3().children(parts)),
                    )
                    .child(
                        h_flex().justify_end().child(
                            Button::new("listing-close")
                                .primary()
                                .label(t!("app.common.close"))
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        ),
                    ),
            )
    });
}
