//! The layers of a main window: a tinted, frosted base that carries the bars and the side bar, and sheets that lie on
//! it. What belongs together is told apart by depth, so that few lines are needed.

use std::rc::Rc;

use gpui_kit::{
    App, Axis, Background, BoxShadow, Div, Hsla, IntoElement as _, ParentElement as _, Rgba, Styled as _,
    Window, WindowBackgroundAppearance,
    base::{ResizeHandleRenderer, ResizeHandleState, Root},
    component::ActiveTheme as _,
    div, hsla, linear_color_stop, linear_gradient, px, transparent_black, white,
};

use crate::settings::settings;

/// Where the system blurs what is behind a window reliably. Elsewhere the base would only be see-through, and what is
/// written on it hard to read.
pub const CAN_BLUR: bool = cfg!(target_os = "macos");

/// How much of the tint covers the blurred desktop. Light text loses more to a bright desktop than dark text does to a
/// dark one.
const TINT_LIGHT: f32 = 0.78;
const TINT_DARK: f32 = 0.91;

/// Themes without shadows are made for a high contrast, which a changing background would take away.
pub fn is_frosted(cx: &App) -> bool {
    CAN_BLUR && settings(cx).desktop.frosted && cx.theme().shadow
}

/// Makes a window let the desktop through, or not any more. Has to follow every change of the theme.
pub fn dress(window: &mut Window, cx: &mut App) {
    let frosted = is_frosted(cx);
    window.set_background_appearance(if frosted {
        WindowBackgroundAppearance::Blurred
    } else {
        WindowBackgroundAppearance::Opaque
    });
    if let Some(root) = window.root::<Root>().flatten() {
        root.update(cx, |root, cx| {
            // The root fills the window with the opaque background of the theme otherwise
            root.style().background = frosted.then(|| transparent_black().into());
            cx.notify();
        });
    }
}

/// The base of a main window, from the color of the title bar down to that of the side bar.
pub fn base(cx: &App) -> Background {
    let theme = cx.theme();
    let tint = match (is_frosted(cx), theme.mode.is_dark()) {
        (false, _) => 1.,
        (true, true) => TINT_DARK,
        (true, false) => TINT_LIGHT,
    };
    wash(theme.title_bar.alpha(tint), theme.sidebar.alpha(tint))
}

/// The gradient of the base, also for pictures of other themes.
pub fn wash(top: Hsla, bottom: Hsla) -> Background {
    linear_gradient(
        // Slightly from the left, where the eye starts
        165.,
        linear_color_stop(top, 0.),
        linear_color_stop(bottom, 0.6),
    )
}

fn shade(alpha: f32) -> Hsla {
    hsla(0., 0., 0., alpha)
}

/// GPUI takes the blur of a shadow as its deviation, which is half of what CSS calls blur.
fn shadow(y: f32, blur: f32, spread: f32, color: Hsla) -> BoxShadow {
    BoxShadow::new(px(0.), px(y), color)
        .blur_radius(px(blur))
        .spread_radius(px(spread))
}

/// The shadow of a sheet, with a thin line as its outermost edge.
fn sheet_shadow(cx: &App) -> Vec<BoxShadow> {
    let theme = cx.theme();
    if !theme.shadow {
        return vec![shadow(0., 0., 1., theme.border)];
    }
    if theme.mode.is_dark() {
        vec![
            shadow(0., 0., 1., theme.foreground.alpha(0.09)),
            shadow(1., 2., 0., shade(0.35)),
            shadow(6., 12., -2., shade(0.35)),
        ]
    } else {
        // A shadow in the color of the text looks like less light, a black one like dirt
        let ink = theme.foreground;
        vec![
            shadow(0., 0., 1., ink.alpha(0.07)),
            shadow(1., 1.5, 0., ink.alpha(0.07)),
            shadow(6., 12., -2., ink.alpha(0.10)),
        ]
    }
}

/// What content lies on. GPUI cuts off along straight lines only, so nothing inside may paint into the corners: the
/// views leave their background to the sheet, and the lowest pixels stay free.
pub fn sheet(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .size_full()
        .overflow_hidden()
        .rounded(theme.radius_lg)
        .pb(px(4.))
        .bg(theme.background)
        .shadow(sheet_shadow(cx))
}

/// Between a sheet and what lies next to it the edge of the sheet is line enough. The handle only shows itself to the
/// pointer.
pub fn seam() -> ResizeHandleRenderer {
    Rc::new(|handle, _, cx| {
        let line = div().flex_none().flex().items_center().justify_center();
        let (line, grip) = match handle.axis() {
            Axis::Horizontal => (line.w(px(1.)).h_full(), div().w(px(3.)).h(px(36.))),
            Axis::Vertical => (line.h(px(1.)).w_full(), div().h(px(3.)).w(px(36.))),
        };
        let grip = grip
            .flex_none()
            .rounded_full()
            .bg(cx.theme().drag_border.opacity(0.7));
        let is_idle = handle.state() == ResizeHandleState::Idle;
        Some(line.children((!is_idle).then_some(grip)).into_any_element())
    })
}

/// The fill of something raised. On a dark base it has to be lighter than that, or it would look like a hole.
pub fn raised_fill(cx: &App) -> Hsla {
    let theme = cx.theme();
    if theme.mode.is_dark() {
        blend(theme.title_bar, theme.foreground, 0.14)
    } else {
        theme.tab_active
    }
}

/// Something small that is raised from the base, such as the open tab.
pub fn raised(cx: &App) -> Vec<BoxShadow> {
    let theme = cx.theme();
    if !theme.shadow {
        return vec![shadow(0., 0., 1., theme.border)];
    }
    let (edge, ink) = if theme.mode.is_dark() {
        (theme.foreground.alpha(0.08), shade(0.35))
    } else {
        (theme.foreground.alpha(0.07), theme.foreground.alpha(0.12))
    };
    vec![shadow(0., 0., 1., edge), shadow(1., 1.5, 0., ink)]
}

/// `amount` of `other` over `color`.
pub fn blend(color: Hsla, other: Hsla, amount: f32) -> Hsla {
    let (color, other) = (color.to_rgb(), other.to_rgb());
    let part = |from: f32, to: f32| from + (to - from) * amount;
    Hsla::from(Rgba {
        r: part(color.r, other.r),
        g: part(color.g, other.g),
        b: part(color.b, other.b),
        a: part(color.a, other.a),
    })
}

/// Fills with a color as if light fell on it from above. The lower end is the color itself.
pub fn lit(color: Hsla, cx: &App) -> Background {
    let theme = cx.theme();
    if !theme.shadow {
        return color.into();
    }
    let light = if theme.mode.is_dark() { 0.14 } else { 0.10 };
    let above = blend(color, white(), light);
    linear_gradient(180., linear_color_stop(above, 0.), linear_color_stop(color, 1.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blending_goes_from_one_color_to_the_other() {
        let (black, white) = (shade(1.), white());
        assert_eq!(blend(black, white, 0.).to_rgb(), black.to_rgb());
        assert_eq!(blend(black, white, 1.).to_rgb(), white.to_rgb());
        assert!((blend(black, white, 0.25).l - 0.25).abs() < 0.01);
    }
}
