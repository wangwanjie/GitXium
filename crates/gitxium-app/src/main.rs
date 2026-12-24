//! Entry point of the GitXium desktop client.

mod actions;
mod ai;
mod commands;
mod dialogs;
mod format;
mod icons;
mod impact;
mod settings;
mod shell;
mod state;
#[cfg(test)]
mod tests;
mod themes;
mod views;

use std::path::PathBuf;

use gpui_kit::{
    App, AppContext as _, TaskExt as _, WindowBounds, WindowOptions, component::TitleBar, px, size,
};

use crate::settings::AppSettings;

/// Prepares everything a window needs. Tests pass their own configuration folder.
fn init(config: PathBuf, cx: &mut App) {
    gpui_kit::init(cx);
    cx.set_global(AppSettings::load(config));
    settings::apply_language(cx);
    themes::init(cx);
    actions::init(cx);
    let mut applied = settings::settings(cx).clone();
    cx.observe_global::<AppSettings>(move |cx| {
        let now = settings::settings(cx).clone();
        if now.language != applied.language {
            settings::apply_language(cx);
            actions::set_menus(cx);
        }
        let look = |settings: &settings::Settings| {
            (
                settings.appearance,
                settings.light_theme.clone(),
                settings.dark_theme.clone(),
            )
        };
        if look(&now) != look(&applied) {
            themes::apply(cx);
        }
        applied = now;
    })
    .detach();
}

/// Paths given on the command line; everything that looks like an option is ignored,
/// because desktop launchers add their own.
fn requested_paths() -> Vec<PathBuf> {
    std::env::args_os()
        .skip(1)
        .filter(|argument| !argument.to_string_lossy().starts_with('-'))
        .map(|argument| std::path::absolute(&argument).unwrap_or_else(|_| argument.into()))
        .collect()
}

fn main() {
    let paths = requested_paths();
    gpui_kit::application()
        .with_assets(icons::AppAssets)
        .run(move |cx| {
            init(settings::config_dir(), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1280.), px(800.)), cx)),
                window_min_size: Some(size(px(880.), px(560.))),
                app_id: Some("cn.vanjay.GitXium".into()),
                ..TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, move |window, cx| {
                cx.new(|cx| shell::Shell::new(paths, window, cx))
            })
            .detach_and_log_err(cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}
