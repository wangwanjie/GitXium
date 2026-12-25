//! Arranging the repositories on the home page. Only preferences change; the repositories stay as they are.

use std::path::Path;

use gitxium_core::tools::ToolKind;
use gpui_kit::Context;

use super::*;
use crate::{
    dialogs::ask,
    library::Library,
    settings::{RecentRepo, settings, update_settings},
    shell::Shell,
};

/// More tabs than this are only opened after a question: each reads its repository.
const MANY_TABS: usize = 12;
const MANY_WINDOWS: usize = 4;

/// Opens repositories as tabs of this window.
pub fn open_projects(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    open_tabs(paths, Shell::open_all, window, cx);
}

/// Opens repositories as tabs of this window that show a terminal.
pub fn open_as_terminals(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    open_tabs(paths, Shell::open_terminals, window, cx);
}

fn open_tabs(
    paths: Vec<PathBuf>,
    open: fn(&mut Shell, Vec<PathBuf>, &mut Window, &mut Context<Shell>),
    window: &mut Window,
    cx: &mut App,
) {
    let id = window.window_handle().window_id();
    ask_if_many(
        paths,
        MANY_TABS,
        t!("desktop.home.many_tabs"),
        window,
        cx,
        move |paths, _, cx| {
            windows::later(id, cx, move |shell, window, cx| open(shell, paths, window, cx));
        },
    );
}

/// Opens each repository in a window of its own.
pub fn open_in_windows(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    open_windows(paths, window, cx, |paths, _, cx| {
        for path in paths {
            windows::open_new(cx, move |shell, window, cx| shell.open(path, window, cx));
        }
    });
}

/// Opens folders in the terminal program of the system or the one the user has chosen.
pub fn open_terminal_program(folders: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    open_windows(folders, window, cx, |folders, window, cx| {
        for folder in folders {
            open_with(ToolKind::Terminal, folder, window, cx);
        }
    });
}

fn open_windows(
    paths: Vec<PathBuf>,
    window: &mut Window,
    cx: &mut App,
    open: impl Fn(Vec<PathBuf>, &mut Window, &mut App) + 'static,
) {
    ask_if_many(
        paths,
        MANY_WINDOWS,
        t!("desktop.home.many_windows"),
        window,
        cx,
        open,
    );
}

/// Goes ahead with a few repositories, and with more than `limit` only after a question.
fn ask_if_many(
    paths: Vec<PathBuf>,
    limit: usize,
    effect: String,
    window: &mut Window,
    cx: &mut App,
    open: impl Fn(Vec<PathBuf>, &mut Window, &mut App) + 'static,
) {
    if paths.len() <= limit {
        open(paths, window, cx);
        return;
    }
    ask(
        t!("desktop.home.many_title", count = paths.len()),
        effect,
        t!("desktop.home.open_all"),
        window,
        cx,
        move |window, cx| open(paths.clone(), window, cx),
    );
}

/// Takes repositories off the home page. Asks first when a group, a name or the like would be lost with them.
pub fn forget_projects(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let arranged = settings(cx).desktop.library.count_arranged(&paths);
    let count = paths.len();
    let forget = move |_: &mut Window, cx: &mut App| {
        update_settings(cx, |settings| {
            settings.recent.retain(|recent| !paths.contains(&recent.path));
            settings.desktop.library.forget(&paths);
        });
    };
    if arranged == 0 {
        forget(window, cx);
        return;
    }
    confirm(
        Confirmation {
            title: t!("desktop.home.forget_title"),
            effect: t!("desktop.home.forget_effect", count = arranged),
            scope: t!("desktop.home.selected", count = count),
            undo: t!("desktop.home.forget_undo"),
            confirm: t!("desktop.home.forget_confirm"),
        },
        window,
        cx,
        forget,
    );
}

pub fn arrange(cx: &mut App, edit: impl FnOnce(&mut Library)) {
    update_settings(cx, |settings| edit(&mut settings.desktop.library));
}

/// The name the user gave a repository, or that of its folder.
pub fn project_name(path: &Path, cx: &App) -> String {
    settings(cx)
        .desktop
        .library
        .alias(path)
        .map_or_else(|| folder_name(path), str::to_owned)
}

pub fn folder_name(path: &Path) -> String {
    let recent = RecentRepo {
        path: path.to_owned(),
        ..RecentRepo::default()
    };
    recent.name()
}

/// Makes all of them favorites, or none when all are already.
pub fn toggle_favorites(paths: &[PathBuf], cx: &mut App) {
    let favorite = !settings(cx).desktop.library.are_favorites(paths);
    arrange(cx, |library| library.set_favorites(paths, favorite));
}

pub fn describe_project(path: PathBuf, window: &mut Window, cx: &mut App) {
    let entry = settings(cx)
        .desktop
        .library
        .find(&path)
        .cloned()
        .unwrap_or_default();
    let spec = Prompt {
        title: t!("desktop.home.describe_title", name = folder_name(&path)),
        note: Some(t!("desktop.home.describe_note")),
        fields: vec![
            Field::new(t!("desktop.home.alias"))
                .value(entry.alias.unwrap_or_default())
                .placeholder(folder_name(&path))
                .optional(),
            Field::new(t!("desktop.home.note"))
                .value(entry.note.unwrap_or_default())
                .optional(),
        ],
        toggles: Vec::new(),
        submit: t!("app.common.save"),
    };
    prompt(spec, window, cx, move |answers, _, cx| {
        arrange(cx, |library| {
            library.describe(&path, answers.text(0), answers.text(1))
        });
    });
}

/// Creates a group and puts the given repositories into it right away.
pub fn create_group(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let spec = Prompt {
        title: t!("desktop.home.new_group"),
        note: None,
        fields: vec![Field::new(t!("desktop.home.group_name"))],
        toggles: Vec::new(),
        submit: t!("desktop.home.create_group"),
    };
    prompt(spec, window, cx, move |answers, _, cx| {
        arrange(cx, |library| {
            if let Some(name) = library.add_group(answers.text(0)) {
                library.place(&paths, Some(&name), None);
            }
        });
    });
}

pub fn rename_group(name: String, window: &mut Window, cx: &mut App) {
    let spec = Prompt {
        title: t!("desktop.home.rename_group"),
        note: None,
        fields: vec![Field::new(t!("desktop.home.group_name")).value(name.clone())],
        toggles: Vec::new(),
        submit: t!("app.common.save"),
    };
    prompt(spec, window, cx, move |answers, window, cx| {
        let mut done = false;
        arrange(cx, |library| done = library.rename_group(&name, answers.text(0)));
        if !done {
            windows::refuse(
                t!("desktop.home.group_exists", name = answers.text(0)),
                window,
                cx,
            );
        }
    });
}

/// Lets the user pick a group, a new one, or none.
pub fn group_projects(paths: Vec<PathBuf>, window: &mut Window, cx: &mut App) {
    let library = &settings(cx).desktop.library;
    let mut options: Vec<String> = library.groups.iter().map(|group| group.name.clone()).collect();
    if options.is_empty() {
        create_group(paths, window, cx);
        return;
    }
    let (new, none) = (t!("desktop.home.other_group"), t!("desktop.home.no_group"));
    let named = options.len();
    options.push(new.clone());
    let is_grouped = |path: &PathBuf| library.find(path).is_some_and(|entry| entry.group.is_some());
    if paths.iter().any(is_grouped) {
        options.push(none.clone());
    }
    let groups: Vec<String> = options[..named].to_vec();
    let title = match &paths[..] {
        [path] => t!("desktop.home.move_title", name = project_name(path, cx)),
        _ => t!("desktop.home.move_many_title", count = paths.len()),
    };
    choose(
        title,
        t!("desktop.home.move_note"),
        options,
        window,
        cx,
        move |chosen, window, cx| {
            // A group of the user's may be called like one of the other entries
            if groups.iter().any(|group| group == chosen) {
                arrange(cx, |library| library.place(&paths, Some(chosen), None));
            } else if chosen == new {
                create_group(paths.clone(), window, cx);
            } else {
                arrange(cx, |library| library.place(&paths, None, None));
            }
        },
    );
}
