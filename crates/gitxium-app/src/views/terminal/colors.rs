//! What the colors of programs look like in the theme.
//!
//! The 256 colors are made for dark terminals: prompts and tools put bright text on nearly black bars. With a light
//! theme their fixed values would leave black bars on a white screen, so the colors beyond the first sixteen are then
//! blended from those of the theme, from its background where they are black to its text where they are white.
//! Exact colors are left alone, because a program that uses them has chosen its whole look.

use gitxium_terminal::{Color, Named, Palette, Rgb, Run, fixed};
use gpui_kit::{Hsla, component::Theme};

/// Text in one of the 256 colors is told from what is behind it by at least this ratio in a light theme.
const CONTRAST: f32 = 3.;
/// Bends the shades of gray toward the background: a step that is hardly seen next to black is a heavy one next to
/// white.
const GRAYS: f32 = 1.5;

pub(super) fn exact(color: Rgb) -> Hsla {
    gpui_kit::rgb(u32::from_be_bytes([0, color.r, color.g, color.b])).into()
}

fn plain(color: Hsla) -> Rgb {
    let color = color.to_rgb();
    let channel = |value: f32| (value.clamp(0., 1.) * 255.).round() as u8;
    Rgb {
        r: channel(color.r),
        g: channel(color.g),
        b: channel(color.b),
    }
}

/// Black and white have to stay readable on any background, so they come from the text colors of the theme.
fn classic(index: u8, theme: &Theme) -> Hsla {
    let dark = theme.mode.is_dark();
    match index {
        0 if dark => theme.muted,
        0 => theme.foreground,
        1 => theme.red,
        2 => theme.green,
        3 => theme.yellow,
        4 => theme.blue,
        5 => theme.magenta,
        6 => theme.cyan,
        7 if dark => theme.foreground,
        7 => theme.muted_foreground,
        8 => theme.muted_foreground,
        // The light variants are meant for areas; as text on a light background they would be hard to read
        9 if dark => theme.red_light,
        9 => theme.red,
        10 if dark => theme.green_light,
        10 => theme.green,
        11 if dark => theme.yellow_light,
        11 => theme.yellow,
        12 if dark => theme.blue_light,
        12 => theme.blue,
        13 if dark => theme.magenta_light,
        13 => theme.magenta,
        14 if dark => theme.cyan_light,
        14 => theme.cyan,
        _ => theme.foreground,
    }
}

pub(super) fn palette(theme: &Theme) -> Palette {
    Palette {
        foreground: plain(theme.foreground),
        background: plain(theme.background),
        cursor: plain(theme.caret),
        classic: std::array::from_fn(|index| plain(classic(index as u8, theme))),
    }
}

/// A color as amounts of light, which is what the eye adds up.
type Light = [f32; 3];

fn light(color: Hsla) -> Light {
    let color = color.to_rgb();
    [color.r, color.g, color.b].map(|value| {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn from_light(light: Light) -> Hsla {
    let [r, g, b] = light.map(|value| {
        let value = value.clamp(0., 1.);
        if value <= 0.003_130_8 {
            value * 12.92
        } else {
            1.055 * value.powf(1. / 2.4) - 0.055
        }
    });
    gpui_kit::Rgba { r, g, b, a: 1. }.into()
}

/// A color in Oklab, where halfway between two colors also looks halfway.
type Lab = [f32; 3];

fn lab(color: Hsla) -> Lab {
    let [r, g, b] = light(color);
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn from_lab([lightness, a, b]: Lab) -> Hsla {
    let l = (lightness + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m = (lightness - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s = (lightness - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    from_light([
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ])
}

fn blend(from: Lab, to: Lab, part: f32) -> Lab {
    std::array::from_fn(|ix| from[ix] + (to[ix] - from[ix]) * part)
}

/// The ratio of WCAG: 1 for equal colors, 21 for black on white.
fn contrast(one: Hsla, other: Hsla) -> f32 {
    let luminance = |color| {
        let [r, g, b] = light(color);
        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
    };
    let (one, other) = (luminance(one), luminance(other));
    one.max(other) / one.min(other)
}

/// The colors of one theme, prepared for the many texts of a screen.
pub(super) struct Colors<'a> {
    theme: &'a Theme,
    /// The corners of the color cube in a light theme: background, red, green, yellow, blue, magenta, cyan and text.
    corners: Option<[Lab; 8]>,
}

impl<'a> Colors<'a> {
    pub fn new(theme: &'a Theme) -> Self {
        let corners = (!theme.mode.is_dark()).then(|| {
            std::array::from_fn(|ix| {
                lab(match ix {
                    0 => theme.background,
                    7 => theme.foreground,
                    ix => classic(ix as u8, theme),
                })
            })
        });
        Self { theme, corners }
    }

    pub fn get(&self, color: Color) -> Hsla {
        match color {
            Color::Exact(rgb) => exact(rgb),
            Color::Indexed(index) => self.indexed(index),
            Color::Named(Named::Foreground) => self.theme.foreground,
            Color::Named(Named::Background) => self.theme.background,
            Color::Named(Named::Classic(index)) => classic(index, self.theme),
        }
    }

    fn indexed(&self, index: u8) -> Hsla {
        let Some(corners) = &self.corners else {
            return exact(fixed(index));
        };
        match index {
            0..=15 => classic(index, self.theme),
            16..=231 => {
                let index = index - 16;
                let part = |step: u8| f32::from(step) / 5.;
                let (red, green, blue) = (part(index / 36), part(index / 6 % 6), part(index % 6));
                let edge = |ix: usize| blend(corners[ix], corners[ix + 1], red);
                let side = |ix: usize| blend(edge(ix), edge(ix + 2), green);
                from_lab(blend(side(0), side(4), blue))
            }
            // Black and white themselves are in the cube
            _ => {
                let part = (f32::from(index - 231) / 25.).powf(GRAYS);
                from_lab(blend(corners[0], corners[7], part))
            }
        }
    }

    /// The color of a text on what is painted behind it.
    pub fn text(&self, run: &Run, behind: Hsla) -> Hsla {
        let front = self.get(run.color);
        let is_indexed = |color| matches!(color, Color::Indexed(_));
        let blended = self.corners.is_some() && (is_indexed(run.color) || is_indexed(run.background));
        if !blended || contrast(front, behind) >= CONTRAST {
            return front;
        }
        // Toward the end that is further away, and only as far as necessary, so that the hue can still be told
        let ends = [self.theme.foreground, self.theme.background];
        let [text, ground] = ends.map(|end| contrast(end, behind));
        let end = if text >= ground { ends[0] } else { ends[1] };
        let (from, to) = (lab(front), lab(end));
        (1..10)
            .map(|step| from_lab(blend(from, to, step as f32 / 10.)))
            .find(|color| contrast(*color, behind) >= CONTRAST)
            .unwrap_or(end)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::component::{ThemeColor, ThemeMode};

    use super::*;

    /// The colors of Daylight, or of a dark theme.
    fn theme(mode: ThemeMode) -> Theme {
        let color = |value: u32| -> Hsla { gpui_kit::rgb(value).into() };
        let mut theme = Theme::from(&ThemeColor::default());
        theme.mode = mode;
        let (ground, text) = if mode.is_dark() {
            (0x10131f, 0xe8ebf5)
        } else {
            (0xffffff, 0x1a2033)
        };
        theme.background = color(ground);
        theme.foreground = color(text);
        theme.muted_foreground = color(0x586077);
        theme.red = color(0xc8322f);
        theme.green = color(0x1f7a45);
        theme.yellow = color(0x8f5b00);
        theme.blue = color(0x2d5be3);
        theme.magenta = color(0x8a3fc0);
        theme.cyan = color(0x0b7285);
        theme
    }

    fn run(color: Color, background: Color) -> Run {
        Run {
            columns: 0..1,
            text: "x".into(),
            color,
            background,
            bold: false,
            italic: false,
            dim: false,
            underline: false,
            strikeout: false,
            selected: false,
            found: false,
        }
    }

    #[test]
    fn bars_of_prompts_are_light_in_a_light_theme() {
        let theme = theme(ThemeMode::Light);
        let colors = Colors::new(&theme);
        // The backgrounds Powerlevel10k offers, and its colors for folders, branches, changes and separators
        for bar in [234, 236, 238, 240] {
            let behind = colors.get(Color::Indexed(bar));
            assert!(contrast(behind, theme.background) < 1.8, "{bar}: {behind:?}");
            for text in [31, 39, 76, 178, 244, 246, 248, 255] {
                let front = colors.text(&run(Color::Indexed(text), Color::Indexed(bar)), behind);
                assert!(contrast(front, behind) >= CONTRAST, "{text} on {bar}: {front:?}");
            }
        }
    }

    #[test]
    fn black_and_white_change_places_in_a_light_theme() {
        let theme = theme(ThemeMode::Light);
        let colors = Colors::new(&theme);
        assert_eq!(plain(colors.get(Color::Indexed(16))), plain(theme.background));
        assert_eq!(plain(colors.get(Color::Indexed(231))), plain(theme.foreground));
        assert_eq!(plain(colors.get(Color::Indexed(196))), plain(theme.red));
        assert_eq!(plain(colors.get(Color::Indexed(46))), plain(theme.green));
        assert_eq!(plain(colors.get(Color::Indexed(21))), plain(theme.blue));
    }

    #[test]
    fn text_is_readable_on_every_one_of_the_colors() {
        let theme = theme(ThemeMode::Light);
        let colors = Colors::new(&theme);
        for index in 16..=255 {
            let back = Color::Indexed(index);
            for text in [
                back,
                Color::Named(Named::Foreground),
                Color::Named(Named::Classic(4)),
            ] {
                let front = colors.text(&run(text, back), colors.get(back));
                let ratio = contrast(front, colors.get(back));
                assert!(ratio >= CONTRAST, "{text:?} on {index}: {ratio}");
            }
        }
    }

    #[test]
    fn dark_themes_and_exact_colors_keep_what_programs_asked_for() {
        let gray = Rgb { r: 48, g: 48, b: 48 };
        let dark = theme(ThemeMode::Dark);
        assert_eq!(plain(Colors::new(&dark).get(Color::Indexed(236))), gray);
        for mode in [ThemeMode::Light, ThemeMode::Dark] {
            let theme = theme(mode);
            let colors = Colors::new(&theme);
            let run = run(Color::Exact(gray), Color::Exact(gray));
            assert_eq!(plain(colors.text(&run, colors.get(run.background))), gray);
        }
    }
}
