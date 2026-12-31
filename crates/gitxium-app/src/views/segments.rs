//! A few places or looks to choose from, as icons in a row. The mark slides to the chosen one.

use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::motion::{Transition, TransitionState},
    component::{ActiveTheme as _, Icon, Sizable as _, h_flex, tooltip::Tooltip},
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use crate::{icons::IconName, motion, surface};

/// The width of one segment, in rems.
const WIDTH: f32 = 1.7;

pub struct Segment {
    pub id: &'static str,
    pub icon: IconName,
    pub label: String,
}

pub struct Segments {
    pub id: &'static str,
    pub label: String,
    pub all: Vec<Segment>,
    pub chosen: usize,
}

/// `mark` belongs to the view, so that it goes on from where it is.
pub fn segments(
    Segments {
        id,
        label,
        all,
        chosen,
    }: Segments,
    mark: &TransitionState<f32>,
    choose: impl Fn(usize, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let slide = Transition::new(motion::SLIDE);
    let mark = mark.sample(chosen as f32, slide, window, cx).value;
    let (theme, choose) = (cx.theme(), Rc::new(choose));
    let segments = all.into_iter().enumerate().map(|(ix, segment)| {
        let (label, choose) = (SharedString::from(segment.label), choose.clone());
        let is_chosen = ix == chosen;
        h_flex()
            .id(segment.id)
            .test_support()
            .role(gpui_kit::Role::RadioButton)
            .aria_label(label.clone())
            .aria_selected(is_chosen)
            .tab_index(0)
            .relative()
            .w(rems(WIDTH))
            .h_full()
            .justify_center()
            .rounded(theme.radius)
            .border_1()
            .border_color(gpui_kit::transparent_black())
            .focus_visible(|this| this.border_color(theme.ring))
            .text_color(if is_chosen {
                theme.foreground
            } else {
                theme.muted_foreground
            })
            .hover(|this| this.text_color(theme.foreground))
            .child(Icon::new(segment.icon).small())
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .on_click(move |_, _, cx| choose(ix, cx))
    });
    let segments: Vec<_> = segments.collect();
    h_flex()
        .id(id)
        .role(gpui_kit::Role::RadioGroup)
        .aria_label(label)
        .flex_none()
        .h(rems(1.7))
        .p(px(2.))
        .rounded(theme.radius)
        .bg(theme.foreground.opacity(0.06))
        .child(
            h_flex()
                .relative()
                .h_full()
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(rems(mark * WIDTH))
                        .w(rems(WIDTH))
                        .h_full()
                        .rounded(theme.radius)
                        .bg(surface::raised_fill(cx))
                        .when(theme.shadow, |this| this.shadow_xs()),
                )
                .children(segments),
        )
        .into_any_element()
}
