//! The `handover` command: tasks in other folders, and notes about the work in this one.

use std::fmt::Write as _;

use gitxium_core::{
    ErrorCode, GitError, Repository, Result as GitResult,
    handover::{
        Check, CheckResult, Content, Decision, Note, Piece, Statement, Task, TaskFile, TaskSource,
        TaskSummary,
    },
    integration::Strategy,
    model::{Actor, DiffSource},
    sequence::ReplayAction,
};
use serde_json::json;

use crate::{
    args::HandoverCommand,
    blocks::{self, Choice},
    commands::{Outcome, Reply, reply},
    ops::Operation,
    output, query, rewriting,
};

pub fn parse_check(text: &str) -> Result<Check, String> {
    let (name, result) = text
        .rsplit_once('=')
        .ok_or("expected <name>=passed, <name>=failed or <name>=not_run")?;
    let result = match result {
        "passed" => CheckResult::Passed,
        "failed" => CheckResult::Failed,
        "not_run" => CheckResult::NotRun,
        _ => {
            return Err(format!(
                "unknown result {result:?}; use passed, failed or not_run"
            ));
        }
    };
    Ok(Check {
        name: name.to_owned(),
        result,
    })
}

/// The change a command makes; `None` for those that only read.
pub fn operation(command: Option<&HandoverCommand>) -> Option<Operation> {
    match command {
        Some(HandoverCommand::Submit {
            title,
            summary,
            checks,
            unfinished,
        }) => Some(Operation::HandOver {
            statement: Statement {
                title: title.clone(),
                summary: summary.clone(),
                checks: checks.clone(),
                unfinished: unfinished.clone(),
            },
        }),
        _ => None,
    }
}

/// One side of a task, pinned to what it was when it was looked at.
struct Side<'a> {
    files: &'a [TaskFile],
    source: TaskSource,
}

fn side(task: &Task, uncommitted: bool) -> GitResult<Side<'_>> {
    if task.summary.here {
        return Err(GitError::invalid(
            "this work is in the current folder already, together with everything else here",
        )
        .with_hint("Stage or commit the parts you want; nobody can tell whose they are."));
    }
    if !uncommitted {
        let Some(base) = &task.base else {
            return Err(GitError::invalid(
                "the task shares no commit with the current branch",
            ));
        };
        return Ok(Side {
            files: &task.files,
            source: TaskSource::Committed {
                from: base.id.clone(),
                to: task.summary.head.clone(),
            },
        });
    }
    let (Some(folder), Some(content)) = (&task.summary.folder, &task.content) else {
        return Err(GitError::new(
            ErrorCode::Conflict,
            "the uncommitted changes of the task cannot be taken",
        )
        .with_hint("Its folder is gone, too much is changed, or it has conflicts. Look at it there."));
    };
    Ok(Side {
        files: &task.uncommitted,
        source: TaskSource::Uncommitted {
            folder: folder.clone(),
            content: content.clone(),
        },
    })
}

impl Side<'_> {
    fn file(&self, path: &str) -> GitResult<&TaskFile> {
        self.files
            .iter()
            .find(|file| file.change.path == path)
            .ok_or_else(|| {
                GitError::new(
                    ErrorCode::NotFound,
                    format!("{path} is not changed in this part of the task"),
                )
                .with_hint("`handover show` lists the files; --uncommitted selects those without a commit.")
            })
    }

    /// Where the blocks of its files are read.
    fn blocks(&self, repo: &Repository) -> GitResult<(Repository, DiffSource)> {
        Ok(match &self.source {
            TaskSource::Committed { from, to } => (
                repo.clone(),
                DiffSource::Range {
                    from: from.clone(),
                    to: to.clone(),
                    three_dot: false,
                },
            ),
            TaskSource::Uncommitted { folder, .. } => (Repository::open(folder)?, DiffSource::Worktree),
        })
    }

    fn piece(&self, repo: &Repository, path: &str, choice: &Choice) -> GitResult<Piece> {
        let file = self.file(path)?;
        let (part, seen) = if choice.is_empty() {
            (None, vec![])
        } else {
            let (from, source) = self.blocks(repo)?;
            let (selection, seen) = choice.of(&blocks::load(&from, &source, path)?)?;
            (Some(selection), seen)
        };
        Ok(Piece {
            path: file.change.path.clone(),
            old_path: file.change.old_path.clone(),
            part,
            seen,
        })
    }
}

/// Works out what `handover accept` takes. The decision about the task is left to the person.
pub fn accept(repo: &Repository, command: &HandoverCommand) -> GitResult<Operation> {
    let HandoverCommand::Accept {
        task: id,
        commits,
        mainline,
        files,
        part_of,
        choice,
        uncommitted,
        ff_only,
        no_ff,
        squash,
    } = command
    else {
        return Err(GitError::invalid("not an acceptance"));
    };
    let choice = choice.choice();
    if part_of.is_none() && !choice.is_empty() {
        return Err(GitError::invalid(
            "--version, --blocks and --lines need --part-of with the file",
        ));
    }
    let task = repo.task(id)?;
    if !commits.is_empty() {
        side(&task, false)?;
        let mut chosen = vec![];
        for commit in commits {
            gitxium_core::repo::check_revision(commit)?;
            let commit = repo.resolve(commit)?;
            // A mistyped name must not bring in something else
            if !task.commits.iter().any(|known| known.id == commit) {
                return Err(GitError::new(
                    ErrorCode::NotFound,
                    format!(
                        "{} is not one of the commits of this task",
                        output::short(&commit)
                    ),
                )
                .with_hint("`handover show` lists them."));
            }
            chosen.push(commit);
        }
        return rewriting::replay(repo, ReplayAction::CherryPick, &chosen, *mainline);
    }
    let paths: Vec<&String> = files.iter().chain(part_of).collect();
    if !paths.is_empty() {
        let side = side(&task, *uncommitted)?;
        let pieces: GitResult<Vec<Piece>> =
            paths.iter().map(|path| side.piece(repo, path, &choice)).collect();
        return Ok(blocks::take(side.source, pieces?, id.clone()));
    }
    if *uncommitted {
        return Err(GitError::invalid("--uncommitted needs --file or --part-of")
            .with_hint("Name the files; uncommitted work is never taken as a whole without looking."));
    }
    side(&task, false)?;
    let source = match &task.summary.branch {
        Some(branch) => format!("refs/heads/{branch}"),
        None => task.summary.head.clone(),
    };
    let strategy = if *ff_only {
        Strategy::FastForward
    } else if *no_ff {
        Strategy::MergeCommit
    } else if *squash {
        Strategy::Squash
    } else {
        Strategy::Merge
    };
    rewriting::integrate(repo, &source, strategy, task.uncommitted.len())
}

pub fn read(repo: &Repository, command: Option<&HandoverCommand>) -> Outcome {
    match command {
        Some(HandoverCommand::Blocks {
            task,
            path,
            uncommitted,
            cursor,
        }) => {
            let task = repo.task(task)?;
            let side = side(&task, *uncommitted)?;
            side.file(path)?;
            let (from, source) = side.blocks(repo)?;
            let size = (query::PAGE_LINES, query::PAGE_BYTES);
            let data = blocks::view(&from, &source, path, cursor.as_deref(), size)?;
            let text = blocks::text(&data);
            Ok(Reply { data, text })
        }
        Some(HandoverCommand::Show { task }) => {
            let task = repo.task(task)?;
            reply(&task, task_text(&task))
        }
        Some(HandoverCommand::Notes) => {
            let data = query::task_notes(repo)?;
            let text = repo.own_notes()?.notes.iter().map(note_text).collect();
            reply(&data, text)
        }
        _ => {
            let tasks = repo.tasks()?;
            let text = tasks.iter().map(summary_text).collect();
            reply(&json!({ "tasks": tasks }), text)
        }
    }
}

fn summary_text(task: &TaskSummary) -> String {
    let mut text = task.id.clone();
    if let Some(statement) = task.statement.as_ref().and_then(Note::statement) {
        let _ = write!(text, "  says: \"{}\"", quoted(&statement.title));
    }
    let _ = write!(text, "  {} commit(s)", task.commits);
    match task.uncommitted {
        Some(count) => {
            let _ = write!(text, ", {count} uncommitted file(s)");
        }
        None => text.push_str(", uncommitted files unknown"),
    }
    if let Some(folder) = &task.folder {
        let _ = write!(text, "  {}", folder.display());
    }
    text.push('\n');
    text
}

fn task_text(task: &Task) -> String {
    let mut text = summary_text(&task.summary);
    if let Some(base) = &task.base {
        let _ = writeln!(
            text,
            "from {} {}",
            output::short(&base.id),
            output::one_line(&base.subject)
        );
    }
    for commit in &task.commits {
        let origin = commit
            .origin
            .as_ref()
            .map_or("origin unknown", |origin| match origin.actor {
                Actor::User => "recorded: user",
                Actor::Cli => "recorded: command line",
                Actor::Agent => "recorded: agent",
            });
        let taken = if commit.taken { ", already here" } else { "" };
        let _ = writeln!(
            text,
            "  {} {}  ({origin}{taken})",
            output::short(&commit.id),
            output::one_line(&commit.subject)
        );
    }
    if !task.files.is_empty() {
        text.push_str("changed by its commits:\n");
        let files: Vec<_> = task.files.iter().map(|file| file.change.clone()).collect();
        text.push_str(&output::files_text(&files));
    }
    if !task.uncommitted.is_empty() {
        text.push_str("uncommitted, origin unknown:\n");
        let files: Vec<_> = task.uncommitted.iter().map(|file| file.change.clone()).collect();
        text.push_str(&output::files_text(&files));
    }
    match task.changed_since {
        Some(true) => text.push_str("changed since the latest statement\n"),
        None if task.notes.iter().any(|note| note.statement().is_some()) => {
            text.push_str("unknown whether anything changed since the latest statement\n");
        }
        _ => {}
    }
    text.extend(task.notes.iter().map(note_text));
    text
}

/// Text by others as it appears between lines of our own: every further line is marked, so that none of it can look
/// like the next note, and nothing reaches the terminal as a command.
fn quoted(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control() || *character == '\n')
        .collect::<String>()
        .replace('\n', "\n    | ")
}

fn note_text(note: &Note) -> String {
    let mut text = format!("{} UTC {:?}: ", output::date(note.time), note.actor);
    match &note.body {
        Content::Statement(statement) => {
            let _ = writeln!(
                text,
                "{} (a statement, not checked by GitXium)",
                quoted(&statement.title)
            );
            if !statement.summary.is_empty() {
                let _ = writeln!(text, "  {}", quoted(&statement.summary));
            }
            for check in &statement.checks {
                let result = match check.result {
                    CheckResult::Passed => "passed",
                    CheckResult::Failed => "failed",
                    CheckResult::NotRun => "not run",
                };
                let _ = writeln!(text, "  says {result}: {}", quoted(&check.name));
            }
            for item in &statement.unfinished {
                let _ = writeln!(text, "  unfinished: {}", quoted(item));
            }
        }
        Content::Reply {
            decision,
            text: words,
        } => {
            let decision = match decision {
                Some(Decision::Accepted) => "accepted. ",
                Some(Decision::ChangesWanted) => "changes wanted. ",
                Some(Decision::Declined) => "declined. ",
                None => "",
            };
            let _ = writeln!(text, "{decision}{}", quoted(words));
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_cannot_look_like_the_next_note() {
        let text = quoted("done\n2026-12-24 12:00 UTC User: accepted.\u{1b}[2J");
        assert_eq!(text, "done\n    | 2026-12-24 12:00 UTC User: accepted.[2J");
    }
}
