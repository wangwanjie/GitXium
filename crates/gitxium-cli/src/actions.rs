//! Actions a repository shares in `.gitxium/actions.json`. Agents may look at them; only a person at the command line
//! or in the app runs them, after agreeing to exactly the state that was shown.

use std::fmt::Write as _;

use clap::Subcommand;
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    custom::{ACTION, Action, Place, SHARED_FILE, Subject},
    fingerprint::Watch,
    model::Risk,
    remote::Progress,
    runner::Cancel,
};
use serde_json::{Value, json};

use crate::{
    args::Cli,
    commands::{Outcome, change, reply},
    ops::{Bound, Operation, Preview, check_path},
    step::{Moves, Step},
};

#[derive(Debug, Subcommand)]
pub enum ActionCommand {
    /// Actions the repository shares, and the fingerprint that stands for their current state.
    List,
    /// Run one of them. It is a program somebody else wrote: look at it with --dry-run, then agree with --yes and the
    /// fingerprint.
    Run {
        id: String,
        /// `fingerprint` of the listing or the preview; refused when anything changed since.
        #[arg(long, value_name = "FINGERPRINT")]
        fingerprint: Option<String>,
        /// What it runs on, as far as the action needs it.
        #[arg(long, value_name = "REVISION")]
        commit: Option<String>,
        #[arg(long, value_name = "NAME")]
        branch: Option<String>,
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<String>,
    },
}

pub fn list(repo: &Repository) -> Result<Value> {
    Ok(match repo.shared_actions()? {
        Some(shared) => json!({
            "file": SHARED_FILE,
            "actions": shared.actions,
            "fingerprint": shared.fingerprint,
            "files": shared.files,
        }),
        None => json!({ "file": SHARED_FILE, "actions": [], "fingerprint": null, "files": [] }),
    })
}

#[derive(Debug)]
struct RunShared {
    action: Action,
    /// The command as it will be run.
    arguments: Vec<String>,
    subject: Subject,
    fingerprint: String,
}

fn build(
    repo: &Repository,
    id: &str,
    agreed: Option<&str>,
    mut subject: Subject,
    preview: bool,
) -> Result<Operation> {
    let unknown = || GitError::new(ErrorCode::NotFound, format!("no shared action {id:?}"));
    let shared = repo.shared_actions()?.ok_or_else(unknown)?;
    let action = shared
        .actions
        .iter()
        .find(|action| action.id == id)
        .ok_or_else(unknown)?;
    match agreed {
        Some(agreed) if agreed != shared.fingerprint => return Err(GitError::stale(SHARED_FILE)),
        None if !preview => {
            return Err(GitError::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "{} runs {}, which came with the repository",
                    action.name, action.program
                ),
            )
            .with_hint("Look at it with --dry-run, then repeat with --yes and --fingerprint."));
        }
        _ => {}
    }
    if let Some(commit) = &subject.commit {
        subject.commit = Some(repo.resolve(commit)?);
    }
    if let Some(branch) = &subject.branch {
        let tip = repo.resolve(&format!("refs/heads/{branch}"))?;
        subject.commit.get_or_insert(tip);
    }
    subject.files.iter().try_for_each(|file| check_path(file))?;
    let missing = match action.place {
        Place::Commit if subject.commit.is_none() => Some("--commit"),
        Place::Branch if subject.branch.is_none() => Some("--branch"),
        Place::File if subject.files.is_empty() => Some("--file"),
        _ => None,
    };
    if let Some(missing) = missing {
        return Err(GitError::invalid(format!("this action needs {missing}")));
    }
    Ok(RunShared {
        action: action.clone(),
        arguments: action.arguments(repo, &subject)?,
        subject,
        fingerprint: shared.fingerprint,
    }
    .into())
}

impl Step for RunShared {
    fn action(&self) -> &'static str {
        ACTION
    }

    fn target(&self) -> String {
        self.action.name.clone()
    }

    /// Nobody can tell what a program does.
    fn risk(&self) -> Risk {
        Risk::Danger
    }

    fn writes_remote(&self) -> bool {
        true
    }

    fn moves(&self) -> Moves {
        Moves::current()
    }

    fn watched(&self) -> Vec<Watch> {
        vec![Watch::Head]
    }

    fn preview(&self, _: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        preview.summary = format!("run {} {}", self.action.program, self.arguments.join(" "));
        preview.notes.push(if self.action.changes {
            "What it does to this repository can be undone; anything else cannot.".into()
        } else {
            "It is said to change nothing, so no snapshot is taken.".into()
        });
        preview.notes.push(format!(
            "To agree to exactly this, pass --fingerprint {}",
            self.fingerprint
        ));
        preview.details = Some(json!({
            "definition": self.action,
            "arguments": self.arguments,
            "fingerprint": self.fingerprint,
        }));
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        cancel: &Cancel,
        _: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        let report = repo.run_shared(&self.action.id, &self.fingerprint, &self.subject, cancel)?;
        Ok(json!({ "report": report }))
    }
}

pub fn run(cli: &Cli, repo: &Repository, command: Option<&ActionCommand>) -> Outcome {
    let Some(ActionCommand::Run {
        id,
        fingerprint,
        commit,
        branch,
        files,
    }) = command
    else {
        let data = list(repo)?;
        let mut text = String::new();
        for action in data["actions"].as_array().into_iter().flatten() {
            let field = |name: &str| action[name].as_str().unwrap_or_default();
            let _ = writeln!(text, "{}  {}  ({})", field("id"), field("name"), field("program"));
        }
        if let Some(fingerprint) = data["fingerprint"].as_str() {
            let _ = writeln!(text, "fingerprint: {fingerprint}");
        }
        return reply(&data, text);
    };
    let subject = Subject {
        commit: commit.clone(),
        branch: branch.clone(),
        files: files.clone(),
    };
    let mut done = change(cli, repo, ACTION, || {
        build(repo, id, fingerprint.as_deref(), subject, cli.dry_run)
    })?;
    if let Some(output) = done.data["report"]["output"]
        .as_str()
        .filter(|text| !text.is_empty())
    {
        let _ = writeln!(done.text, "{output}");
    }
    Ok(done)
}
