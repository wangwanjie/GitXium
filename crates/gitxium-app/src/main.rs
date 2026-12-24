//! Entry point of the GitXium desktop client.

mod actions;
mod ai;
mod closing;
mod commands;
mod dialogs;
mod format;
mod icons;
mod impact;
mod instance;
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

use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, unbounded},
};
use gpui_kit::{App, AppContext as _};

use crate::{
    instance::{Instance, Start},
    settings::AppSettings,
};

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

/// Something from outside while the application runs.
enum Call {
    /// Other processes left requests.
    Requests,
    /// The system wants these folders opened.
    #[cfg_attr(not(target_os = "macos"), expect(dead_code, reason = "only macOS sends them"))]
    Open(Vec<PathBuf>),
}

/// Opens the windows, and after that whatever is asked for from outside.
async fn serve(
    paths: Vec<PathBuf>,
    instance: Option<Instance>,
    mut calls: UnboundedReceiver<Call>,
    cx: &mut gpui_kit::AsyncApp,
) {
    // Anything earlier would find no window and open one of its own
    cx.update(|cx| windows::restore(paths, cx)).await;
    while let Some(call) = calls.next().await {
        let folders = match call {
            Call::Open(folders) => Some(folders),
            Call::Requests => {
                // Answered from here, so that nobody relies on an application whose windows hang
                let inbox = instance.as_ref().and_then(Instance::inbox).map(PathBuf::from);
                cx.background_spawn(async move { instance::take(&inbox?) }).await
            }
        };
        if let Some(folders) = folders {
            cx.update(|cx| windows::open_requested(folders, cx)).await;
        }
    }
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
    let config = settings::config_dir();
    // A comparison is a window of its own, which the running application knows nothing about
    let mut instance = if comparison.is_some() {
        None
    } else {
        match instance::start(&config, &paths) {
            Start::Handed => return,
            Start::First(instance) => Some(instance),
            Start::Alone => None,
        }
    };
    let (caller, calls) = unbounded();
    let application = gpui_kit::application().with_assets(icons::AppAssets);
    // macOS keeps the application after the last window; clicking its icon brings a window back.
    // Elsewhere closing the last window quits, which is the default
    application.on_reopen(|cx| {
        if windows::all(cx).is_empty() {
            windows::restore(Vec::new(), cx).detach();
        }
    });
    #[cfg(target_os = "macos")]
    {
        let caller = caller.clone();
        application.on_open_urls(move |urls| {
            let _ = caller.unbounded_send(Call::Open(instance::folders_of(&urls)));
        });
    }
    if let Some(instance) = &mut instance {
        instance.listen(move || caller.unbounded_send(Call::Requests).is_ok());
    }
    application.run(move |cx| {
        init(config, cx);
        if let Some((old, new)) = comparison {
            views::pair_window::open_paths(old, new, cx);
        } else {
            cx.spawn(async move |cx| serve(paths, instance, calls, cx).await)
                .detach();
        }
        cx.activate(true);
    });
}
