//! Paints the lanes of one history row.

use gitxium_core::graph::GraphRow;
use gpui_kit::{
    App, Bounds, Div, Hsla, IntoElement, PathBuilder, Pixels, Styled as _, Window, canvas,
    component::ActiveTheme as _, div, point, px, rems, size,
};

/// The column does not grow for lanes beyond this, so a wild merge history never pushes the subject off screen.
const MAX_LANES: u16 = 14;
/// Width of one lane, in rems.
const LANE_WIDTH: f32 = 0.9;
/// Behind the last lane.
const MARGIN: f32 = 0.3;
/// Keeps the title of the column readable above a single lane.
const TITLE_WIDTH: f32 = 2.4;

/// The width of the column as long as nobody has chosen one, in rems.
pub fn width_for(lanes: u16) -> f32 {
    (f32::from(lanes.min(MAX_LANES)) * LANE_WIDTH + MARGIN).max(TITLE_WIDTH)
}

pub fn lane_color(index: u16, cx: &App) -> Hsla {
    let theme = cx.theme();
    let palette = [
        theme.chart_1,
        theme.chart_2,
        theme.chart_3,
        theme.chart_4,
        theme.chart_5,
    ];
    palette[usize::from(index) % palette.len()]
}

/// Fills its place. Lanes that do not fit are left out.
pub fn cell(row: GraphRow, is_head: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| paint(&row, bounds, is_head, window, cx),
    )
    .size_full()
}

/// In the first lane, for changes that are no commit yet.
pub fn uncommitted(cx: &App) -> Div {
    div()
        .ml(rems(LANE_WIDTH * 0.5 - 0.3))
        .flex_none()
        .size(rems(0.6))
        .rounded_full()
        .border_1()
        .border_dashed()
        .border_color(cx.theme().warning)
}

fn paint(row: &GraphRow, bounds: Bounds<Pixels>, is_head: bool, window: &mut Window, cx: &mut App) {
    let lane_width = rems(LANE_WIDTH).to_pixels(window.rem_size());
    // Half a pixel of tolerance, as places are rounded
    let room = (bounds.size.width + px(0.5)) / lane_width;
    let fits = |lane: u16| f32::from(lane) + 1. <= room;
    let x = |lane: u16| bounds.left() + lane_width * (f32::from(lane) + 0.5);
    let (top, middle, bottom) = (bounds.top(), bounds.center().y, bounds.bottom());
    window.paint_layer(|window| {
        if row.has_child && fits(row.lane) {
            let center = x(row.lane);
            stroke(
                &[point(center, top), point(center, middle)],
                lane_color(row.color, cx),
                window,
            );
        }
        for edge in &row.edges {
            if !fits(edge.from.max(edge.to)) {
                continue;
            }
            let start = point(x(edge.from), if edge.from_node { middle } else { top });
            stroke(
                &[start, point(x(edge.to), bottom)],
                lane_color(edge.color, cx),
                window,
            );
        }
        if fits(row.lane) {
            let color = lane_color(row.color, cx);
            // Dots snap to the lane line; the checked-out commit is a ring so it stands out without color
            let radius = lane_width * if is_head { 0.42 } else { 0.31 };
            let dot = |radius: Pixels| Bounds {
                origin: point(x(row.lane) - radius, middle - radius),
                size: size(radius * 2., radius * 2.),
            };
            // Shapes in one layer have no defined order, so each overlapping shape gets its own
            window.paint_layer(|window| {
                window.paint_quad(gpui_kit::fill(dot(radius), color).corner_radii(radius));
                if is_head {
                    let inner = radius * 0.5;
                    let hole = gpui_kit::fill(dot(inner), cx.theme().background).corner_radii(inner);
                    window.paint_layer(|window| window.paint_quad(hole));
                }
            });
        }
    });
}

/// A straight line within a lane, or an S-curve between lanes.
fn stroke(ends: &[gpui_kit::Point<Pixels>; 2], color: Hsla, window: &mut Window) {
    let [from, to] = *ends;
    let mut path = PathBuilder::stroke(px(2.));
    path.move_to(from);
    if from.x == to.x {
        path.line_to(to);
    } else {
        let bend = (from.y + to.y) / 2.;
        path.cubic_bezier_to(to, point(from.x, bend), point(to.x, bend));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}
