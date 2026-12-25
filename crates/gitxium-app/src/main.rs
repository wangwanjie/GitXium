//! Entry point of the GitXium desktop client.

mod actions;
mod ai;
mod closing;
mod commands;
mod crash;
mod desktop;
mod dialogs;
#[cfg(feature = "driver")]
mod foreground;
mod format;
mod hosting;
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
mod updates;
mod views;
mod windows;

use std::{ffi::OsString, path::PathBuf};

use futures::{
    StreamExt as _,
    channel::mpsc::{UnboundedReceiver, unbounded},
};
use gpui_kit::{App, AppContext as _, QuitMode};

use crate::{
    instance::{Instance, Request, Start},
    settings::AppSettings,
};

/// Prepares everything a window needs. Tests pass their own configuration folder.
fn init(config: PathBuf, cx: &mut App) {
    let mut loaded = AppSettings::load(config.clone());
    let (session, stored) = session::load(&config, loaded.values.legacy_window());
    if stored {
        loaded.values.open_tabs.clear();
    }
    prepare(loaded, session, cx);
    #[cfg(feature = "driver")]
    foreground::log(cx);
    updates::init(cx);
}

/// The same for a process that only shows a comparison. The application may run next to it, so the files of its
/// settings and its windows are left alone, and nothing remains once the window is closed.
fn init_comparison(config: PathBuf, cx: &mut App) {
    let session = session::apart(&config);
    prepare(AppSettings::borrow(config), session, cx);
    cx.set_quit_mode(QuitMode::LastWindowClosed);
}

fn prepare(loaded: AppSettings, session: session::SessionStore, cx: &mut App) {
    gpui_kit::init(cx);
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
///
/// After `--link` comes what a web page wrote, on Windows by way of a command line that it can break out of. Then only
/// that one argument counts, and only as a link.
fn requested(arguments: impl Iterator<Item = OsString>) -> Request {
    let mut request = Request::default();
    let mut arguments: Vec<OsString> = arguments.collect();
    if let Some(at) = arguments.iter().position(|argument| argument == "--link") {
        let link = arguments.drain(..).nth(at + 1);
        let link = link.and_then(|link| link.into_string().ok());
        request
            .links
            .extend(link.filter(|link| gitxium_core::link::is_link(link)));
        return request;
    }
    for argument in arguments {
        let text = argument.to_string_lossy();
        if text.contains("://") {
            request.add(&text);
        } else if !text.starts_with('-') {
            let path = std::path::absolute(&argument).unwrap_or_else(|_| argument.into());
            request.folders.push(path);
        }
    }
    request
}

/// Something from outside while the application runs.
enum Call {
    /// Other processes left requests.
    Requests,
    /// The system wants this opened.
    Open(Request),
}

/// Opens the windows, and after that whatever is asked for from outside.
async fn serve(
    first: Request,
    instance: Option<Instance>,
    mut calls: UnboundedReceiver<Call>,
    cx: &mut gpui_kit::AsyncApp,
) {
    // Anything earlier would find no window and open one of its own
    cx.update(|cx| windows::restore(first.folders, cx)).await;
    cx.update(|cx| {
        links::follow_all(first.links, cx);
        views::crash_reports::mention(cx);
        updates::start(cx);
    });
    while let Some(call) = calls.next().await {
        let request = match call {
            Call::Open(request) => Some(request),
            Call::Requests => {
                // Answered from here, so that nobody relies on an application whose windows hang
                let inbox = instance.as_ref().and_then(Instance::inbox).map(PathBuf::from);
                cx.background_spawn(async move { instance::take(&inbox?) }).await
            }
        };
        if let Some(request) = request {
            cx.update(|cx| links::handle(request, cx)).await;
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

/// Logins that the command line tool takes from its environment, from which this application may have been started.
const LOGIN_VARIABLES: [&str; 2] = ["GITXIUM_HOSTING_TOKEN", "GITXIUM_HOSTING_URL"];

/// Drops what this process inherited and must not pass on to the shells, editors and other programs it starts. What
/// GitXium gives to its own Git commands only ever goes to those.
fn forget_inherited() {
    for name in gitxium_core::runner::PLACE_VARIABLES
        .into_iter()
        .chain(LOGIN_VARIABLES)
    {
        // SAFETY: called first of all, while there is no other thread that could read the environment
        unsafe { std::env::remove_var(name) };
    }
}

fn main() {
    forget_inherited();
    let comparison = requested_comparison();
    let request = requested(std::env::args_os().skip(1));
    let config = settings::config_dir();
    crash::install(&config);
    // A comparison is a window of its own, which the running application knows nothing about
    let mut instance = if comparison.is_some() {
        None
    } else {
        match instance::start(&config, &request) {
            Start::Handed => return,
            Start::First(instance) => Some(instance),
            Start::Alone => None,
        }
    };
    let (caller, calls) = unbounded();
    let application = gpui_kit::application().with_assets(icons::AppAssets);
    // macOS keeps the application after the last window; clicking its icon brings a window back.
    // Elsewhere closing the last window quits, which is the default
    if comparison.is_none() {
        application.on_reopen(|cx| {
            if windows::all(cx).is_empty() {
                windows::restore(Vec::new(), cx).detach();
            }
        });
    }
    // macOS reports folders and links this way, also those the application was started with
    let opened = caller.clone();
    application.on_open_urls(move |urls| {
        let mut request = Request::default();
        urls.iter().for_each(|url| request.add(url));
        let _ = opened.unbounded_send(Call::Open(request));
    });
    if let Some(instance) = &mut instance {
        instance.listen(move || caller.unbounded_send(Call::Requests).is_ok());
    }
    application.run(move |cx| {
        if let Some((old, new)) = comparison {
            init_comparison(config, cx);
            cx.activate(true);
            views::pair_window::open_paths(old, new, cx);
        } else {
            init(config, cx);
            cx.activate(true);
            cx.spawn(async move |cx| serve(request, instance, calls, cx).await)
                .detach();
        }
    });
}
