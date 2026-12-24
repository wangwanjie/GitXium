//! Arranging the repositories on the home page. Only preferences change; the repositories stay as they are.

use std::path::Path;

use super::*;
use crate::{
    library::Library,
    settings::{RecentRepo, settings, update_settings},
};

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

pub fn toggle_favorite(path: &Path, cx: &mut App) {
    let library = &settings(cx).desktop.library;
    let favorite = library.find(path).is_some_and(|entry| entry.favorite);
    arrange(cx, |library| library.set_favorite(path, !favorite));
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

/// Creates a group, and puts a repository into it right away when one is given.
pub fn create_group(path: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    let spec = Prompt {
        title: t!("desktop.home.new_group"),
        note: None,
        fields: vec![Field::new(t!("desktop.home.group_name"))],
        toggles: Vec::new(),
        submit: t!("desktop.home.create_group"),
    };
    prompt(spec, window, cx, move |answers, _, cx| {
        arrange(cx, |library| {
            let name = library.add_group(answers.text(0));
            if let (Some(name), Some(path)) = (name, &path) {
                library.place(path, Some(&name), None);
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
pub fn group_project(path: PathBuf, window: &mut Window, cx: &mut App) {
    let library = &settings(cx).desktop.library;
    let mut options: Vec<String> = library.groups.iter().map(|group| group.name.clone()).collect();
    if options.is_empty() {
        create_group(Some(path), window, cx);
        return;
    }
    let (new, none) = (t!("desktop.home.other_group"), t!("desktop.home.no_group"));
    let named = options.len();
    options.push(new.clone());
    if library.find(&path).is_some_and(|entry| entry.group.is_some()) {
        options.push(none.clone());
    }
    let groups: Vec<String> = options[..named].to_vec();
    choose(
        t!("desktop.home.move_title", name = project_name(&path, cx)),
        t!("desktop.home.move_note"),
        options,
        window,
        cx,
        move |chosen, window, cx| {
            // A group of the user's may be called like one of the other entries
            if groups.iter().any(|group| group == chosen) {
                arrange(cx, |library| library.place(&path, Some(chosen), None));
            } else if chosen == new {
                create_group(Some(path.clone()), window, cx);
            } else {
                arrange(cx, |library| library.place(&path, None, None));
            }
        },
    );
}
