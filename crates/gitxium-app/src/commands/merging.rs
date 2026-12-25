//! Opening the merge window for all kinds of files, and setting it up as the tool of Git.

use gitxium_core::{
    content::ContentSource,
    merge::{
        files::{Inputs, MAX_BYTES, Source},
        tool::{self, Setting},
    },
    model::DiffSource,
    pairs::file_name,
};
use gpui_kit::{
    ParentElement as _, Styled as _,
    component::{
        ActiveTheme as _, WindowExt as _, notification::Notification, scroll::ScrollableElement as _, v_flex,
    },
    div, rems,
};

use super::{pairs::pick, *};
use crate::{
    actions::target::Files,
    dialogs,
    state::merging::{Goal, Request},
    views::merge_window,
};

/// Two files on disk, and what both began as if that is known.
pub fn merge_paths(base: Option<PathBuf>, left: PathBuf, right: PathBuf, goal: Goal) -> Request {
    let titles = [&left, &right].map(|path| path.display().to_string());
    Request {
        name: file_name(match &goal {
            Goal::File(path) => path,
            _ => &right,
        }),
        inputs: Inputs {
            labels: [file_name(&left), file_name(&right)],
            left: Source::File(left),
            right: Source::File(right),
            base: base.map(Source::File),
        },
        titles,
        goal,
        begun: None,
        encoding: None,
    }
}

fn open_paths(base: Option<PathBuf>, left: PathBuf, right: PathBuf, cx: &mut App) {
    merge_window::open(merge_paths(base, left, right, Goal::Choose), None, cx);
}

pub fn merge_any_files(with_base: bool, window: &mut Window, cx: &mut App) {
    if with_base {
        pick(false, t!("merging.pick_base"), window, cx, |base, window, cx| {
            pick_sides(Some(base), window, cx);
        });
    } else {
        pick_sides(None, window, cx);
    }
}

fn pick_sides(base: Option<PathBuf>, window: &mut Window, cx: &mut App) {
    pick(
        false,
        t!("merging.pick_left"),
        window,
        cx,
        move |left, window, cx| {
            pick(
                false,
                t!("merging.pick_right"),
                window,
                cx,
                move |right, _, cx| {
                    open_paths(base, left, right, cx);
                },
            );
        },
    );
}

/// The chosen file is on the right, as the newer one, and the file picked now on the left.
pub fn merge_file_with(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    let Some(path) = files.single().map(|file| file.path.clone()) else {
        return;
    };
    let repo = repo.clone();
    pick(
        false,
        t!("merging.pick_left"),
        window,
        cx,
        move |left, window, cx| {
            read_and_open(&repo, window, cx, move |repo, _| {
                let mut request = merge_paths(None, left, repo.root().join(&path), Goal::Choose);
                request.inputs.right = repo.merge_source(&path)?;
                Ok(request)
            });
        },
    );
}

/// Asks for a revision and puts its version of the file next to the one on disk.
pub fn merge_file_with_revision(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    let Some(file) = files.single().map(|file| file.path.clone()) else {
        return;
    };
    let repo = repo.clone();
    let spec = Prompt {
        title: t!("merging.revision_title"),
        note: Some(t!("merging.revision_note", name = file)),
        fields: vec![Field::new(t!("merging.revision")).value("HEAD")],
        toggles: vec![],
        submit: t!("merging.open"),
    };
    prompt(spec, window, cx, move |answers, window, cx| {
        let (path, revision) = (file.clone(), answers.text(0).trim().to_owned());
        read_and_open(&repo, window, cx, move |repo, cancel| {
            let id = repo.resolve(&revision)?;
            let source = ContentSource::Commit { id };
            let old = repo.raw_content(&source, &path, MAX_BYTES + 1, cancel)?;
            Ok(request(
                old.map(|old| old.data),
                repo.merge_source(&path)?,
                [revision, String::new()],
                &path,
            ))
        });
    });
}

fn request(old: Option<Vec<u8>>, new: Source, titles: [String; 2], path: &str) -> Request {
    let [left, right] = titles;
    let right = match (&new, right.is_empty()) {
        (Source::File(path), true) => path.display().to_string(),
        _ => right,
    };
    let titles = [format!("{path} ({left})"), right];
    Request {
        inputs: Inputs {
            left: old.map_or(Source::Nothing, |data| Source::Data(data.into())),
            right: new,
            base: None,
            labels: titles.clone(),
        },
        titles,
        name: path.to_owned(),
        goal: Goal::Choose,
        begun: None,
        encoding: None,
    }
}

/// Shows both sides of a change in a merge window. The file on disk is a side itself, so it can be saved to.
pub fn merge_change(
    repo: &Entity<RepoState>,
    source: DiffSource,
    path: String,
    old_path: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    read_and_open(repo, window, cx, move |repo, cancel| {
        let sides = repo.raw_sides(&source, &path, old_path.as_deref(), MAX_BYTES + 1, cancel)?;
        let (_, new) = repo.content_sides(&source)?;
        let new = match (new, sides.new) {
            (_, None) => Source::Nothing,
            (ContentSource::Worktree, Some(_)) => repo.merge_source(&path)?,
            (_, Some(new)) => Source::Data(new.data.into()),
        };
        let titles = [t!("app.preview.before"), t!("app.preview.after")];
        let titles = if matches!(new, Source::File(_)) {
            [titles[0].clone(), String::new()]
        } else {
            titles
        };
        Ok(request(sides.old.map(|old| old.data), new, titles, &path))
    });
}

fn read_and_open(
    repo: &Entity<RepoState>,
    window: &mut Window,
    cx: &mut App,
    read: impl FnOnce(&Repository, &Cancel) -> Result<Request> + Send + 'static,
) {
    let repo = repo.read(cx).repo.clone();
    let reading = cx.background_spawn(async move { read(&repo, &Cancel::new()) });
    window
        .spawn(cx, async move |cx| {
            let read = reading.await;
            let _ = cx.update(|window, cx| match read {
                Ok(request) => merge_window::open(request, None, cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}

// ---- As the tool of Git ----

/// Shows what would be written to the user's Git configuration, and writes it when that is confirmed.
pub fn set_up_merge_tool(window: &mut Window, cx: &mut App) {
    let program = std::env::current_exe()
        .ok()
        .and_then(|app| tool::program_beside(&app));
    let Some(program) = program else {
        windows::refuse(t!("merging.setup_no_program"), window, cx);
        return;
    };
    let reading = cx.background_spawn({
        let program = program.clone();
        async move { tool::settings(&program) }
    });
    window
        .spawn(cx, async move |cx| {
            let read = reading.await;
            let _ = cx.update(|window, cx| match read {
                Ok(settings) if settings.iter().all(Setting::is_set) => {
                    window.push_notification(Notification::success(t!("merging.setup_already")), cx);
                }
                Ok(settings) => confirm_setup(program, settings, window, cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}

/// The commands as they could be typed, each with what is set now.
fn setup_lines(settings: &[Setting]) -> Vec<(String, Option<String>)> {
    let missing = settings.iter().filter(|setting| !setting.is_set());
    missing
        .map(|setting| {
            let before = setting.before.as_ref();
            let before = before.map(|value| t!("merging.setup_before", value = value));
            (setting.command(), before)
        })
        .collect()
}

fn confirm_setup(program: PathBuf, settings: Vec<Setting>, window: &mut Window, cx: &mut App) {
    let lines = setup_lines(&settings);
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let (program, settings) = (program.clone(), settings.clone());
        let muted = cx.theme().muted_foreground;
        let commands = lines.iter().map(|(command, before)| {
            v_flex()
                .child(
                    div()
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(command.clone()),
                )
                .children(
                    before
                        .clone()
                        .map(|before| div().pl_3().text_color(muted).child(before)),
                )
        });
        alert
            .confirm()
            .width(rems(44.).to_pixels(window.rem_size()))
            .title(t!("merging.setup_title"))
            .child(
                v_flex().gap_3().text_sm().child(t!("merging.setup_note")).child(
                    v_flex()
                        .max_h(rems(18.))
                        .gap_2()
                        .text_xs()
                        .overflow_y_scrollbar()
                        .children(commands),
                ),
            )
            .ok_text(t!("merging.setup_write"))
            .cancel_text(t!("app.common.cancel"))
            .on_ok(move |_, window, cx| {
                write_setup(program.clone(), settings.clone(), window, cx);
                true
            })
    });
}

fn write_setup(program: PathBuf, settings: Vec<Setting>, window: &mut Window, cx: &mut App) {
    let writing = cx.background_spawn(async move { tool::write(&program, &settings) });
    window
        .spawn(cx, async move |cx| {
            let written = writing.await;
            let _ = cx.update(|window, cx| match written {
                Ok(()) => window.push_notification(Notification::success(t!("merging.setup_done")), cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
}
