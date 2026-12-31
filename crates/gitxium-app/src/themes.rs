//! Built-in themes, user themes and switching between them.

use std::{rc::Rc, sync::Arc};

use gitxium_i18n::translate;
use gpui_kit::{
    Anchor, App, Global, Hsla, SharedString,
    component::{
        ActiveTheme as _, Theme, ThemeConfig, ThemeMode, ThemeRegistry, ThemeSet,
        highlighter::HighlightTheme, try_parse_color,
    },
    px,
};

use crate::{
    motion,
    settings::{AppSettings, Appearance, Settings, settings, update_settings},
};

pub const DEFAULT_LIGHT: &str = "GitXium Daylight";
pub const DEFAULT_DARK: &str = "GitXium Midnight";

/// `(translation id, file)`; the order is the order in the theme picker.
const BUILT_IN: [(&str, &str); 16] = [
    ("daylight", include_str!("../../../assets/themes/daylight.json")),
    ("midnight", include_str!("../../../assets/themes/midnight.json")),
    ("paper", include_str!("../../../assets/themes/paper.json")),
    ("aurora", include_str!("../../../assets/themes/aurora.json")),
    ("blossom", include_str!("../../../assets/themes/blossom.json")),
    ("ember", include_str!("../../../assets/themes/ember.json")),
    ("matcha", include_str!("../../../assets/themes/matcha.json")),
    ("graphite", include_str!("../../../assets/themes/graphite.json")),
    ("sea_salt", include_str!("../../../assets/themes/sea-salt.json")),
    ("abyss", include_str!("../../../assets/themes/abyss.json")),
    ("pine", include_str!("../../../assets/themes/pine.json")),
    ("neon", include_str!("../../../assets/themes/neon.json")),
    (
        "solarized_light",
        include_str!("../../../assets/themes/solarized-light.json"),
    ),
    (
        "solarized_dark",
        include_str!("../../../assets/themes/solarized-dark.json"),
    ),
    (
        "contrast_light",
        include_str!("../../../assets/themes/contrast-light.json"),
    ),
    (
        "contrast_dark",
        include_str!("../../../assets/themes/contrast-dark.json"),
    ),
];

struct BuiltIn {
    themes: Vec<(&'static str, Rc<ThemeConfig>)>,
}

impl Global for BuiltIn {}

/// A theme as listed in the picker.
#[derive(Clone)]
pub struct ThemeChoice {
    pub name: SharedString,
    pub label: SharedString,
    pub dark: bool,
}

/// Loads the built-in themes and watches the user's theme folder: saving a file there applies at once.
pub fn init(cx: &mut App) {
    let themes = BUILT_IN
        .iter()
        .flat_map(|(id, text)| {
            let set = serde_json::from_str::<ThemeSet>(text);
            set.map(|set| set.themes)
                .unwrap_or_default()
                .into_iter()
                .map(|theme| (*id, Rc::new(theme)))
        })
        .collect();
    cx.set_global(BuiltIn { themes });
    let dir = cx.global::<AppSettings>().dir().join("themes");
    // Applications of finished tests stay around, and with them their watchers, of which Linux allows 128 per user
    if !cfg!(test) {
        let _ = ThemeRegistry::watch_dir(dir, cx, apply);
    }
    cx.observe_global::<ThemeRegistry>(apply).detach();
    apply(cx);
}

pub fn toggle_appearance(cx: &mut App) {
    let dark = cx.theme().mode.is_dark();
    update_settings(cx, |settings| {
        settings.appearance = if dark { Appearance::Light } else { Appearance::Dark };
    });
}

fn find(name: &str, mode: ThemeMode, cx: &App) -> Option<Rc<ThemeConfig>> {
    let built_in = cx.global::<BuiltIn>().themes.iter().map(|(_, theme)| theme);
    // A user theme with a built-in's name wins, so people can adjust a built-in by copying it
    let user = ThemeRegistry::global(cx).themes().get(name);
    user.into_iter()
        .chain(built_in)
        .find(|theme| theme.name == name && theme.mode == mode)
        .cloned()
}

/// What of the look concerns code and sizes rather than the theme.
#[derive(Debug, Clone, PartialEq)]
pub struct Code {
    light: Option<String>,
    dark: Option<String>,
    font: Option<String>,
    size: Option<f32>,
    text_size: Option<f32>,
    text_font: Option<String>,
}

impl Code {
    pub fn of(settings: &Settings) -> Self {
        let desktop = &settings.desktop;
        Self {
            light: desktop.light_code.clone(),
            dark: desktop.dark_code.clone(),
            font: desktop.code_font.clone(),
            size: desktop.code_size,
            text_size: desktop.text_size,
            text_font: desktop.text_font.clone(),
        }
    }
}

/// The fonts for text and for code when neither the user nor the theme names one.
struct UsualFont(SharedString, SharedString);

impl Global for UsualFont {}

/// Sizes outside of this make the interface unusable, also when they come from an edited file.
pub const TEXT_SIZES: std::ops::RangeInclusive<f32> = 11.0..=24.0;
const TEXT_SIZE: f32 = 16.;
const CODE_SIZE: f32 = 13.;

/// Puts the user's fonts and code colors over those of the theme, which has just been applied.
fn apply_code(code: &Code, mode: ThemeMode, cx: &mut App) {
    if !cx.has_global::<UsualFont>() {
        let theme = cx.theme();
        let fonts = UsualFont(theme.font_family.clone(), theme.mono_font_family.clone());
        cx.set_global(fonts);
    }
    let UsualFont(usual_text, usual) = cx.global::<UsualFont>();
    let (usual_text, usual) = (usual_text.clone(), usual.clone());
    let config = if mode.is_dark() {
        cx.theme().dark_theme.clone()
    } else {
        cx.theme().light_theme.clone()
    };
    let name = if mode.is_dark() { &code.dark } else { &code.light };
    let colors = name.as_ref().and_then(|name| find(name, mode, cx));
    let limited = |size: f32| px(size.clamp(*TEXT_SIZES.start(), *TEXT_SIZES.end()));
    Theme::update(cx, |theme| {
        // A theme only sets what it mentions, so what an earlier choice left has to be replaced as well
        theme.font_size = limited(code.text_size.or(config.font_size).unwrap_or(TEXT_SIZE));
        theme.mono_font_size = limited(code.size.or(config.mono_font_size).unwrap_or(CODE_SIZE));
        theme.font_family = match (&code.text_font, &config.font_family) {
            (Some(font), _) => font.clone().into(),
            (None, Some(font)) => font.clone(),
            (None, None) => usual_text,
        };
        theme.mono_font_family = match (&code.font, &config.mono_font_family) {
            (Some(font), _) => font.clone().into(),
            (None, Some(font)) => font.clone(),
            (None, None) => usual,
        };
        let style = colors.as_ref().and_then(|colors| colors.highlight.clone());
        if let (Some(colors), Some(style)) = (&colors, style) {
            let mut highlight = HighlightTheme::clone(&theme.highlight_theme);
            highlight.name = colors.name.to_string();
            highlight.appearance = colors.mode;
            highlight.style = style;
            theme.highlight_theme = Arc::new(highlight);
        }
    });
}

/// Applies the themes and appearance chosen in the settings.
pub fn apply(cx: &mut App) {
    let chosen = settings(cx);
    let code = Code::of(chosen);
    let light =
        find(&chosen.light_theme, ThemeMode::Light, cx).or_else(|| find(DEFAULT_LIGHT, ThemeMode::Light, cx));
    let dark =
        find(&chosen.dark_theme, ThemeMode::Dark, cx).or_else(|| find(DEFAULT_DARK, ThemeMode::Dark, cx));
    let mode = match chosen.appearance {
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
        Appearance::System => cx.window_appearance().into(),
    };
    Theme::update(cx, |theme| {
        if let Some(light) = light {
            theme.light_theme = light;
        }
        if let Some(dark) = dark {
            theme.dark_theme = dark;
        }
        // Clear of the undo buttons at the top and of the footers and status bar at the bottom
        theme.notification.placement = Anchor::BottomRight;
        theme.notification.margins.bottom = px(84.);
        // What the components move by themselves keeps to the same times
        theme.motion.duration_fast = motion::FADE;
        theme.motion.duration_normal = motion::PANEL;
    });
    Theme::change(mode, None, cx);
    apply_code(&code, mode, cx);
    crate::surface::frost(cx);
}

/// The colors that make a theme recognizable, for a small picture of it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Swatch {
    pub background: Hsla,
    /// The two ends of the gradient behind everything.
    pub title_bar: Hsla,
    pub sidebar: Hsla,
    pub border: Hsla,
    pub selection: Hsla,
    pub text: Hsla,
    pub quiet: Hsla,
    pub primary: Hsla,
    pub lanes: [Hsla; 3],
}

/// `None` when there is no such theme. What a theme leaves out is taken from the current one.
pub fn swatch(name: &str, dark: bool, cx: &App) -> Option<Swatch> {
    let mode = if dark { ThemeMode::Dark } else { ThemeMode::Light };
    let config = find(name, mode, cx)?;
    let (colors, theme) = (&config.colors, cx.theme());
    let color = |text: &Option<SharedString>, other: Hsla| {
        let parsed = text.as_ref().and_then(|text| try_parse_color(text).ok());
        parsed.unwrap_or(other)
    };
    let background = color(&colors.background, theme.background);
    let primary = color(&colors.primary, theme.primary);
    Some(Swatch {
        background,
        title_bar: color(&colors.title_bar, background),
        sidebar: color(&colors.sidebar, background),
        border: color(&colors.border, theme.border),
        selection: color(&colors.sidebar_accent, theme.sidebar_accent),
        text: color(&colors.foreground, theme.foreground),
        quiet: color(&colors.muted_foreground, theme.muted_foreground),
        primary,
        lanes: [
            color(&colors.chart_1, primary),
            color(&colors.chart_2, theme.chart_2),
            color(&colors.chart_3, theme.chart_3),
        ],
    })
}

/// Built-in themes first, then the user's.
pub fn choices(cx: &App) -> Vec<ThemeChoice> {
    let built_in = &cx.global::<BuiltIn>().themes;
    let mut choices: Vec<ThemeChoice> = built_in
        .iter()
        .map(|(id, theme)| ThemeChoice {
            name: theme.name.clone(),
            label: translate(&format!("app.theme.{id}"), &[]).into(),
            dark: theme.mode.is_dark(),
        })
        .collect();
    let registry = ThemeRegistry::global(cx);
    for theme in registry.sorted_themes() {
        if registry.theme_path(&theme.name).is_some() && choices.iter().all(|other| other.name != theme.name)
        {
            choices.push(ThemeChoice {
                name: theme.name.clone(),
                label: theme.name.clone(),
                dark: theme.mode.is_dark(),
            });
        }
    }
    choices
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_themes_parse_and_define_every_lane_color() {
        let mut names = std::collections::HashSet::new();
        for (id, text) in BUILT_IN {
            let set: ThemeSet = serde_json::from_str(text).unwrap_or_else(|error| panic!("{id}: {error}"));
            assert_eq!(set.themes.len(), 1, "{id}");
            // Settings refer to a theme by its name, people by the translation
            assert!(names.insert(set.themes[0].name.clone()), "{id}");
            let key = format!("app.theme.{id}");
            assert_ne!(translate(&key, &[]), key);
            let value: serde_json::Value = serde_json::from_str(text).expect("json");
            for lane in 1..=5 {
                assert!(
                    value["themes"][0]["colors"][format!("chart.{lane}")].is_string(),
                    "{id}: chart.{lane}"
                );
            }
        }
    }
}
