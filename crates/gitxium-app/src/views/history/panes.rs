//! Where list, details and diff are on the page: below each other, side by side or the list alone. The switch for it,
//! the edges that are dragged, and how the details slide in and out.

use std::{cell::Cell, rc::Rc};

use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Bounds, Context, DragMoveEvent, Empty, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    base::motion::{Transition, TransitionState},
    canvas,
    component::{ActiveTheme as _, Icon, Sizable as _, h_flex, tooltip::Tooltip, v_flex},
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{super::common, HistoryView};
use crate::{
    icons::IconName,
    motion,
    settings::{settings, update_settings},
    state::history_layout::DetailPlace,
    surface,
};

/// What is left of the list however large the details are.
const LIST_HEIGHT: f32 = 120.;
const LIST_WIDTH: f32 = 240.;
/// The least the details take, where there is room for it.
const DETAIL_HEIGHT: f32 = 160.;
const DETAIL_WIDTH: f32 = 260.;
/// The same for message and files, and for the diff next to them.
const INFO_WIDTH: f32 = 180.;
const INFO_HEIGHT: f32 = 110.;
const DIFF_WIDTH: f32 = 220.;
const DIFF_HEIGHT: f32 = 100.;
/// How much of an edge can be grabbed.
const GRIP: Pixels = px(9.);
/// One segment of the switch, in rems.
const SEGMENT: f32 = 1.7;

/// From left to right in the switch.
const PLACES: [DetailPlace; 3] = [DetailPlace::Below, DetailPlace::Right, DetailPlace::Hidden];

/// An edge that can be dragged, by what it resizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    /// The details below the list.
    Below,
    /// The details to the right of it.
    Right,
    /// Message and files, next to the diff.
    InfoWidth,
    /// Message and files, above the diff.
    InfoHeight,
}

impl Edge {
    fn name(self) -> &'static str {
        match self {
            Self::Below => "edge-below",
            Self::Right => "edge-right",
            Self::InfoWidth => "edge-info-width",
            Self::InfoHeight => "edge-info-height",
        }
    }

    fn is_upright(self) -> bool {
        matches!(self, Self::Right | Self::InfoWidth)
    }

    /// The least on this side of the edge, and on the other one.
    fn limits(self) -> (f32, f32) {
        match self {
            Self::Below => (DETAIL_HEIGHT, LIST_HEIGHT),
            Self::Right => (DETAIL_WIDTH, LIST_WIDTH),
            Self::InfoWidth => (INFO_WIDTH, DIFF_WIDTH),
            Self::InfoHeight => (INFO_HEIGHT, DIFF_HEIGHT),
        }
    }
}

/// Keeps a size within the space there is. The settings file may say anything.
fn fit(size: f32, space: f32, (least, rest): (f32, f32)) -> f32 {
    let size = if size.is_finite() { size } else { least };
    if space <= 0. {
        return size.max(least);
    }
    // In a very small window the other side gives way as well, as neither may disappear
    let most = (space - rest).max(space / 2.);
    size.clamp(least.min(most), most)
}

/// Where something was in the last frame.
#[derive(Clone, Default)]
struct Measure(Rc<Cell<Bounds<Pixels>>>);

impl Measure {
    /// A child for what is measured, which must be positioned.
    fn mark(&self) -> impl IntoElement + use<> {
        let bounds = self.0.clone();
        canvas(move |area, _, _| bounds.set(area), |_, _, _, _| {})
            .absolute()
            .top_0()
            .left_0()
            .size_full()
    }

    fn along(&self, edge: Edge) -> f32 {
        let size = self.0.get().size;
        f32::from(if edge.is_upright() {
            size.width
        } else {
            size.height
        })
    }
}

pub(super) struct Panes {
    /// Where the details are, or were last while they slide out.
    content: DetailPlace,
    /// How far the details have come in, from 0 to 1. Each place has its own, so that one can go while the other comes.
    below: TransitionState<f32>,
    right: TransitionState<f32>,
    /// The mark of the chosen segment.
    chosen: TransitionState<f32>,
    /// List and details.
    page: Measure,
    detail: Measure,
    info: Measure,
    /// Where the pointer took hold of an edge, and the size at that moment.
    grab: Option<(Pixels, f32)>,
}

impl Panes {
    pub fn new(place: DetailPlace) -> Self {
        Self {
            content: place,
            below: TransitionState::default(),
            right: TransitionState::default(),
            chosen: TransitionState::default(),
            page: Measure::default(),
            detail: Measure::default(),
            info: Measure::default(),
            grab: None,
        }
    }
}

/// One of the two places for the details, open as far as `progress` says. While it moves the content keeps its size
/// and is uncovered, instead of being laid out anew for every width in between.
fn drawer(
    upright: bool,
    size: f32,
    fitted: f32,
    progress: f32,
    content: Option<AnyElement>,
) -> gpui_kit::Div {
    let is_settled = progress >= 1.;
    let inner = div().map(|this| match (is_settled, upright) {
        (true, _) => this.size_full(),
        (false, true) => this.absolute().top_0().left_0().h_full().w(px(fitted)),
        (false, false) => this.absolute().top_0().left_0().w_full().h(px(fitted)),
    });
    let extent = px(if is_settled { size } else { fitted * progress });
    div()
        .relative()
        .min_w_0()
        .min_h_0()
        .map(|this| {
            if upright {
                this.h_full().w(extent)
            } else {
                this.w_full().h(extent)
            }
        })
        .map(|this| {
            if is_settled {
                this.flex_shrink(1.)
            } else {
                this.flex_none()
            }
        })
        .child(
            div()
                .relative()
                .size_full()
                .overflow_hidden()
                .child(inner.children(content)),
        )
}

impl HistoryView {
    /// The three places as segments. The mark slides to the chosen one.
    pub(super) fn render_places(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let place = settings(cx).history.detail;
        let chosen = PLACES.iter().position(|known| *known == place).unwrap_or(0);
        let slide = Transition::new(motion::SLIDE);
        let mark = self.panes.chosen.sample(chosen as f32, slide, window, cx).value;
        let theme = cx.theme();
        let segments = PLACES.map(|known| {
            let (id, icon, label) = match known {
                DetailPlace::Below => (
                    "detail-below",
                    IconName::PanelBottom,
                    t!("app.columns.show_below"),
                ),
                DetailPlace::Right => ("detail-right", IconName::PanelRight, t!("app.columns.show_right")),
                DetailPlace::Hidden => (
                    "detail-hidden",
                    IconName::PanelBottomDashed,
                    t!("app.columns.close_detail"),
                ),
            };
            let label = SharedString::from(label);
            let is_chosen = known == place;
            h_flex()
                .id(id)
                .test_support()
                .role(gpui_kit::Role::RadioButton)
                .aria_label(label.clone())
                .aria_selected(is_chosen)
                .tab_index(0)
                .relative()
                .w(rems(SEGMENT))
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
                .child(Icon::new(icon).small())
                .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                .on_click(move |_, _, cx| {
                    update_settings(cx, |settings| settings.history.detail = known);
                })
        });
        h_flex()
            .id("detail-place")
            .role(gpui_kit::Role::RadioGroup)
            .aria_label(t!("app.columns.detail"))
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
                            .left(rems(mark * SEGMENT))
                            .w(rems(SEGMENT))
                            .h_full()
                            .rounded(theme.radius)
                            .bg(surface::raised_fill(cx))
                            .when(theme.shadow, |this| this.shadow_xs()),
                    )
                    .children(segments),
            )
            .into_any_element()
    }

    /// Follows the choice in the settings. The page is not drawn again before this ran.
    pub(super) fn sync_place(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let place = settings(cx).history.detail;
        if place == self.place {
            return;
        }
        let was_covered = self.covers();
        self.place = place;
        self.opened = false;
        self.opening = false;
        if place == DetailPlace::Hidden {
            // The diff itself stays until it has slid out of sight
            self.diff_turn += 1;
            if self.is_aside(window, cx) {
                self.focus.focus(window, cx);
            }
        } else if !was_covered {
            self.followed = false;
        }
    }

    /// Whether the keyboard is in the details or the diff next to the list.
    pub(super) fn is_aside(&self, window: &Window, cx: &App) -> bool {
        self.detail.read(cx).contains_focus(window, cx) || self.diff.read(cx).has_focus(window, cx)
    }

    /// The list with the details at their place.
    pub(super) fn render_panes(
        &mut self,
        list: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.place != DetailPlace::Hidden {
            self.panes.content = self.place;
        }
        let progress = |state: &TransitionState<f32>, open: bool, window: &mut Window, cx: &mut App| {
            let policy = Transition::new(motion::PANEL);
            let value = state.sample(if open { 1. } else { 0. }, policy, window, cx).value;
            value.clamp(0., 1.)
        };
        let below = progress(&self.panes.below, self.place == DetailPlace::Below, window, cx);
        let right = progress(&self.panes.right, self.place == DetailPlace::Right, window, cx);
        if self.place == DetailPlace::Hidden && below + right <= 0. && self.diff.read(cx).target().is_some() {
            self.detail
                .update(cx, |detail, cx| detail.set_open_file(None, cx));
            self.diff.update(cx, |diff, cx| diff.show(None, cx));
        }
        let mut content = (below + right > 0.).then(|| self.render_aside(window, cx));
        let mut drawer = |edge: Edge, place: DetailPlace, progress: f32, cx: &mut Context<Self>| {
            (progress > 0.).then(|| {
                let size = self.size_of(edge, cx);
                let fitted = fit(size, self.panes.page.along(edge), edge.limits());
                let content = content.take_if(|_| self.panes.content == place);
                drawer(edge.is_upright(), size, fitted, progress, content)
                    .child(self.panes.detail.mark())
                    .child(self.render_edge(edge, cx))
            })
        };
        let below = drawer(Edge::Below, DetailPlace::Below, below, cx);
        let right = drawer(Edge::Right, DetailPlace::Right, right, cx);
        v_flex()
            .id("history-panes")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .child(self.panes.page.mark())
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Edge>, _, cx| {
                let edge = *event.drag(cx);
                this.drag_pane(edge, event.event.position, cx);
            }))
            .child(
                h_flex()
                    .flex_1()
                    .items_stretch()
                    .min_h(px(LIST_HEIGHT))
                    .w_full()
                    .child(div().flex_1().h_full().min_w(px(LIST_WIDTH)).child(list))
                    .children(right),
            )
            .children(below)
            .into_any_element()
    }

    /// Message and files with the diff of one of them.
    fn render_aside(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let beside = self.panes.content == DetailPlace::Below;
        let edge = if beside { Edge::InfoWidth } else { Edge::InfoHeight };
        let (least, rest) = edge.limits();
        let size = px(fit(self.size_of(edge, cx), 0., edge.limits()));
        let info = div()
            .relative()
            .flex_shrink(1.)
            .map(|this| {
                if beside {
                    this.h_full().w(size).min_w(px(least))
                } else {
                    this.w_full().h(size).min_h(px(least))
                }
            })
            .child(self.detail.clone())
            .child(self.panes.info.mark());
        let diff = div()
            .relative()
            .flex_1()
            .map(|this| {
                if beside {
                    this.h_full().min_w(px(rest))
                } else {
                    this.w_full().min_h(px(rest))
                }
            })
            .child(self.render_diff(window, cx))
            .child(self.render_edge(edge, cx));
        div()
            .id("history-detail")
            .test_support()
            .size_full()
            .flex()
            .when(!beside, |this| this.flex_col())
            .child(info)
            .child(diff)
            .into_any_element()
    }

    fn render_diff(&self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.diff.read(cx).target().is_some() {
            return self.diff.clone().into_any_element();
        }
        if self
            .detail
            .read(cx)
            .ready()
            .is_some_and(|detail| detail.files.is_empty())
        {
            return div()
                .id("no-files")
                .test_support()
                .size_full()
                .child(common::empty(
                    IconName::GitCommitHorizontal,
                    t!("app.columns.no_files_title"),
                    t!("app.columns.no_files_hint"),
                    cx,
                ))
                .into_any_element();
        }
        // About to be read
        div().into_any_element()
    }

    /// The line in front of what `edge` separates, with the space to grab it.
    fn render_edge(&self, edge: Edge, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (border, lit) = (theme.border, theme.drag_border);
        let line = div().bg(border).group_hover(edge.name(), |this| this.bg(lit));
        h_flex()
            .id(edge.name())
            .test_support()
            .group(edge.name())
            .absolute()
            .justify_center()
            // Not what is below: the edge lies on the last row of the list
            .occlude()
            .map(|this| {
                if edge.is_upright() {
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    let panes = &this.panes;
                    // What is on screen, which a small window may have made smaller than what was chosen
                    let size = match edge {
                        Edge::Below | Edge::Right => panes.detail.along(edge),
                        Edge::InfoWidth | Edge::InfoHeight => panes.info.along(edge),
                    };
                    let at = event.position;
                    this.panes.grab = Some((if edge.is_upright() { at.x } else { at.y }, size));
                    cx.stop_propagation();
                }),
            )
            .on_drag(edge, |_, _, _, cx| cx.new(|_| Empty))
            .into_any_element()
    }

    fn size_of(&self, edge: Edge, cx: &App) -> f32 {
        let layout = &settings(cx).history;
        match edge {
            Edge::Below => layout.detail_height,
            Edge::Right => {
                let own = self.repo.read(cx).widths.detail;
                own.unwrap_or(settings(cx).detail_width)
            }
            Edge::InfoWidth => layout.info_width,
            Edge::InfoHeight => layout.info_height,
        }
    }

    fn drag_pane(&mut self, edge: Edge, at: gpui_kit::Point<Pixels>, cx: &mut Context<Self>) {
        let Some((from, before)) = self.panes.grab else {
            return;
        };
        let moved = f32::from(if edge.is_upright() { at.x } else { at.y } - from);
        // The details are behind their edge, message and files in front of it
        let (size, space) = match edge {
            Edge::Below | Edge::Right => (before - moved, self.panes.page.along(edge)),
            Edge::InfoWidth | Edge::InfoHeight => (before + moved, self.panes.detail.along(edge)),
        };
        let size = fit(size, space, edge.limits());
        match edge {
            Edge::Below => update_settings(cx, |settings| settings.history.detail_height = size),
            Edge::InfoWidth => update_settings(cx, |settings| settings.history.info_width = size),
            Edge::InfoHeight => update_settings(cx, |settings| settings.history.info_height = size),
            Edge::Right => self.repo.update(cx, |repo, cx| {
                repo.set_widths(
                    cx,
                    |widths| widths.detail = Some(size),
                    |settings| settings.detail_width = size,
                );
            }),
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_stay_within_the_page() {
        let limits = (160., 120.);
        assert_eq!(fit(380., 800., limits), 380.);
        assert_eq!(fit(5000., 800., limits), 680.);
        assert_eq!(fit(-3., 800., limits), 160.);
        assert_eq!(fit(f32::NAN, 800., limits), 160.);
        // Too small for both, so that they share it
        assert_eq!(fit(380., 200., limits), 100.);
        // Not laid out yet
        assert_eq!(fit(380., 0., limits), 380.);
    }
}
