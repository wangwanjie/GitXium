//! The `explain` command. It says what would go to the model and sends it only with `--yes`.

use std::{fmt::Write as _, io::Read as _};

use clap::Subcommand;
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    ai::{AiSettings, Assistant, Question, SystemKeyStore},
    annotate, config,
    model::DiffSource,
    runner::Cancel,
};
use serde_json::json;

use crate::{
    args::Cli,
    commands::{Outcome, Reply, reply},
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
