//! Entry point of the GitXium desktop client.

mod actions;
mod ai;
mod closing;
mod commands;
mod dialogs;
mod format;
mod icons;
mod impact;
mod session;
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
    let mut loaded = AppSettings::load(config.clone());
    let (session, stored) = session::load(&config, loaded.values.legacy_window());
    if stored {
        loaded.values.open_tabs.clear();
    }
    cx.set_global(loaded);
    cx.set_global(session);
    session::init(cx);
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

/// `--compare OLD NEW` only shows the difference between two files or folders.
fn requested_comparison() -> Option<(PathBuf, PathBuf)> {
    let mut arguments = std::env::args_os().skip(1);
    if arguments.next()? != "--compare" {
        return None;
    }
    let mut path = || {
        let path = arguments.next()?;
        Some(std::path::absolute(&path).unwrap_or_else(|_| path.into()))
    };
    Some((path()?, path()?))
}

fn main() {
    let comparison = requested_comparison();
    let paths = requested_paths();
    let application = gpui_kit::application().with_assets(icons::AppAssets);
    // macOS keeps the application after the last window; clicking its icon brings a window back.
    // Elsewhere closing the last window quits, which is the default
    application.on_reopen(|cx| {
        if windows::all(cx).is_empty() {
            windows::restore(Vec::new(), cx).detach();
        }
    });
    application.run(move |cx| {
        init(settings::config_dir(), cx);
        match comparison {
            Some((old, new)) => views::pair_window::open_paths(old, new, cx),
            None => windows::restore(paths, cx).detach(),
        }
        cx.activate(true);
    });
}
