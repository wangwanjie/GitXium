//! Commands for remotes, tags, going back, dividing commits, patches and the chores around them.

use std::{
    fmt::Write as _,
    io::Read as _,
    path::{Path, PathBuf},
};

use clap::{Args, Subcommand};
use gitxium_core::{
    GitError, Repository, Result,
    commit::ResetMode,
    ignore::IgnoreKind,
    model::DiffOptions,
    patch::{ApplyOptions, PatchSource},
    runner::Cancel,
    stash::StashOptions,
};
use serde_json::json;

use crate::{
    args::{Choose, Cli},
    branch_sync,
    commands::{Outcome, Reply, change, change_with, directory, paged, patch_text, read_input, reply},
    history_steps::{self as steps, Chore, PartParams, StashStep},
    ops, output, patches, query, refs_steps,
};

#[derive(Debug, Subcommand)]
pub enum RefsCommand {
    /// List, add, change or remove remotes.
    Remote {
        #[command(subcommand)]
        command: Option<RemoteCommand>,
    },
    /// Delete tags here, or with --remote on a remote; the latter needs --yes.
    TagDelete {
        #[arg(required = true)]
        names: Vec<String>,
        /// Delete them on this remote, and leave the ones here alone.
        #[arg(long, value_name = "REMOTE")]
        remote: Option<String>,
        /// Even when commits are in no other branch or tag; needs --yes then.
        #[arg(short, long, conflicts_with = "remote")]
        force: bool,
    },
    /// Move the current branch to a commit. Uncommitted and later changes stay in the files by default.
    Reset {
        revision: String,
        /// Keep the changes staged.
        #[arg(long, group = "mode")]
        soft: bool,
        /// Drop the changes from the files as well (restorable with undo).
        #[arg(long, group = "mode")]
        hard: bool,
        /// Keep the changes unstaged; the default.
        #[arg(long, group = "mode")]
        mixed: bool,
    },
    /// Make all files match a version without changing the history; the difference is staged.
    RestoreVersion { revision: String },
    /// List what a commit can be divided into, or replace it by several commits.
    Split {
        commit: String,
        /// List the numbered blocks of this file instead.
        #[arg(long, value_name = "PATH", conflicts_with_all = ["parts", "message"])]
        path: Option<String>,
        /// With --path: continue after a previous page.
        #[arg(long, requires = "path")]
        cursor: Option<String>,
        /// JSON list of `{"message": TEXT, "files": [{"path", "blocks": [0], "lines": [[0, 3]]}]}`, oldest first;
        /// `-` reads standard input. What no part takes becomes the last commit.
        #[arg(long, value_name = "FILE")]
        parts: Option<PathBuf>,
        /// Message of the last commit; the old one by default.
        #[arg(short, long, requires = "parts")]
        message: Option<String>,
    },
    /// Make what is staged a part of an earlier commit.
    AmendInto {
        commit: String,
        /// Go on even though the secret check reported findings.
        #[arg(long)]
        allow_secrets: bool,
    },
    /// Add a rule to .gitignore for a new file, its folder or its ending; or list what is ignored.
    Ignore {
        #[arg(required_unless_present = "list")]
        path: Option<String>,
        /// Everything in the folder of the file.
        #[arg(long, group = "kind")]
        folder: bool,
        /// Every file with the same ending.
        #[arg(long, group = "kind")]
        ending: bool,
        /// Show ignored files with the rule that hides them.
        #[arg(long, conflicts_with_all = ["path", "kind"])]
        list: bool,
        #[arg(short = 'n', long, default_value_t = 200, requires = "list")]
        limit: usize,
    },
    /// Exchange changes as patch files.
    Patch {
        #[command(subcommand)]
        command: PatchCommand,
    },
    /// Save one file of a version outside the repository.
    ExportFile {
        path: String,
        output: PathBuf,
        #[arg(long, value_name = "REVISION", default_value = "HEAD")]
        from: String,
        /// Replace a file that exists.
        #[arg(long)]
        replace: bool,
    },
    /// Show or set who commits are recorded as.
    Identity {
        #[command(subcommand)]
        command: Option<IdentityCommand>,
    },
    /// List commits that may be lost, or give one of them a branch.
    Rescue {
        #[command(subcommand)]
        command: Option<RescueCommand>,
    },
    /// Show how much the snapshots for undo take up, or remove old ones.
    Snapshots {
        #[command(subcommand)]
        command: Option<SnapshotCommand>,
    },
}

#[derive(Debug, Subcommand)]
pub enum RemoteCommand {
    List,
    Add {
        name: String,
        url: String,
    },
    /// Change the address.
    SetUrl {
        name: String,
        url: String,
    },
    /// Forget a remote with its remote-tracking branches; the server is not touched.
    Remove {
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum PatchCommand {
    /// Write changes to a patch file outside the repository; unstaged ones by default.
    Export {
        /// The file to write; `-` prints it.
        output: PathBuf,
        /// Export this commit; repeatable.
        #[arg(long = "commit", value_name = "REVISION", conflicts_with_all = ["staged", "path"])]
        commits: Vec<String>,
        /// What is staged.
        #[arg(long)]
        staged: bool,
        /// Limit to this file or folder; repeatable.
        #[arg(long)]
        path: Vec<String>,
        /// `output` is a folder that gets one file per commit.
        #[arg(long, requires = "commits", conflicts_with = "replace")]
        series: bool,
        /// Replace a file that exists.
        #[arg(long)]
        replace: bool,
    },
    /// Tell for every file whether a patch fits. Changes nothing.
    Check {
        /// `-` reads standard input.
        file: PathBuf,
        #[command(flatten)]
        how: How,
    },
    /// Apply a patch completely or not at all.
    Apply {
        /// `-` reads standard input.
        file: PathBuf,
        #[command(flatten)]
        how: How,
        /// Make the commits the patch holds, with their messages and authors.
        #[arg(long, conflicts_with_all = ["staged", "reverse"])]
        commits: bool,
    },
}

#[derive(Debug, Args)]
pub struct How {
    /// Change the index as well.
    #[arg(long)]
    staged: bool,
    /// Take back what the patch did.
    #[arg(long)]
    reverse: bool,
    /// Merge what does not fit, which may leave conflicts.
    #[arg(long)]
    three_way: bool,
}

impl How {
    fn options(&self) -> ApplyOptions {
        ApplyOptions {
            staged: self.staged,
            reverse: self.reverse,
            three_way: self.three_way,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum IdentityCommand {
    Show,
    /// Set name and email for this repository.
    Set {
        name: String,
        email: String,
        /// For all repositories of the user; undo does not cover that.
        #[arg(long)]
        global: bool,
    },
    /// Go back to the author all repositories share.
    Clear,
}

#[derive(Debug, Subcommand)]
pub enum RescueCommand {
    List {
        /// Also commits that a branch or tag still leads to.
        #[arg(long)]
        all: bool,
    },
    Branch {
        name: String,
        commit: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SnapshotCommand {
    Show,
    /// Forget all but the latest operations for good; checkpoints stay. Needs --yes.
    Clean {
        #[arg(long, value_name = "N")]
        keep: usize,
    },
}

/// What a stash can do besides the basics.
#[derive(Debug, Subcommand)]
pub enum StashMore {
    /// Files of a stash, and their changes with --patch.
    Show {
        /// Position or ID.
        #[arg(default_value = "0")]
        stash: String,
        #[arg(short, long)]
        patch: bool,
        /// Limit to this file or folder; repeatable.
        #[arg(long)]
        path: Vec<String>,
    },
    /// Take one file out of a stash; the stash stays.
    TakeFile { stash: String, path: String },
    /// Put back what `switch --leave` left on the current branch.
    PutBack,
    /// Start a branch where the stash was made and bring its changes back there.
    Branch { stash: String, name: String },
}

/// Short numbers are positions; anything longer is an ID.
fn find(repo: &Repository, name: &str) -> Result<gitxium_core::model::Stash> {
    match name.parse() {
        Ok(index) if name.len() < 7 => steps::find_stash(repo, None, index),
        _ => steps::find_stash(repo, Some(name), 0),
    }
}

pub fn stash(cli: &Cli, repo: &Repository, command: &StashMore) -> Outcome {
    match command {
        StashMore::Show { stash, patch, path } => {
            path.iter().try_for_each(|path| ops::check_path(path))?;
            let stash = find(repo, stash)?;
            let mut files = repo.stash_files(&stash.id)?;
            let within = ops::matching(files.iter().map(|file| file.change.clone()).collect(), path);
            files.retain(|file| within.contains(&file.change));
            let mut text = format!(
                "stash@{{{}}}  {}\n",
                stash.index,
                output::one_line(&stash.message)
            );
            text.push_str(&output::files_text(&within));
            let mut data = json!({ "stash": stash, "files": files });
            if *patch {
                let mut diffs = vec![];
                for file in &files {
                    let source = steps::stash_source(repo, &stash, file.untracked)?;
                    diffs.push(repo.file_diff(&source, &file.change.path, DiffOptions::default())?);
                }
                text.push_str(&patch_text(&diffs));
                data["diff"] = json!(diffs);
            }
            Ok(Reply { data, text })
        }
        StashMore::TakeFile { stash, path } => change(cli, repo, "stash.restore_file", || {
            Ok(StashStep::TakeFile {
                id: find(repo, stash)?.id,
                path: path.clone(),
            }
            .into())
        }),
        StashMore::PutBack => change(cli, repo, "stash.pop", || branch_sync::put_back(repo)),
        StashMore::Branch { stash, name } => change(cli, repo, "stash.branch", || {
            Ok(StashStep::Branch {
                id: find(repo, stash)?.id,
                name: name.clone(),
            }
            .into())
        }),
    }
}

/// `stash push` with a choice of files, blocks or lines.
pub fn stash_some(cli: &Cli, repo: &Repository, options: StashOptions, choice: &Choose) -> Outcome {
    let choice = choice.choice();
    if choice.is_empty() {
        return change(cli, repo, "stash.push", || steps::stash_paths(options));
    }
    change(cli, repo, "stash.lines", || match options.paths.as_slice() {
        [path] if !options.keep_index => steps::stash_lines(repo, path, &choice, options.message.clone()),
        _ => Err(GitError::invalid(
            "blocks and lines belong to one file; name one path and nothing else",
        )),
    })
}

/// Relative paths are resolved against `-C`, as git does.
fn absolute(cli: &Cli, path: &Path) -> Result<PathBuf> {
    Ok(std::path::absolute(directory(cli).join(path))?)
}

fn read_patch(cli: &Cli, file: &Path) -> Result<Vec<u8>> {
    let mut patch = vec![];
    if file.as_os_str() == "-" {
        std::io::stdin()
            .take(patches::LARGEST + 1)
            .read_to_end(&mut patch)?;
    } else {
        let file = std::fs::File::open(absolute(cli, file)?)?;
        file.take(patches::LARGEST + 1).read_to_end(&mut patch)?;
    }
    if patch.len() as u64 > patches::LARGEST {
        return Err(GitError::invalid("the patch file is too large"));
    }
    Ok(patch)
}

fn patch(cli: &Cli, repo: &Repository, command: &PatchCommand) -> Outcome {
    match command {
        PatchCommand::Export {
            output,
            commits,
            staged,
            path,
            series,
            replace,
        } => {
            if *series {
                let folder = absolute(cli, output)?;
                return change(cli, repo, "patch.export", || {
                    patches::export_series(repo, commits, folder)
                });
            }
            let source = patches::source(commits.clone(), *staged, path.clone())?;
            if output.as_os_str() == "-" {
                return print(repo, &source);
            }
            let target = absolute(cli, output)?;
            change(cli, repo, "patch.export", || {
                patches::export(repo, source, target, *replace)
            })
        }
        PatchCommand::Check { file, how } => {
            let data = patches::inspect(repo, &read_patch(cli, file)?, how.options())?;
            let mut text = String::new();
            for file in data["files"].as_array().into_iter().flatten() {
                let state = file["problem"].as_str().unwrap_or("fits");
                let _ = writeln!(text, "{}  {state}", file["path"].as_str().unwrap_or_default());
            }
            for problem in data["problems"].as_array().into_iter().flatten() {
                let _ = writeln!(text, "{}", problem.as_str().unwrap_or_default());
            }
            Ok(Reply { data, text })
        }
        PatchCommand::Apply { file, how, commits } => {
            let patch = read_patch(cli, file)?;
            let input = gitxium_core::fingerprint::digest(&patch);
            let action = if *commits { "patch.am" } else { "patch.apply" };
            change_with(cli, repo, action, &input, || {
                if *commits {
                    patches::apply_commits(repo, patch, how.three_way)
                } else {
                    patches::apply(repo, patch, how.options())
                }
            })
        }
    }
}

fn print(repo: &Repository, source: &PatchSource) -> Outcome {
    let patch = repo.export_patch(source)?;
    let text = String::from_utf8(patch).map_err(|_| {
        GitError::invalid("the patch is not UTF-8 text").with_hint("Save it to a file instead.")
    })?;
    reply(&json!({ "patch": text }), text)
}

fn identity(cli: &Cli, repo: &Repository, command: Option<&IdentityCommand>) -> Outcome {
    match command {
        None | Some(IdentityCommand::Show) => {
            let info = repo.identity_info()?;
            let shown = |value: &Option<gitxium_core::identity::Sourced>| {
                value
                    .as_ref()
                    .map_or("(not set)".to_owned(), |value| value.value.clone())
            };
            let text = format!("{} <{}>\n", shown(&info.name), shown(&info.email));
            reply(&info, text)
        }
        Some(IdentityCommand::Set { name, email, global }) => change(cli, repo, "identity.set", || {
            Ok(Chore::SetIdentity {
                name: name.clone(),
                email: email.clone(),
                global: *global,
            }
            .into())
        }),
        Some(IdentityCommand::Clear) => {
            change(cli, repo, "identity.clear", || Ok(Chore::ClearIdentity.into()))
        }
    }
}

pub fn run(cli: &Cli, repo: &Repository, command: &RefsCommand) -> Outcome {
    match command {
        RefsCommand::Remote { command } => match command {
            None | Some(RemoteCommand::List) => {
                let remotes = repo.remotes()?;
                let mut text = String::new();
                for remote in &remotes {
                    let _ = writeln!(text, "{}  {}", remote.name, remote.fetch_url);
                }
                reply(&json!({ "remotes": remotes }), text)
            }
            Some(RemoteCommand::Add { name, url }) => change(cli, repo, "remote.add", || {
                refs_steps::add_remote(repo, name, url)
            }),
            Some(RemoteCommand::SetUrl { name, url }) => change(cli, repo, "remote.set_url", || {
                refs_steps::set_remote_url(repo, name, url)
            }),
            Some(RemoteCommand::Remove { name }) => change(cli, repo, "remote.remove", || {
                refs_steps::remove_remote(repo, name)
            }),
        },
        RefsCommand::TagDelete {
            names,
            remote: Some(remote),
            ..
        } => change(cli, repo, "remote.tag.delete", || {
            refs_steps::delete_remote_tags(repo, remote, names, &Cancel::new())
        }),
        RefsCommand::TagDelete { names, force, .. } => change(cli, repo, "tag.delete", || {
            refs_steps::delete(repo, "refs/tags/", names, *force)
        }),
        RefsCommand::Reset {
            revision, soft, hard, ..
        } => {
            let mode = match (soft, hard) {
                (true, _) => ResetMode::Soft,
                (_, true) => ResetMode::Hard,
                _ => ResetMode::Mixed,
            };
            change(cli, repo, "reset", || steps::reset(repo, revision, mode))
        }
        RefsCommand::RestoreVersion { revision } => change(cli, repo, "restore_version", || {
            steps::restore_version(repo, revision)
        }),
        RefsCommand::Split {
            commit,
            path: Some(path),
            cursor,
            ..
        } => {
            let size = (query::PAGE_LINES, query::PAGE_BYTES);
            let data = steps::split_blocks(repo, commit, path, cursor.as_deref(), size)?;
            let text = crate::blocks::text(&data);
            Ok(Reply { data, text })
        }
        RefsCommand::Split {
            commit,
            parts: Some(file),
            message,
            ..
        } => {
            let input = read_input(file)?;
            change_with(cli, repo, "commit.split", &input, || {
                let parts: Vec<PartParams> = serde_json::from_str(&input).map_err(|error| {
                    GitError::invalid(format!("unusable parts: {error}")).with_hint(
                        r#"Expected a list such as [{"message": "First", "files": [{"path": "a.txt"}]}]."#,
                    )
                })?;
                steps::split(repo, commit, &parts, message.as_deref())
            })
        }
        RefsCommand::Split { commit, .. } => paged(steps::describe_split(repo, commit)?),
        RefsCommand::AmendInto {
            commit,
            allow_secrets,
        } => change(cli, repo, "commit.amend_into", || {
            steps::amend_into(repo, commit, *allow_secrets)
        }),
        RefsCommand::Ignore {
            path: Some(path),
            folder,
            ending,
            ..
        } => {
            let kind = match (folder, ending) {
                (true, _) => IgnoreKind::Folder,
                (_, true) => IgnoreKind::Ending,
                _ => IgnoreKind::File,
            };
            change(cli, repo, "ignore.add", || steps::ignore(repo, path, kind))
        }
        RefsCommand::Ignore { limit, .. } => {
            let (files, more) = repo.ignored(*limit)?;
            let mut text = String::new();
            for file in &files {
                let _ = writeln!(
                    text,
                    "{}  {}:{} {}",
                    file.path, file.source, file.line, file.pattern
                );
            }
            let files: Vec<_> = files.iter().map(ignored).collect();
            reply(&json!({ "files": files, "more": more }), text)
        }
        RefsCommand::Patch { command } => patch(cli, repo, command),
        RefsCommand::ExportFile {
            path,
            output,
            from,
            replace,
        } => {
            let target = absolute(cli, output)?;
            change(cli, repo, "file.export", || {
                patches::export_file(repo, from, path, target, *replace)
            })
        }
        RefsCommand::Identity { command } => identity(cli, repo, command.as_ref()),
        RefsCommand::Rescue {
            command: Some(RescueCommand::Branch { name, commit }),
        } => change(cli, repo, "rescue.branch", || steps::rescue(repo, commit, name)),
        RefsCommand::Rescue { command } => {
            let all = matches!(command, Some(RescueCommand::List { all: true }));
            let mut found = repo.rescue_candidates()?;
            found.candidates.retain(|candidate| all || !candidate.reachable);
            let mut text = String::new();
            for candidate in &found.candidates {
                let _ = writeln!(
                    text,
                    "{} {} UTC  {}{}",
                    output::short(&candidate.id),
                    output::date(candidate.time),
                    output::one_line(&candidate.subject),
                    if candidate.exists { "" } else { " (gone)" }
                );
            }
            reply(&found, text)
        }
        RefsCommand::Snapshots {
            command: Some(SnapshotCommand::Clean { keep }),
        } => change(cli, repo, "snapshots.clean", || {
            steps::clean_snapshots(repo, *keep, &Cancel::new())
        }),
        RefsCommand::Snapshots { .. } => {
            let storage = repo.snapshot_storage(&Cancel::new())?;
            let size = storage
                .size
                .map_or_else(String::new, |size| format!(", about {size} bytes"));
            let text = format!(
                "{} operation(s), {} checkpoint(s){size}\n",
                storage.operations, storage.checkpoints
            );
            reply(&storage, text)
        }
    }
}

pub fn ignored(file: &gitxium_core::ignore::Ignored) -> serde_json::Value {
    json!({ "path": file.path, "source": file.source, "line": file.line, "pattern": file.pattern })
}
