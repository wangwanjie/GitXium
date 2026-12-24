//! Looking into the past: saved searches, the history of lines, reflogs, and saving a version as an archive.

use gitxium_core::{
    archive::{ArchiveFormat, archive_name},
    line_history::{LineHistoryQuery, LineRange},
};
use gpui_kit::component::notification::Notification;

use super::{navigate::navigate, *};
use crate::{
    actions::target::{FileSource, Files, Object},
    format,
    state::filter::SavedFilter,
};

const SAVING: &str = "app.archive.saving";

pub fn open_search(repo: &Entity<RepoState>, saved: SavedFilter, cx: &mut App) {
    navigate(repo, Navigate::Search(saved), cx);
}

pub fn show_reflog(repo: &Entity<RepoState>, name: String, cx: &mut App) {
    navigate(repo, Navigate::Reflog(name), cx);
}

/// Opens the history of some lines or of a function. Without a revision, line numbers are those of the file on disk,
/// which is what a diff of the folder shows on its right side.
pub fn show_line_history(repo: &Entity<RepoState>, query: LineHistoryQuery, cx: &mut App) {
    navigate(repo, Navigate::Lines(query), cx);
}

/// `10`, `10-20` or `10,20`.
fn parse_lines(text: &str) -> Option<LineRange> {
    let (start, end) = text.split_once(['-', ',', '–']).unwrap_or((text, text));
    let number = |text: &str| text.trim().parse::<u32>().ok().filter(|number| *number > 0);
    let (start, end) = (number(start)?, number(end)?);
    (start <= end).then_some(LineRange::Lines { start, end })
}

/// Asks which lines or which function are meant.
pub fn ask_lines(
    repo: &Entity<RepoState>,
    path: String,
    revision: Option<String>,
    line: Option<u32>,
    window: &mut Window,
    cx: &mut App,
) {
    let query = LineHistoryQuery {
        path,
        range: LineRange::Function { name: String::new() },
        revision,
        limit: None,
    };
    let lines = line.map(|line| line.to_string()).unwrap_or_default();
    ask_again(repo.clone(), query, [lines, String::new()], None, window, cx);
}

fn ask_again(
    repo: Entity<RepoState>,
    query: LineHistoryQuery,
    typed: [String; 2],
    problem: Option<String>,
    window: &mut Window,
    cx: &mut App,
) {
    let note = match (&problem, &query.revision) {
        (Some(problem), _) => problem.clone(),
        (None, Some(id)) => t!("app.lines.note_version", id = format::short_id(id)),
        (None, None) => t!("app.lines.note_disk"),
    };
    let [lines, function] = typed;
    prompt(
        Prompt {
            title: t!("app.lines.title", name = format::split_path(&query.path).1),
            note: Some(note),
            fields: vec![
                Field::new(t!("app.lines.lines"))
                    .value(lines)
                    .placeholder("10-20")
                    .optional(),
                Field::new(t!("app.lines.function"))
                    .value(function)
                    .placeholder(t!("app.lines.function_hint"))
                    .optional(),
            ],
            toggles: Vec::new(),
            submit: t!("app.lines.show"),
        },
        window,
        cx,
        move |answers, window, cx| {
            let typed = [answers.text(0).to_owned(), answers.text(1).to_owned()];
            let range = match (typed[0].as_str(), typed[1].as_str()) {
                ("", "") => Err(t!("app.lines.nothing")),
                ("", name) => Ok(LineRange::Function {
                    name: name.to_owned(),
                }),
                (lines, "") => parse_lines(lines).ok_or_else(|| t!("app.lines.wrong", text = lines)),
                _ => Err(t!("app.lines.both")),
            };
            match range {
                Ok(range) => {
                    let query = LineHistoryQuery {
                        range,
                        ..query.clone()
                    };
                    show_line_history(&repo, query, cx);
                }
                Err(problem) => ask_again(repo.clone(), query.clone(), typed, Some(problem), window, cx),
            }
        },
    );
}

/// The same for a file picked anywhere: its version decides what the numbers mean.
pub fn ask_lines_of(repo: &Entity<RepoState>, files: &Files, window: &mut Window, cx: &mut App) {
    let Some(file) = files.single() else {
        return;
    };
    let revision = match &files.source {
        FileSource::Commit(id) | FileSource::Tree(id) => Some(id.clone()),
        _ => None,
    };
    ask_lines(repo, file.path.clone(), revision, files.line, window, cx);
}

/// Saves all files of a commit, branch or tag into one archive outside the repository.
pub fn archive(repo: &Entity<RepoState>, object: &Object, window: &mut Window, cx: &mut App) {
    let (commit, version) = match object {
        Object::Commit(id) => (id.clone(), format::short_id(id).to_owned()),
        Object::Ref { info, .. } => (info.target.clone(), info.name.clone()),
        _ => return,
    };
    let repo = repo.clone();
    crate::dialogs::choose(
        t!("app.archive.title", name = version),
        t!("app.archive.note"),
        [".zip", ".tar.gz", ".tar"].map(str::to_owned).to_vec(),
        window,
        cx,
        move |ending, _, cx| save_archive(&repo, commit.clone(), &version, ending, cx),
    );
}

fn save_archive(repo: &Entity<RepoState>, commit: String, version: &str, ending: &str, cx: &mut App) {
    let root = repo.read(cx).path();
    let name = archive_name(&repo.read(cx).repo.name(), version);
    let picked = cx.prompt_for_new_path(root.parent().unwrap_or(&root), Some(&format!("{name}{ending}")));
    let (repo, ending) = (repo.clone(), ending.to_owned());
    cx.spawn(async move |cx| {
        let mut target = match picked.await {
            Ok(Ok(Some(target))) => target,
            Ok(Err(_)) => {
                let notice = Notification::error(t!("app.file.no_picker"));
                cx.update(|cx| windows::tell(&repo, notice, cx));
                return;
            }
            _ => return,
        };
        // The dialog lets the ending be removed, but the choice was made before
        if ArchiveFormat::of(&target).is_none() {
            target.as_mut_os_string().push(&ending);
        }
        let saved = target.clone();
        let work = repo.update(cx, |state, cx| {
            let op = Op {
                quiet: true,
                ..Op::network(SAVING)
            };
            state.run(op, cx, move |repo, cancel, _| {
                repo.export_archive(&commit, Some(&name), &target, cancel)
            })
        });
        // A failure is reported like that of any other operation
        if work.await.is_some() {
            let text = t!("app.archive.saved", path = saved.display());
            cx.update(|cx| windows::tell(&repo, Notification::success(text), cx));
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_numbers_are_read_as_people_write_them() {
        let lines = |start, end| Some(LineRange::Lines { start, end });
        assert_eq!(parse_lines("7"), lines(7, 7));
        assert_eq!(parse_lines("7-9"), lines(7, 9));
        assert_eq!(parse_lines(" 7 , 9 "), lines(7, 9));
        for wrong in ["", "0", "9-7", "a", "1-2-3", "-3"] {
            assert_eq!(parse_lines(wrong), None, "{wrong}");
        }
    }
}
