//! Built-in themes, user themes and switching between them.

use std::rc::Rc;

use gitxium_i18n::translate;
use gpui_kit::{
    Anchor, App, Global, SharedString,
    component::{ActiveTheme as _, Theme, ThemeConfig, ThemeMode, ThemeRegistry, ThemeSet},
    px,
};

use crate::settings::{AppSettings, Appearance, settings, update_settings};

pub const DEFAULT_LIGHT: &str = "GitXium Daylight";
pub const DEFAULT_DARK: &str = "GitXium Midnight";

/// `(translation id, file)`; the order is the order in the theme picker.
const BUILT_IN: [(&str, &str); 8] = [
    ("daylight", include_str!("../../../assets/themes/daylight.json")),
    ("midnight", include_str!("../../../assets/themes/midnight.json")),
    ("paper", include_str!("../../../assets/themes/paper.json")),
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

/// Applies the themes and appearance chosen in the settings.
pub fn apply(cx: &mut App) {
    let chosen = settings(cx);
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
    });
    Theme::change(mode, None, cx);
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
        for (id, text) in BUILT_IN {
            let set: ThemeSet = serde_json::from_str(text).unwrap_or_else(|error| panic!("{id}: {error}"));
            assert_eq!(set.themes.len(), 1, "{id}");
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
