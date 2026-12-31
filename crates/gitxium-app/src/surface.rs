//! The layers of a main window: a tinted, frosted base that carries the bars and the side bar, and sheets that lie on
//! it like a second, denser pane of glass. What belongs together is told apart by depth, so that few lines are needed.
//!
//! GPUI blurs what is behind the window, not what is inside it. Menus therefore only let a hint of what is below them
//! through, and dialogs nothing.

use std::rc::Rc;

use gpui_kit::{
    App, Axis, Background, BoxShadow, Div, Global, Hsla, IntoElement as _, ParentElement as _, Rgba,
    Styled as _, Window, WindowBackgroundAppearance,
    base::{ResizeHandleRenderer, ResizeHandleState, Root},
    component::{ActiveTheme as _, Theme},
    div, hsla, linear_color_stop, linear_gradient, px, transparent_black, white,
};

use crate::{settings::settings, themes};

/// Where the system blurs what is behind a window reliably. Elsewhere the base would only be see-through, and what is
/// written on it hard to read.
pub const CAN_BLUR: bool = cfg!(target_os = "macos");

/// How much of the base and of a sheet the desktop may take at the highest transparency. Light text loses more to a
/// bright desktop than dark text does to a dark one.
const CLEAR_LIGHT: f32 = 0.45;
const CLEAR_DARK: f32 = 0.25;
const CLEAR_SHEET: f32 = 0.5;

/// What text needs at least whatever is behind the window: WCAG AA for what is read, and for the bars and the side bar
/// the ratio of large text where it is only a remark.
const READABLE: f32 = 4.5;
const NOTICEABLE: f32 = 3.;

/// Whether the system was asked for less transparency, as of the last look.
struct Reduced(bool);

impl Global for Reduced {}

/// Themes without shadows are made for a high contrast, which a changing background would take away.
pub fn is_frosted(cx: &App) -> bool {
    CAN_BLUR
        && settings(cx).desktop.frosted
        && cx.theme().shadow
        && !cx.try_global::<Reduced>().is_some_and(|reduced| reduced.0)
}

/// Asks the system whether transparency is to be reduced. Called again when a window comes to the front, as the user
/// may come back from there.
pub fn follow_system(cx: &mut App) {
    // The result of a test must not depend on the machine
    if CAN_BLUR && !cfg!(test) {
        let reduced = system_reduces();
        reduce(reduced, cx);
    }
}

pub fn reduce(reduced: bool, cx: &mut App) {
    if cx.try_global::<Reduced>().is_some_and(|before| before.0) != reduced {
        cx.set_global(Reduced(reduced));
        // Windows follow the theme
        themes::apply(cx);
    }
}

#[cfg(target_os = "macos")]
fn system_reduces() -> bool {
    objc2_app_kit::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency()
}

#[cfg(not(target_os = "macos"))]
fn system_reduces() -> bool {
    false
}

/// How opaque the two layers are.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Glass {
    base: f32,
    sheet: f32,
}

impl Glass {
    /// `transparency` goes from 0 to 1. A theme whose text would become hard to read stays more opaque than that.
    fn new(theme: &Theme, transparency: f32) -> Self {
        let transparency = if transparency.is_finite() {
            transparency.clamp(0., 1.)
        } else {
            0.
        };
        let clear = if theme.mode.is_dark() {
            CLEAR_DARK
        } else {
            CLEAR_LIGHT
        };
        let base = at_least(1. - clear * transparency, |base| {
            let glass = Self { base, sheet: 1. };
            glass.bases(theme).into_iter().all(|(solid, behind)| {
                keeps(theme.foreground, solid, behind, READABLE)
                    && keeps(theme.muted_foreground, solid, behind, NOTICEABLE)
            })
        });
        let sheet = at_least(1. - CLEAR_SHEET * transparency, |sheet| {
            let glass = Self { base, sheet };
            glass.sheets(theme).into_iter().all(|(solid, behind)| {
                keeps(theme.foreground, solid, behind, READABLE)
                    && keeps(theme.muted_foreground, solid, behind, READABLE)
            })
        });
        Self { base, sheet }
    }

    fn of(cx: &App) -> Self {
        if is_frosted(cx) {
            Self::new(cx.theme(), settings(cx).desktop.transparency / 100.)
        } else {
            Self { base: 1., sheet: 1. }
        }
    }

    /// Both ends of the base in front of the darkest and the brightest desktop: the color it has when it is opaque, and
    /// what it looks like.
    fn bases(self, theme: &Theme) -> [(Hsla, Hsla); 4] {
        let over = |color: Hsla, desktop: Hsla| (color, blend(desktop, color, self.base));
        [
            over(theme.title_bar, black()),
            over(theme.title_bar, white()),
            over(theme.sidebar, black()),
            over(theme.sidebar, white()),
        ]
    }

    /// The same for a sheet on it.
    fn sheets(self, theme: &Theme) -> [(Hsla, Hsla); 4] {
        self.bases(theme)
            .map(|(_, base)| (theme.background, blend(base, theme.background, self.sheet)))
    }
}

/// Whether text stays readable, or as readable as the theme made it on the opaque color.
fn keeps(text: Hsla, solid: Hsla, behind: Hsla, needed: f32) -> bool {
    contrast(text, behind) >= needed.min(contrast(text, solid))
}

/// The lowest opacity from `wanted` on that is good enough. Being opaque always is.
fn at_least(wanted: f32, is_enough: impl Fn(f32) -> bool) -> f32 {
    if is_enough(wanted) {
        return wanted;
    }
    let (mut low, mut high) = (wanted, 1.);
    for _ in 0..8 {
        let middle = (low + high) / 2.;
        if is_enough(middle) {
            high = middle;
        } else {
            low = middle;
        }
    }
    high
}

/// The ratio of WCAG: 1 for equal colors, 21 for black on white.
fn contrast(one: Hsla, other: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let color = color.to_rgb();
        let light = |part: f32| {
            if part <= 0.040_45 {
                part / 12.92
            } else {
                ((part + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * light(color.r) + 0.7152 * light(color.g) + 0.0722 * light(color.b) + 0.05
    };
    let (one, other) = (luminance(one), luminance(other));
    one.max(other) / one.min(other)
}

/// The most transparent color that looks like `color` in front of `behind`. In front of glass it lets that through,
/// where the color itself would lie on it like paint.
fn veil(color: Hsla, behind: Hsla) -> Hsla {
    let (to, from) = (color.to_rgb(), behind.to_rgb());
    let needed = |to: f32, from: f32| {
        if to < from {
            (from - to) / from
        } else if to > from {
            (to - from) / (1. - from)
        } else {
            0.
        }
    };
    let alpha = needed(to.r, from.r)
        .max(needed(to.g, from.g))
        .max(needed(to.b, from.b))
        .clamp(0., 1.);
    if alpha <= f32::EPSILON {
        return transparent_black();
    }
    let part = |to: f32, from: f32| ((to - (1. - alpha) * from) / alpha).clamp(0., 1.);
    Hsla::from(Rgba {
        r: part(to.r, from.r),
        g: part(to.g, from.g),
        b: part(to.b, from.b),
        a: alpha,
    })
}

/// Fits the colors that lie on a sheet to glass. Goes over a theme that has just been applied. Menus stay opaque: GPUI
/// cannot blur what is behind them within the window, so it would show through as a second text.
pub fn frost(cx: &mut App) {
    if !is_frosted(cx) {
        return;
    }
    Theme::update(cx, |theme| {
        theme.list_hover = veil(theme.list_hover, theme.background);
        theme.sidebar_accent = veil(theme.sidebar_accent, theme.background);
    });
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
    let (theme, tint) = (cx.theme(), Glass::of(cx).base);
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

fn black() -> Hsla {
    shade(1.)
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
    if is_frosted(cx) {
        // GPUI paints a shadow below the whole sheet as well, which would show through as dirt. Glass has an edge that
        // catches the light instead
        let light = if theme.mode.is_dark() {
            theme.foreground.alpha(0.16)
        } else {
            white().alpha(0.85)
        };
        return vec![shadow(0., 0., 1., light).inset()];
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
    solid_sheet(cx).bg(cx.theme().background.alpha(Glass::of(cx).sheet))
}

#[cfg(test)]
pub fn sheet_opacity(cx: &App) -> f32 {
    Glass::of(cx).sheet
}

/// A sheet nothing shines through, for terminals: programs choose their colors for a background that stays the same.
pub fn solid_sheet(cx: &App) -> Div {
    let theme = cx.theme();
    div()
        .size_full()
        .overflow_hidden()
        .rounded(theme.radius_lg)
        .pb(px(4.))
        .bg(theme.background)
        .shadow(sheet_shadow(cx))
}

/// What a divider shows to the pointer.
pub fn grip(axis: Axis, cx: &App) -> Div {
    let grip = match axis {
        Axis::Horizontal => div().w(px(3.)).h(px(36.)),
        Axis::Vertical => div().h(px(3.)).w(px(36.)),
    };
    grip.flex_none()
        .rounded_full()
        .bg(cx.theme().drag_border.opacity(0.7))
}

/// Between a sheet and what lies next to it the edge of the sheet is line enough. The handle only shows itself to the
/// pointer.
pub fn seam() -> ResizeHandleRenderer {
    Rc::new(|handle, _, cx| {
        let line = div().flex_none().flex().items_center().justify_center();
        let line = match handle.axis() {
            Axis::Horizontal => line.w(px(1.)).h_full(),
            Axis::Vertical => line.h(px(1.)).w_full(),
        };
        let grip = grip(handle.axis(), cx);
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
    fn built_in(cx: &mut gpui_kit::TestAppContext) -> Vec<Theme> {
        cx.update(|cx| {
            let dir = tempfile::tempdir().expect("temp dir");
            crate::init(dir.path().to_owned(), cx);
            let names: Vec<_> = themes::choices(cx);
            names
                .into_iter()
                .map(|choice| {
                    crate::settings::update_settings(cx, |settings| {
                        // As the theme is, without what is done to it for glass
                        settings.desktop.frosted = false;
                        settings.appearance = if choice.dark {
                            settings.dark_theme = choice.name.to_string();
                            crate::settings::Appearance::Dark
                        } else {
                            settings.light_theme = choice.name.to_string();
                            crate::settings::Appearance::Light
                        };
                    });
                    themes::apply(cx);
                    cx.theme().clone()
                })
                .collect()
        })
    }

    #[gpui_kit::test]
    fn text_stays_readable_whatever_the_desktop_looks_like(cx: &mut gpui_kit::TestAppContext) {
        let themes = built_in(cx);
        assert!(themes.len() >= 16);
        for theme in themes.iter().filter(|theme| theme.shadow) {
            let name = theme.theme_name();
            for transparency in [0., 0.5, 1., 7., f32::NAN] {
                let glass = Glass::new(theme, transparency);
                for (_, behind) in glass.bases(theme) {
                    let text = contrast(theme.foreground, behind);
                    assert!(text >= READABLE - 0.01, "{name} {transparency}: bars {text}");
                }
                for (_, behind) in glass.sheets(theme) {
                    for text in [theme.foreground, theme.muted_foreground] {
                        let text = contrast(text, behind);
                        assert!(text >= READABLE - 0.01, "{name} {transparency}: sheet {text}");
                    }
                    // The row that is selected or pointed at
                    for row in [theme.sidebar_accent, theme.list_hover] {
                        let row = veil(row, theme.background);
                        let text = contrast(theme.foreground, blend(behind, row.alpha(1.), row.a));
                        assert!(text >= READABLE, "{name} {transparency}: row {text}");
                    }
                }
            }
        }
    }

    #[gpui_kit::test]
    fn every_theme_becomes_glass_in_two_depths(cx: &mut gpui_kit::TestAppContext) {
        for theme in built_in(cx).iter().filter(|theme| theme.shadow) {
            let name = theme.theme_name();
            assert_eq!(Glass::new(theme, 0.), Glass { base: 1., sheet: 1. });
            let (some, most) = (Glass::new(theme, 0.5), Glass::new(theme, 1.));
            assert!(some.base < 0.95 && some.sheet < 0.9, "{name}: {some:?}");
            assert!(
                most.base <= some.base + 0.01 && most.sheet <= some.sheet + 0.01,
                "{name}: {most:?}"
            );
            // Less of the desktop comes through both layers than through one
            assert!((1. - most.base) * (1. - most.sheet) < 1. - most.base);
        }
    }

    #[test]
    fn a_veil_looks_like_its_color_in_front_of_the_background() {
        let color = |r: f32, g: f32, b: f32| Hsla::from(Rgba { r, g, b, a: 1. });
        for (to, behind) in [
            (color(0.90, 0.92, 0.99), white()),
            (color(0.14, 0.15, 0.19), color(0.09, 0.11, 0.15)),
            (color(0.3, 0.9, 0.2), color(0.5, 0.5, 0.5)),
        ] {
            let thin = veil(to, behind);
            assert!(thin.a < 1.);
            let (seen, to) = (blend(behind, thin.alpha(1.), thin.a).to_rgb(), to.to_rgb());
            for (seen, to) in [(seen.r, to.r), (seen.g, to.g), (seen.b, to.b)] {
                assert!((seen - to).abs() < 0.01, "{seen} {to}");
            }
        }
        assert_eq!(veil(white(), white()).a, 0.);
    }
}
