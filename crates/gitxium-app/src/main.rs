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
mod windows;

use std::path::PathBuf;

use gpui_kit::App;

use crate::settings::AppSettings;

/// Prepares everything a window needs. Tests pass their own configuration folder.
fn init(config: PathBuf, cx: &mut App) {
    gpui_kit::init(cx);
    cx.set_global(AppSettings::load(config));
    settings::apply_language(cx);
    themes::init(cx);
    windows::init(cx);
    actions::init(cx);
    let mut applied = settings::settings(cx).clone();
    cx.observe_global::<AppSettings>(move |cx| {
        let now = settings::settings(cx).clone();
        if now.language != applied.language {
            settings::apply_language(cx);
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
    let application = gpui_kit::application().with_assets(icons::AppAssets);
    // macOS keeps the application after the last window; clicking its icon brings a window back.
    // Elsewhere closing the last window quits, which is the default
    application.on_reopen(|cx| {
        if windows::all(cx).is_empty() {
            windows::open_first(Vec::new(), cx);
        }
    });
    application.run(move |cx| {
        init(settings::config_dir(), cx);
        windows::open_first(paths, cx);
        cx.activate(true);
    });
}
