//! Commands that put mistakes in local commits right.

use std::fmt::Write as _;

use clap::Subcommand;
use gitxium_core::Repository;
use serde_json::json;

use crate::{
    args::Cli,
    commands::{Outcome, Reply, change},
    fix_steps as steps,
};

#[derive(Debug, Subcommand)]
pub enum FixCommand {
    /// Move the latest commits of the current branch to another branch; the current one goes back to before them.
    MoveCommits {
        /// A local branch, or with --create a new one.
        branch: String,
        /// The oldest commit to move; later ones go along. All that were not pushed yet by default.
        commits: Vec<String>,
        /// Create the branch. It gets the very same commits.
        #[arg(short, long)]
        create: bool,
        /// Go on working there, with uncommitted changes.
        #[arg(short, long)]
        switch: bool,
    },
    /// Correct who made commits that were not pushed yet. Dates, messages, files and merges stay.
    FixAuthor {
        /// Only these commits; all that were not pushed yet by default.
        commits: Vec<String>,
        /// The name in use now by default.
        #[arg(long)]
        name: Option<String>,
        /// The address in use now by default.
        #[arg(long)]
        email: Option<String>,
        /// Only commits that carry this address now; repeatable.
        #[arg(long, value_name = "EMAIL")]
        from: Vec<String>,
    },
    /// Take a file or folder out of every commit that was not pushed yet, or list what such commits contain.
    TakeOut {
        #[arg(required_unless_present = "list")]
        path: Option<String>,
        /// Delete it on disk as well.
        #[arg(long)]
        delete: bool,
        /// Add a rule to .gitignore, so that it is not committed again.
        #[arg(long)]
        ignore: bool,
        /// List files in commits that were not pushed yet, suspicious and large ones first.
        #[arg(long, conflicts_with_all = ["path", "delete", "ignore"])]
        list: bool,
    },
}

pub fn run(cli: &Cli, repo: &Repository, command: &FixCommand) -> Outcome {
    match command {
        FixCommand::MoveCommits {
            branch,
            commits,
            create,
            switch,
        } => change(cli, repo, "commit.move", || {
            steps::move_commits(repo, commits.clone(), branch.clone(), *create, *switch)
        }),
        FixCommand::FixAuthor {
            commits,
            name,
            email,
            from,
        } => change(cli, repo, "commit.author", || {
            steps::correct_author(repo, commits.clone(), from.clone(), name.clone(), email.clone())
        }),
        FixCommand::TakeOut {
            path: Some(path),
            delete,
            ignore,
            ..
        } => change(cli, repo, "commit.remove_file", || {
            steps::remove_file(repo, path.clone(), *delete, *ignore)
        }),
        FixCommand::TakeOut { .. } => {
            let files = steps::unpushed_files(repo)?;
            let mut text = String::new();
            for file in &files {
                let _ = writeln!(
                    text,
                    "{:>12}  {}{}",
                    file["size"].as_u64().unwrap_or(0),
                    file["path"].as_str().unwrap_or_default(),
                    file["note"]
                        .as_str()
                        .map_or_else(String::new, |note| format!("  ({note})"))
                );
            }
            Ok(Reply {
                data: json!({ "files": files }),
                text,
            })
        }
    }
}
