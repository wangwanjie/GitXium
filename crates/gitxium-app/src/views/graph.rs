//! Paints the lanes of one history row.

use gitxium_core::graph::GraphRow;
use gpui_kit::{
    App, Bounds, Hsla, IntoElement, PathBuilder, Pixels, Styled as _, Window, canvas,
    component::ActiveTheme as _, point, px, rems, size,
};

/// Lanes beyond this are clipped, so a wild merge history never pushes the subject off screen.
pub const MAX_LANES: u16 = 14;
/// Width of one lane, in rems.
pub const LANE_WIDTH: f32 = 0.9;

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

/// `lanes` is the width shared by all visible rows, which keeps subjects aligned.
pub fn cell(row: GraphRow, lanes: u16, is_head: bool) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, cx| paint(&row, bounds, is_head, window, cx),
    )
    .flex_none()
    .h_full()
    .w(rems(f32::from(lanes.clamp(1, MAX_LANES)) * LANE_WIDTH + 0.3))
}

fn paint(row: &GraphRow, bounds: Bounds<Pixels>, is_head: bool, window: &mut Window, cx: &mut App) {
    let lane_width = rems(LANE_WIDTH).to_pixels(window.rem_size());
    let x = |lane: u16| bounds.left() + lane_width * (f32::from(lane) + 0.5);
    let (top, middle, bottom) = (bounds.top(), bounds.center().y, bounds.bottom());
    window.paint_layer(|window| {
        if row.has_child && row.lane < MAX_LANES {
            let center = x(row.lane);
            stroke(
                &[point(center, top), point(center, middle)],
                lane_color(row.color, cx),
                window,
            );
        }
        for edge in &row.edges {
            if edge.from.max(edge.to) >= MAX_LANES {
                continue;
            }
            let start = point(x(edge.from), if edge.from_node { middle } else { top });
            stroke(
                &[start, point(x(edge.to), bottom)],
                lane_color(edge.color, cx),
                window,
            );
        }
        if row.lane < MAX_LANES {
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
