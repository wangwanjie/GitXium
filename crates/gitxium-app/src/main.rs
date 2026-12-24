//! Entry point of the GitXium desktop client.

mod actions;
mod ai;
mod closing;
mod commands;
mod crash;
mod desktop;
mod dialogs;
mod format;
mod icons;
mod impact;
mod instance;
mod library;
mod links;
mod motion;
mod overview;
mod session;
mod settings;
mod shell;
mod state;
mod terminal;
#[cfg(test)]
mod tests;
mod themes;
mod views;
mod windows;

use std::path::PathBuf;

use gpui_kit::App;

use crate::{
    instance::{Request, Start},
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
    terminal::init(cx);
    motion::apply(cx);
    cx.on_app_quit(|cx| {
        commands::forget_copies(cx);
        async {}
    })
    .detach();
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
                themes::Code::of(settings),
            )
        };
        if look(&now) != look(&applied) {
            themes::apply(cx);
        }
        if now.desktop.motion != applied.desktop.motion {
            motion::apply(cx);
        }
        applied = now;
    })
    .detach();
}

/// Folders and links given on the command line; everything that looks like an option is ignored,
/// because desktop launchers add their own.
fn requested() -> Request {
    let mut request = Request::default();
    for argument in std::env::args_os().skip(1) {
        let text = argument.to_string_lossy();
        if text.contains("://") {
            request.add(&text);
        } else if !text.starts_with('-') {
            let path = std::path::absolute(&argument).unwrap_or_else(|_| argument.into());
            request.paths.push(path);
        }
    }
    request
}

fn main() {
    let request = requested();
    let config = settings::config_dir();
    crash::install(&config);
    let (sender, requests) = futures::channel::mpsc::unbounded();
    match instance::claim(&config, &request) {
        Start::HandedOver => return,
        Start::First(listener) => {
            if let Some(listener) = listener {
                listener.serve(sender.clone());
            }
        }
    }
    let application = gpui_kit::application().with_assets(icons::AppAssets);
    // macOS keeps the application after the last window; clicking its icon brings a window back.
    // Elsewhere closing the last window quits, which is the default
    application.on_reopen(|cx| {
        if windows::all(cx).is_empty() {
            windows::restore(Vec::new(), cx).detach();
        }
    });
    // macOS reports folders and links this way, also those the application was started with
    application.on_open_urls(move |urls| {
        let mut request = Request::default();
        urls.iter().for_each(|url| request.add(url));
        let _ = sender.unbounded_send(request);
    });
    application.run(move |cx| {
        init(config, cx);
        let restored = windows::restore(request.paths, cx);
        cx.activate(true);
        cx.spawn(async move |cx| {
            restored.await;
            cx.update(|cx| {
                if !request.links.is_empty() {
                    let links = Request {
                        links: request.links,
                        ..Request::default()
                    };
                    links::handle(links, cx);
                }
                links::listen(requests, cx);
                views::crash_reports::mention(cx);
            });
        })
        .detach();
    });
}
