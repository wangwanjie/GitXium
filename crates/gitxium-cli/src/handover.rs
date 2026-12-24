//! The `handover` command: tasks in other folders, and notes about the work in this one.

use std::fmt::Write as _;

use gitxium_core::{
    Repository,
    handover::{Check, CheckResult, Content, Decision, Note, Statement, Task, TaskSummary},
    model::Actor,
};
use serde_json::json;

use crate::{
    args::HandoverCommand,
    commands::{Outcome, reply},
    ops::Operation,
    output, query,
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

pub fn read(repo: &Repository, command: Option<&HandoverCommand>) -> Outcome {
    match command {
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
