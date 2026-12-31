//! Changes that stay on this computer, and files that leave the versions but stay on disk.

use std::fmt::Write as _;

use clap::Subcommand;
use gitxium_core::{
    GitError, Repository, Result, fingerprint::Watch, model::Risk, remote::Progress, runner::Cancel,
};
use serde_json::{Value, json};

use crate::{
    args::Cli,
    commands::{Outcome, change, reply},
    ops::{Bound, Preview, check_path},
    output::code_name_of,
    step::Step,
};

#[derive(Debug, Subcommand)]
pub enum LocalCommand {
    /// Files whose changes are kept on this computer only, and content that waits to come back.
    List,
    /// Keep the changes of these tracked files out of every commit.
    Keep {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Let these files take part again; their changes stay on disk.
    Track {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    /// Write content that waits to disk now, over what is there.
    PutBack {
        #[arg(required = true)]
        paths: Vec<String>,
    },
}

#[derive(Debug)]
pub enum LocalChange {
    Keep(Vec<String>),
    Track(Vec<String>),
    PutBack(Vec<String>),
    Untrack { paths: Vec<String>, rules: Rules },
}

/// Which rules go into `.gitignore` along with it.
#[derive(Debug, Clone)]
pub enum Rules {
    /// Those that keep the files from being offered as new ones.
    Needed,
    None,
}

impl LocalChange {
    fn paths(&self) -> &[String] {
        match self {
            Self::Keep(paths) | Self::Track(paths) | Self::PutBack(paths) | Self::Untrack { paths, .. } => {
                paths
            }
        }
    }
}

impl Step for LocalChange {
    fn action(&self) -> &'static str {
        match self {
            Self::Keep(_) => "local.keep",
            Self::Track(_) => "local.track",
            Self::PutBack(_) => "local.put_back",
            Self::Untrack { .. } => "untrack",
        }
    }

    fn target(&self) -> String {
        self.paths().join(", ")
    }

    fn risk(&self) -> Risk {
        Risk::Caution
    }

    fn watched(&self) -> Vec<Watch> {
        let mut watched = vec![Watch::Index(self.paths().to_vec())];
        if matches!(self, Self::Untrack { .. }) {
            watched.push(Watch::Index(vec![".gitignore".into()]));
            watched.push(Watch::Files(vec![".gitignore".into()]));
        } else {
            watched.push(Watch::Files(self.paths().to_vec()));
        }
        watched
    }

    fn validate(&self) -> Result<()> {
        if self.paths().is_empty() {
            return Err(GitError::invalid("name at least one file"));
        }
        self.paths().iter().try_for_each(|path| check_path(path))
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        let count = self.paths().len();
        match self {
            Self::Keep(paths) => {
                let status = repo.status()?;
                preview.files = status
                    .staged
                    .into_iter()
                    .chain(status.unstaged)
                    .filter(|file| paths.contains(&file.path))
                    .collect();
                preview.summary = format!("keep the changes of {count} file(s) on this computer only");
                preview.notes.push(
                    "They leave the list of changes and no commit takes them along. What is staged for them is unstaged."
                        .into(),
                );
            }
            Self::Track(_) => {
                preview.summary = format!("let {count} file(s) take part in commits again");
            }
            Self::PutBack(_) => {
                preview.summary = format!("write the waiting content of {count} file(s) to disk");
                preview
                    .notes
                    .push("A file the current version does not have becomes an ordinary new file.".into());
            }
            Self::Untrack { paths, rules } => {
                let found = repo.preview_untrack(paths)?;
                preview.summary = format!(
                    "take {} file(s) out of the next version; they stay on this computer",
                    found.count
                );
                preview.notes.push(
                    "Everybody else loses their copy when they pull the next version. Tell them before."
                        .into(),
                );
                if found.secrets {
                    preview.notes.push(
                        "Earlier versions keep the content. Passwords and keys in it have to be changed."
                            .into(),
                    );
                }
                if matches!(rules, Rules::None) && found.uncovered > 0 {
                    preview.notes.push(format!(
                        "No rule covers {} of them, so they will be offered as new files.",
                        found.uncovered
                    ));
                }
                preview.details = Some(json!({ "untrack": found }));
            }
        }
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        _: &Cancel,
        _: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match self {
            Self::Keep(paths) => repo.keep_local(paths)?,
            Self::Track(paths) => repo.track_again(paths)?,
            Self::PutBack(paths) => repo.put_back_local(paths)?,
            Self::Untrack { paths, rules } => {
                let rules = match rules {
                    Rules::Needed => repo.preview_untrack(paths)?.rules,
                    Rules::None => vec![],
                };
                let count = repo.stop_tracking(paths, &rules)?;
                return Ok(json!({ "untracked": count, "rules": rules }));
            }
        }
        Ok(json!({ "local_files": repo.local_files()? }))
    }

    fn next_step(&self) -> Option<&'static str> {
        matches!(self, Self::Untrack { .. })
            .then_some("Commit the staged deletions together with .gitignore.")
    }
}

pub fn list(repo: &Repository) -> Result<Value> {
    Ok(json!({ "local_files": repo.local_files()?, "should_not_be_tracked": repo.untrack_suggestions()? }))
}

pub fn local(cli: &Cli, repo: &Repository, command: Option<&LocalCommand>) -> Outcome {
    let step = match command {
        None | Some(LocalCommand::List) => {
            let files = repo.local_files()?;
            let mut text = String::new();
            for file in &files {
                let _ = writeln!(text, "{} {}", code_name_of(file.state), file.path);
            }
            if files.is_empty() {
                text.push_str("No changes are kept on this computer only\n");
            }
            return reply(&json!({ "local_files": files }), text);
        }
        Some(LocalCommand::Keep { paths }) => LocalChange::Keep(paths.clone()),
        Some(LocalCommand::Track { paths }) => LocalChange::Track(paths.clone()),
        Some(LocalCommand::PutBack { paths }) => LocalChange::PutBack(paths.clone()),
    };
    change(cli, repo, step.action(), || Ok(step.into()))
}

/// Without paths it lists what is tracked although it should not be.
pub fn untrack(cli: &Cli, repo: &Repository, paths: &[String], keep_rules: bool) -> Outcome {
    if paths.is_empty() {
        let groups = repo.untrack_suggestions()?;
        let mut text = String::new();
        for group in &groups {
            let _ = writeln!(
                text,
                "{} {} ({} file(s))",
                code_name_of(group.reason),
                group.path,
                group.files
            );
        }
        if groups.is_empty() {
            text.push_str("Nothing that should not be tracked was found\n");
        }
        return reply(&json!({ "should_not_be_tracked": groups }), text);
    }
    let rules = if keep_rules { Rules::None } else { Rules::Needed };
    change(cli, repo, "untrack", || {
        Ok(LocalChange::Untrack {
            paths: paths.to_vec(),
            rules,
        }
        .into())
    })
}
