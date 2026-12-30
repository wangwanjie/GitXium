//! The `explain` command. It says what would go to the model and sends it only with `--yes`.

use std::{fmt::Write as _, io::Read as _};

use clap::Subcommand;
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    ai::{AiSettings, Assistant, Question, SystemKeyStore},
    annotate, config,
    model::{DiffOptions, DiffSource, LineKind},
    runner::Cancel,
};
use serde_json::json;

use crate::{
    args::Cli,
    commands::{Outcome, Reply, line_range, reply},
    execute::Failure,
    ops,
};

#[derive(Debug, Subcommand)]
pub enum ExplainCommand {
    /// Changes in plain words; all uncommitted ones by default.
    Changes {
        paths: Vec<String>,
        #[arg(long, conflicts_with = "commit")]
        staged: bool,
        #[arg(long, value_name = "REVISION")]
        commit: Option<String>,
    },
    /// An error message from standard input.
    Error,
    /// Both sides of a conflicted file.
    Conflict { path: String },
}

/// The provider chosen in the desktop app.
fn settings() -> Result<AiSettings> {
    let file = config::dir().join("settings.json");
    let data = match std::fs::read(file) {
        Ok(data) => data,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(AiSettings::default()),
        Err(error) => return Err(error.into()),
    };
    let value: serde_json::Value = serde_json::from_slice(&data)
        .map_err(|error| GitError::new(ErrorCode::Io, format!("the settings cannot be read: {error}")))?;
    serde_json::from_value(value.get("ai").cloned().unwrap_or(json!({})))
        .map_err(|error| GitError::new(ErrorCode::Io, format!("the AI settings cannot be read: {error}")))
}

pub fn run(cli: &Cli, repo: &Repository, command: &ExplainCommand) -> Outcome {
    if cli.plan.is_some() || cli.request_id.is_some() {
        return Err(GitError::invalid("--plan and --request-id are not available for this command").into());
    }
    let settings = settings()?;
    let assistant = Assistant::new(&settings, &SystemKeyStore);
    let question = match command {
        ExplainCommand::Changes {
            paths,
            staged,
            commit,
        } => {
            for path in paths {
                ops::check_path(path)?;
            }
            let source = match commit {
                Some(commit) => DiffSource::Commit {
                    id: repo.resolve(commit)?,
                },
                None if *staged => DiffSource::Staged,
                None => DiffSource::Worktree,
            };
            assistant.changes_question(repo, &source, paths)?
        }
        ExplainCommand::Error => {
            let mut text = String::new();
            std::io::stdin()
                .read_to_string(&mut text)
                .map_err(GitError::from)?;
            if text.trim().is_empty() {
                return Err(GitError::invalid("there is no error on standard input").into());
            }
            assistant.error_question(&GitError::from_output("", &text))?
        }
        ExplainCommand::Conflict { path } => {
            ops::check_path(path)?;
            assistant.conflict_question(&repo.conflict(path)?)?
        }
    };
    let provider = settings.provider;
    if cli.dry_run {
        return Ok(Reply {
            data: json!({ "dry_run": true, "provider": provider, "question": question }),
            text: format!("{}\n{}", summary(&question), question.text),
        });
    }
    if !cli.yes {
        return Err(Failure {
            error: GitError::new(
                ErrorCode::ConfirmationRequired,
                format!("this sends content to {provider:?}\n{}", summary(&question)),
            )
            .with_hint("See the exact text with --dry-run, then repeat the call with --yes."),
            preview: None,
            details: Box::new(
                json!({ "provider": provider, "sent": question.sent, "withheld": question.withheld }),
            ),
        });
    }
    let language = gitxium_i18n::current_language().code();
    let answer = assistant.ask(&question, language, &Cancel::new())?;
    let text = format!("{answer}\n");
    reply(
        &json!({ "explanation": answer, "sent": question.sent, "withheld": question.withheld }),
        text,
    )
}

fn summary(question: &Question) -> String {
    let mut text = format!("{} bytes", question.size());
    if question.truncated {
        text.push_str(", cut to the size limit");
    }
    text.push('\n');
    for (word, files) in [("sent", &question.sent), ("kept here", &question.withheld)] {
        for file in files {
            let _ = writeln!(text, "  {word}: {file}");
        }
    }
    text
}

/// Remarks the user made on diffs in this folder, as text for an agent.
pub fn annotations(repo: &Repository) -> Outcome {
    let all = repo.annotations()?;
    let text = if all.is_empty() {
        String::new()
    } else {
        annotate::as_text(&repo.name(), repo.status()?.branch.as_deref(), &all)
    };
    reply(&json!({ "annotations": all, "text": text }), text.clone())
}

#[derive(Debug, Subcommand)]
pub enum AnnotationCommand {
    /// Make a remark on changed lines of a file.
    Add {
        path: String,
        /// `start,end`, one-based and inclusive, in the version after the change.
        #[arg(short = 'L', long, value_name = "START,END")]
        lines: String,
        #[arg(short, long)]
        text: String,
        /// The staged change instead of the unstaged one.
        #[arg(long)]
        staged: bool,
        /// The numbers are those of the version before the change.
        #[arg(long)]
        old: bool,
    },
    /// Replace the text of a remark.
    Edit {
        id: u64,
        #[arg(short, long)]
        text: String,
    },
    /// Remove remarks. This cannot be undone.
    #[command(group = clap::ArgGroup::new("which").required(true))]
    Remove {
        #[arg(group = "which")]
        ids: Vec<u64>,
        #[arg(long, group = "which")]
        all: bool,
    },
}

/// The lines as the diff shows them, with their signs.
fn quoted_lines(
    repo: &Repository,
    path: &str,
    staged: bool,
    old: bool,
    range: (u32, u32),
) -> Result<Vec<String>> {
    let source = if staged {
        DiffSource::Staged
    } else {
        DiffSource::Unstaged
    };
    let diff = repo.file_diff(&source, path, DiffOptions::default())?;
    let lines = diff.hunks.iter().flat_map(|hunk| &hunk.lines);
    let code: Vec<String> = lines
        .filter(|line| {
            let number = if old { line.old_line } else { line.new_line };
            number.is_some_and(|number| (range.0..=range.1).contains(&number))
        })
        .map(|line| {
            let sign = match line.kind {
                LineKind::Context => ' ',
                LineKind::Added => '+',
                LineKind::Removed => '-',
            };
            format!("{sign}{}", line.text)
        })
        .collect();
    if code.is_empty() {
        return Err(GitError::new(
            ErrorCode::NotFound,
            format!("the change of {path} does not show these lines"),
        )
        .with_hint("Look at the numbers with `diff`; pass --staged or --old for the other versions."));
    }
    Ok(code)
}

pub fn change_annotations(cli: &Cli, repo: &Repository, command: &AnnotationCommand) -> Outcome {
    if cli.request_id.is_some() || cli.plan.is_some() {
        return Err(GitError::invalid("--request-id and --plan are not available for this command").into());
    }
    let known = |id: u64| -> Result<()> {
        if repo.annotations()?.iter().any(|known| known.id == id) {
            return Ok(());
        }
        Err(GitError::new(ErrorCode::NotFound, format!("no remark {id}")))
    };
    match command {
        AnnotationCommand::Add {
            path,
            lines,
            text,
            staged,
            old,
        } => {
            crate::ops::check_path(path)?;
            let (start, end) = line_range(lines)?;
            let remark = annotate::Remark {
                source: if *staged {
                    "staged changes"
                } else {
                    "unstaged changes"
                }
                .into(),
                path: path.clone(),
                old: *old,
                start,
                end,
                code: quoted_lines(repo, path, *staged, *old, (start, end))?,
                text: text.clone(),
                origin: None,
            };
            if cli.dry_run {
                return reply(
                    &json!({ "dry_run": true, "remark": remark }),
                    format!("would remark on {path}:{start}\n"),
                );
            }
            let added = repo.annotate(remark)?;
            let text = format!("added remark {}\n", added.id);
            reply(&json!({ "dry_run": false, "annotation": added }), text)
        }
        AnnotationCommand::Edit { id, text } => {
            known(*id)?;
            if !cli.dry_run {
                repo.edit_annotation(*id, text)?;
            }
            reply(
                &json!({ "dry_run": cli.dry_run, "id": id }),
                format!("remark {id}\n"),
            )
        }
        AnnotationCommand::Remove { ids, all } => {
            let ids: Vec<u64> = if *all {
                repo.annotations()?.iter().map(|known| known.id).collect()
            } else {
                ids.iter().try_for_each(|id| known(*id))?;
                ids.clone()
            };
            if !cli.dry_run {
                repo.remove_annotations(&ids)?;
            }
            let word = if cli.dry_run { "would remove" } else { "removed" };
            reply(
                &json!({ "dry_run": cli.dry_run, "removed": ids }),
                format!("{word} {} remark(s)\n", ids.len()),
            )
        }
    }
}
