//! Runs one parsed command line and produces its data and text forms.

use std::{
    ffi::OsString,
    fmt::Write as _,
    io::{IsTerminal, Read, Write},
    path::{Path, PathBuf},
    process::{Command as Process, Stdio},
};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    branches::BranchPullOptions,
    candidate::CommitScope,
    carry::Carry,
    commit::{Author, CommitOptions},
    integrate::MergeMode,
    integration::RebaseOptions,
    model::{Actor, DiffOptions, DiffSource, RefKind},
    remote::{FetchOptions, Progress, PullMode, PullOptions, PushOptions, TagFetch},
    runner::Cancel,
    safety::CheckOptions,
    sequence::ReplayAction,
    signing::Sign,
    stash::StashOptions,
    worktree::NewWorktree,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    actions,
    args::{BranchCommand, Cli, Command, HandoverCommand, Paths, ResolveWith, StashCommand, WorktreeCommand},
    blocks, branch_sync, branches, capabilities, compare, conflicts,
    execute::{self, Call, Failure, Gate},
    explain, files, flows, handover, history, history_steps, hosting, local,
    mcp::edits::steps_of,
    missing, modules,
    ops::{self, Operation},
    output,
    page::{self, LIST_LIMIT},
    pairs, plan,
    policy::Policy,
    projects, query, recap, refs_cli, refs_steps, rewriting,
    trees::{self, TreeChange},
};

pub struct Reply {
    pub data: Value,
    pub text: String,
}

pub type Outcome = std::result::Result<Reply, Failure>;

fn to_value<T: Serialize>(data: &T) -> Result<Value> {
    serde_json::to_value(data).map_err(|error| GitError::new(ErrorCode::Io, error.to_string()))
}

pub fn reply<T: Serialize>(data: &T, text: String) -> Outcome {
    Ok(Reply {
        data: to_value(data)?,
        text,
    })
}

pub fn directory(cli: &Cli) -> PathBuf {
    cli.directory.clone().unwrap_or_else(|| PathBuf::from("."))
}

fn mutate(cli: &Cli, repo: &Repository, operation: Operation) -> Outcome {
    let action = operation.action();
    change(cli, repo, action, || Ok(operation))
}

/// Shows how far something is to people who watch.
fn progress(cli: &Cli) -> impl FnMut(Progress) + Send + use<> {
    let show_progress = !cli.json && std::io::stderr().is_terminal();
    move |progress: Progress| {
        if show_progress {
            let percent = progress
                .percent
                .map_or_else(String::new, |percent| format!(" {percent}%"));
            // Progress goes to stderr so stdout carries only data
            let _ = write!(std::io::stderr(), "\r{}{percent}", progress.stage);
        }
    }
}

/// `build` is not called for a request that was carried out before.
pub fn change(
    cli: &Cli,
    repo: &Repository,
    action: &str,
    build: impl FnOnce() -> Result<Operation>,
) -> Outcome {
    change_with(cli, repo, action, "", build)
}

/// `input` is what the command read from a file; it decides what happens just like the arguments.
pub fn change_with(
    cli: &Cli,
    repo: &Repository,
    action: &str,
    input: &str,
    build: impl FnOnce() -> Result<Operation>,
) -> Outcome {
    let mut on_progress = progress(cli);
    let call = Call {
        tool: "",
        // Holds the arguments of the command but none of the global options
        params: format!("{:?}{input}", cli.command),
        gate: Gate {
            dry_run: cli.dry_run,
            confirmed: cli.yes,
        },
        plan: cli.plan.clone(),
        request: cli.request_id.clone(),
        policy: &Policy::default(),
        plan_ttl: plan::TTL,
        approve: None,
    };
    if cli.dry_run {
        let preview = execute::preview(repo, &call, build, &Cancel::new())?;
        return Ok(Reply {
            data: execute::preview_reply(&preview),
            text: output::preview_text(&preview),
        });
    }
    let mut data = execute::execute(repo, &call, build, &Cancel::new(), &mut on_progress)?;
    if cli.set_local_aside {
        // Tells which of them need a look
        data["local_files"] = json!(repo.local_files()?);
    }
    let text = done_text(action, &data);
    Ok(Reply { data, text })
}

fn done_text(action: &str, data: &Value) -> String {
    let mut text = gitxium_i18n::action_name(action);
    if let Some(commit) = data["commit"].as_str() {
        let _ = write!(text, " {}", output::short(commit));
    } else if let Some(entry) = data["entry"].as_object() {
        let field = |name: &str| entry.get(name).and_then(Value::as_str).unwrap_or_default();
        let _ = write!(text, " {} {}", field("id"), field("target"));
    } else if let Some(target) = data["target"].as_str() {
        let _ = write!(text, " {target}");
    }
    text.push_str(&branches::pull_text(&data["branches"]));
    for finding in data["warnings"].as_array().into_iter().flatten() {
        let _ = write!(
            text,
            "\nwarning: {} {}",
            finding["path"].as_str().unwrap_or_default(),
            finding["rule"].as_str().unwrap_or_default()
        );
    }
    if data["replayed"] == true {
        text.push_str("\nnote: this request was carried out before; nothing was done again");
    }
    if let Some(note) = data["note"].as_str() {
        let _ = write!(text, "\nnote: {note}");
    }
    text.push('\n');
    text
}

fn paths(chosen: &Paths) -> Vec<String> {
    // Core treats an empty list as everything, which clap only allows with --all
    if chosen.all {
        Vec::new()
    } else {
        chosen.paths.clone()
    }
}

pub fn line_range(text: &str) -> Result<(u32, u32)> {
    text.split_once(',')
        .and_then(|(start, end)| Some((start.parse().ok()?, end.parse().ok()?)))
        .filter(|(start, end)| *start >= 1 && end >= start)
        .ok_or_else(|| GitError::invalid("--lines looks like 10,20"))
}

fn resolution(with: &ResolveWith) -> Result<conflicts::Request> {
    if with.ours {
        return Ok(conflicts::Request::Ours);
    }
    if with.theirs {
        return Ok(conflicts::Request::Theirs);
    }
    if !with.take.is_empty() {
        return Ok(conflicts::Request::Choices(with.take.clone()));
    }
    let Some(file) = &with.content_file else {
        return Ok(conflicts::Request::Delete);
    };
    Ok(conflicts::Request::Content(read_input(file)?))
}

/// A file, or standard input for `-`.
pub fn read_input(file: &Path) -> Result<String> {
    if file.as_os_str() == "-" {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        return Ok(text);
    }
    Ok(std::fs::read_to_string(file)?)
}

/// Text form of a paged reply: the JSON is what the pages are for, so it is shown as is.
pub fn paged(data: Value) -> Outcome {
    let text = format!("{data:#}\n");
    Ok(Reply { data, text })
}

pub fn run(cli: &Cli) -> Outcome {
    if let Command::Open { path } = &cli.command {
        return open_app(cli, path.as_deref());
    }
    if let Command::CompareFiles(args) = &cli.command {
        return pairs::run(&directory(cli), args, cli.dry_run);
    }
    if let Command::ToolSetup = &cli.command {
        return crate::merging::set_up(cli);
    }
    if let Command::Capabilities = &cli.command {
        return paged(capabilities::command_line(&directory(cli)));
    }
    match &cli.command {
        Command::Account { command } => return hosting::account(cli, command),
        Command::Ssh { command } => return hosting::ssh(cli, command),
        Command::Project { command } => return projects::run_projects(cli, command.as_ref()),
        Command::Group { command } => return projects::run_groups(cli, command.as_ref()),
        Command::Recap(args) => return recap::run(cli, args),
        Command::Clone(args) => return projects::run_clone(cli, args, &mut progress(cli)),
        Command::Init { folder, listing } => return projects::run_init(cli, folder.as_deref(), listing),
        _ => {}
    }
    let mut repo = Repository::open(directory(cli))?.with_actor(Actor::Cli);
    if cli.set_local_aside {
        repo = repo.setting_local_files_aside(&[]);
    }
    match &cli.command {
        Command::Status(paging) if paging.wanted() => paged(query::status_page(
            &repo,
            paging.cursor.as_deref(),
            paging.limit.unwrap_or(LIST_LIMIT),
        )?),
        Command::Status(_) => {
            let status = repo.status()?;
            let mut text = match (&status.branch, &status.head) {
                (Some(branch), _) => format!("On branch {branch}"),
                (None, Some(head)) => format!("Detached at {}", output::short(head)),
                (None, None) => "No commits yet".to_owned(),
            };
            if let Some(upstream) = &status.upstream {
                let _ = write!(text, " ({upstream}: +{} -{})", status.ahead, status.behind);
            }
            text.push('\n');
            if let Some(ongoing) = status.ongoing {
                let _ = writeln!(text, "{ongoing:?} in progress");
            }
            for (title, files) in [
                ("Conflicts", &status.conflicts),
                ("Staged", &status.staged),
                ("Unstaged", &status.unstaged),
            ] {
                if !files.is_empty() {
                    let _ = write!(text, "{title}:\n{}", output::files_text(files));
                }
            }
            if status.is_clean() {
                text.push_str("Nothing to commit\n");
            }
            reply(&status, text)
        }
        Command::Log {
            revisions,
            path,
            all,
            first_parent,
            limit,
            skip,
            cursor,
        } => {
            let request = query::LogRequest {
                revisions: revisions.clone(),
                path: path.clone(),
                all: *all,
                first_parent: *first_parent,
                skip: *skip,
                limit: *limit,
                cursor: cursor.clone(),
            };
            let page = query::log(&repo, &request, &Cancel::new())?;
            let mut text = String::new();
            for commit in &page.commits {
                let _ = writeln!(
                    text,
                    "{} {} UTC {}  {}",
                    output::short(&commit.id),
                    output::date(commit.time),
                    output::one_line(&commit.author),
                    output::one_line(&commit.subject)
                );
            }
            if let Some(cursor) = &page.next_cursor {
                let _ = writeln!(text, "more: --cursor {cursor}");
            }
            reply(&page, text)
        }
        Command::Search {
            query,
            limit,
            print_command,
        } => history::search(&repo, query, *limit, *print_command, &Cancel::new()),
        Command::Lines {
            path,
            lines,
            function,
            revision,
            limit,
        } => history::lines(
            &repo,
            path,
            lines.as_deref(),
            function.as_deref(),
            revision.as_deref(),
            *limit,
        ),
        Command::ReleaseNotes(args) => recap::release_notes(&repo, args),
        Command::Contains { revision } => history::contains(&repo, revision, &Cancel::new()),
        Command::Reflog { name, limit } => history::reflog(&repo, name, *limit),
        Command::Archive {
            revision,
            output,
            folder,
        } => history::archive(&repo, revision, output, folder.as_deref(), cli.dry_run),
        Command::Show { revision, paging, .. } if paging.wanted() => {
            gitxium_core::repo::check_revision(revision)?;
            let id = repo.resolve(revision)?;
            let commit = repo.commit_detail(&id)?;
            let files = query::commit_files(
                &repo,
                revision,
                &id,
                &commit.files,
                paging.cursor.as_deref(),
                paging.limit.unwrap_or(LIST_LIMIT),
            )?;
            let mut data = to_value(&commit)?;
            data["files"] = to_value(&files)?;
            paged(data)
        }
        Command::Show { revision, patch, .. } => {
            gitxium_core::repo::check_revision(revision)?;
            let commit = repo.commit_detail(revision)?;
            let mut text = format!(
                "commit {}\nAuthor: {} <{}>\nDate:   {} UTC\n\n{}\n",
                commit.id,
                commit.author.name,
                commit.author.email,
                output::date(commit.author.time),
                output::one_line(&commit.subject)
            );
            if !commit.body.trim().is_empty() {
                let _ = write!(text, "\n{}\n", commit.body.trim_end());
            }
            let _ = write!(text, "\n{}", output::files_text(&commit.files));
            let mut data = to_value(&commit)?;
            if *patch {
                let source = DiffSource::Commit {
                    id: commit.id.clone(),
                };
                let diffs = query::diffs(&repo, &source, &[], DiffOptions::default())?;
                text.push_str(&patch_text(&diffs));
                data["diff"] = to_value(&diffs)?;
            }
            Ok(Reply { data, text })
        }
        Command::Diff {
            paths,
            staged,
            worktree,
            commit,
            range,
            stat,
            context,
            ignore_whitespace,
            whitespace,
            max_lines,
            limit,
            cursor,
        } => {
            let source = query::diff_source(*staged, *worktree, commit.clone(), range.clone())?;
            if *stat && (limit.is_some() || cursor.is_some()) {
                let limit = limit.unwrap_or(LIST_LIMIT);
                return paged(query::stat_page(&repo, &source, paths, cursor.as_deref(), limit)?);
            }
            if *stat {
                let files = query::changed(&repo, &source, paths)?;
                let text = output::files_text(&files);
                return reply(&json!({ "files": files }), text);
            }
            let options = DiffOptions {
                context: *context,
                ignore_whitespace: *ignore_whitespace,
                whitespace: (*whitespace).into(),
                max_lines: 0,
            };
            if max_lines.is_some() || cursor.is_some() {
                let page = query::diff_page(
                    &repo,
                    &source,
                    paths,
                    options,
                    cursor.as_deref(),
                    max_lines
                        .unwrap_or(query::PAGE_LINES)
                        .clamp(1, query::PAGE_LINES_MAX),
                    query::PAGE_BYTES,
                )?;
                return paged(to_value(&page)?);
            }
            let diffs = query::diffs(&repo, &source, paths, options)?;
            let text = patch_text(&diffs);
            reply(&json!({ "files": diffs }), text)
        }
        Command::Blame {
            path,
            revision,
            lines,
        } => {
            ops::check_path(path)?;
            if let Some(revision) = revision {
                gitxium_core::repo::check_revision(revision)?;
            }
            let range = lines.as_deref().map(line_range).transpose()?;
            let mut blame = repo.blame(path, revision.as_deref())?;
            if let Some((start, end)) = range {
                blame.retain(|line| (start..=end).contains(&line.line));
            }
            let mut text = String::new();
            for line in &blame {
                let _ = writeln!(
                    text,
                    "{} {:>5} {}  {}",
                    output::short(&line.commit),
                    line.line,
                    line.author,
                    line.text
                );
            }
            reply(&json!({ "path": path, "lines": blame }), text)
        }
        Command::Stage {
            paths: chosen,
            choice,
        }
        | Command::Unstage {
            paths: chosen,
            choice,
        } if !choice.choice().is_empty() => {
            let unstage = matches!(cli.command, Command::Unstage { .. });
            let action = if unstage { "unstage.lines" } else { "stage.lines" };
            change(cli, &repo, action, || match chosen.paths.as_slice() {
                [path] => blocks::stage(&repo, path, unstage, &choice.choice()),
                _ => Err(GitError::invalid(
                    "blocks and lines belong to one file; name one path",
                )),
            })
        }
        Command::Stage { paths: chosen, .. } => mutate(cli, &repo, Operation::Stage { paths: paths(chosen) }),
        Command::Unstage { paths: chosen, .. } => {
            mutate(cli, &repo, Operation::Unstage { paths: paths(chosen) })
        }
        Command::Blocks { path, staged, cursor } => {
            let size = (query::PAGE_LINES, query::PAGE_BYTES);
            let data = blocks::view(
                &repo,
                &blocks::index_source(*staged),
                path,
                cursor.as_deref(),
                size,
            )?;
            let text = blocks::text(&data);
            Ok(Reply { data, text })
        }
        Command::Compare {
            from,
            to,
            staged,
            since_split,
            base,
            paths,
            patch,
            cursor,
        } => paged(compare::view(
            &repo,
            &compare::Request {
                from: from.clone(),
                to: match to {
                    Some(name) => compare::To::Revision(name.clone()),
                    None if *staged => compare::To::Index,
                    None => compare::To::Worktree,
                },
                since_split: *since_split,
                base: base.clone(),
                paths: paths.clone(),
                patch: *patch,
                cursor: cursor.clone(),
                max_lines: None,
            },
        )?),
        Command::Missing { source, target } => missing::run(&repo, source, target),
        Command::RestoreFile { path, from, staged } => change(cli, &repo, "restore_file", || {
            compare::restore(&repo, from, path, *staged)
        }),
        Command::CherryPick(chosen) => change(cli, &repo, "cherry_pick", || {
            rewriting::replay(&repo, ReplayAction::CherryPick, &chosen.commits, chosen.mainline)
        }),
        Command::Revert(chosen) => change(cli, &repo, "revert", || {
            rewriting::replay(&repo, ReplayAction::Revert, &chosen.commits, chosen.mainline)
        }),
        Command::Tag {
            name,
            target,
            message,
            sign,
        } => change(cli, &repo, "tag.create", || {
            let tag = rewriting::tag(&repo, name.clone(), Some(target), message.clone())?;
            Ok(if *sign { refs_steps::signed(tag) } else { tag })
        }),
        Command::Rewrite {
            base,
            steps: None,
            cursor,
        } => paged(rewriting::describe(&repo, base, cursor.as_deref())?),
        Command::Rewrite {
            base,
            steps: Some(file),
            ..
        } => {
            // Read before the plan is checked, because the steps are part of the call
            let steps = read_input(file)?;
            change_with(cli, &repo, "rebase.interactive", &steps, || {
                rewriting::rewrite(&repo, base, steps_of(&steps)?)
            })
        }
        Command::Discard {
            paths: chosen,
            choice,
            ..
        } if !choice.choice().is_empty() => {
            change(cli, &repo, "discard.lines", || match chosen.paths.as_slice() {
                [path] => history_steps::discard_lines(&repo, path, &choice.choice()),
                _ => Err(GitError::invalid(
                    "blocks and lines belong to one file; name one path",
                )),
            })
        }
        Command::Discard {
            paths: chosen,
            staged: true,
            ..
        } => change(cli, &repo, "discard", || {
            history_steps::discard_all(paths(chosen))
        }),
        Command::Discard { paths: chosen, .. } => {
            mutate(cli, &repo, Operation::Discard { paths: paths(chosen) })
        }
        Command::Commit {
            message,
            amend,
            allow_empty,
            signoff,
            no_verify,
            author,
            no_sign,
            allow_secrets,
            paths,
            include,
        } => mutate(
            cli,
            &repo,
            Operation::Commit {
                scope: match (paths.is_empty(), include) {
                    (true, _) => CommitScope::Index,
                    (false, false) => CommitScope::Paths(paths.clone()),
                    (false, true) => CommitScope::IndexAndPaths(paths.clone()),
                },
                message: message.join("\n\n"),
                options: CommitOptions {
                    amend: *amend,
                    allow_empty: *allow_empty,
                    sign_off: *signoff,
                    skip_hooks: *no_verify,
                    author: author.as_deref().map(Author::parse).transpose()?,
                    sign: if *no_sign { Sign::Never } else { Sign::AsConfigured },
                },
                allow_secrets: *allow_secrets,
            },
        ),
        Command::Branch { command } => branch(cli, &repo, command.as_ref()),
        Command::Switch {
            name,
            detach,
            bring,
            leave,
        } => {
            let operation = if *detach {
                Operation::Detach {
                    revision: name.clone(),
                }
            } else if *bring {
                branch_sync::switch(name, Carry::Bring)
            } else if *leave {
                branch_sync::switch(name, Carry::Leave)
            } else {
                Operation::Switch { name: name.clone() }
            };
            mutate(cli, &repo, operation)
        }
        Command::Fetch {
            remote,
            no_prune,
            tags,
            no_tags,
        } => mutate(
            cli,
            &repo,
            Operation::Fetch {
                options: FetchOptions {
                    remote: remote.clone(),
                    keep_deleted: *no_prune,
                    tags: if *tags {
                        TagFetch::All
                    } else if *no_tags {
                        TagFetch::None
                    } else {
                        TagFetch::Auto
                    },
                },
            },
        ),
        Command::Pull {
            merge,
            rebase,
            no_ff,
            autostash,
        } => {
            let mode = if *merge {
                PullMode::Merge
            } else if *no_ff {
                PullMode::NoFastForward
            } else if *rebase {
                PullMode::Rebase
            } else {
                PullMode::FastForward
            };
            let options = PullOptions {
                mode,
                autostash: *autostash,
            };
            mutate(cli, &repo, Operation::Pull { options })
        }
        Command::Push {
            remote,
            branch,
            force,
            tags,
            tags_only,
            tag,
        } => mutate(
            cli,
            &repo,
            Operation::Push {
                options: PushOptions {
                    remote: remote.clone(),
                    branch: branch.clone(),
                    force: *force,
                    tags: *tags,
                    tags_only: *tags_only,
                    tag: tag.clone(),
                    ..PushOptions::default()
                },
            },
        ),
        Command::Merge {
            revision,
            ff_only,
            no_ff,
            squash,
            continue_,
            abort,
        } => {
            let operation = match revision {
                _ if *continue_ => Operation::Continue,
                _ if *abort => Operation::Abort,
                Some(revision) => Operation::Merge {
                    revision: revision.clone(),
                    mode: if *ff_only {
                        MergeMode::FastForwardOnly
                    } else if *no_ff {
                        MergeMode::NoFastForward
                    } else if *squash {
                        MergeMode::Squash
                    } else {
                        MergeMode::Auto
                    },
                },
                None => return Err(GitError::invalid("name the revision to merge").into()),
            };
            mutate(cli, &repo, operation)
        }
        Command::Rebase {
            onto,
            autostash,
            keep_merges,
            continue_,
            skip,
            abort,
        } => {
            let operation = match onto {
                _ if *continue_ => Operation::Continue,
                _ if *skip => Operation::Skip,
                _ if *abort => Operation::Abort,
                Some(onto) => Operation::Rebase {
                    onto: onto.clone(),
                    options: RebaseOptions {
                        autostash: *autostash,
                        keep_merges: *keep_merges,
                    },
                },
                None => return Err(GitError::invalid("name the branch to rebase onto").into()),
            };
            mutate(cli, &repo, operation)
        }
        Command::Stash { command } => stash(cli, &repo, command.as_ref()),
        Command::Worktree { command } => worktree(cli, &repo, command.as_ref()),
        Command::Submodules => modules::submodule(cli, &repo, None),
        Command::Submodule { command } => modules::submodule(cli, &repo, command.as_ref()),
        Command::Lfs { command } => modules::lfs(cli, &repo, command.as_ref()),
        Command::Local { command } => local::local(cli, &repo, command.as_ref()),
        Command::Untrack { paths, no_ignore } => local::untrack(cli, &repo, paths, *no_ignore),
        Command::Sparse { command } => modules::sparse(cli, &repo, command.as_ref()),
        Command::Unshallow { remote } => change(cli, &repo, "fetch.unshallow", || {
            modules::unshallow(&repo, remote.clone())
        }),
        Command::Maintenance { task } => modules::maintenance(cli, &repo, *task),
        Command::Flow { command } => flows::flow(cli, &repo, command.clone()),
        Command::Bisect { command } => flows::bisect(cli, &repo, command.as_ref()),
        Command::Action { command } => actions::run(cli, &repo, command.as_ref()),
        Command::MergedBranches => {
            let plan = repo.tidy_plan()?;
            let mut text = String::new();
            for branch in &plan.branches {
                let state = match (&branch.protection, branch.merged) {
                    (Some(_), _) => "keep",
                    (None, true) => "merged",
                    (None, false) if branch.absorbed.is_some() => "absorbed",
                    (None, false) => "gone",
                };
                let _ = write!(text, "{state} {}", branch.name);
                if let Some(how) = branch_sync::absorbed_text(branch) {
                    let _ = write!(text, "  ({how}; {} commit(s) only here)", branch.lonely_commits);
                }
                text.push('\n');
            }
            reply(&plan, text)
        }
        Command::Conflicts { path: None } => {
            let status = repo.status()?;
            let text = output::files_text(&status.conflicts);
            reply(
                &json!({ "ongoing": status.ongoing, "files": status.conflicts }),
                text,
            )
        }
        Command::Conflicts { path: Some(path) } => {
            ops::check_path(path)?;
            // Everything is shown here, so this read counts as complete. The version comes first, so
            // that a change while reading makes the resolution stale
            let version = conflicts::complete_version(&repo.conflict_version(path)?);
            let conflict = repo.conflict(path)?;
            let mut text = String::new();
            for part in &conflict.parts {
                match part {
                    gitxium_core::model::ConflictPart::Common { text: common } => text.push_str(common),
                    gitxium_core::model::ConflictPart::Conflict { ours, theirs, .. } => {
                        let _ = write!(
                            text,
                            "<<<<<<< {}\n{ours}=======\n{theirs}>>>>>>> {}\n",
                            conflict.ours_label, conflict.theirs_label
                        );
                    }
                }
            }
            let _ = writeln!(text, "version: {version}");
            let mut data = to_value(&conflict)?;
            data["version"] = json!(version);
            Ok(Reply { data, text })
        }
        Command::Resolve { path, with, version } => {
            ops::check_path(path)?;
            change(cli, &repo, "conflict.resolve", || {
                let plan = conflicts::plan(&repo, path, resolution(with)?, version.as_deref(), None)?;
                Ok(Operation::Resolve {
                    path: path.clone(),
                    resolution: plan.resolution,
                    expected: plan.expected,
                })
            })
        }
        Command::Checkpoint { name } => mutate(cli, &repo, Operation::Checkpoint { name: name.clone() }),
        Command::Handover {
            command: Some(accept @ HandoverCommand::Accept { .. }),
        } => change(cli, &repo, "handover.accept", || handover::accept(&repo, accept)),
        Command::Handover { command } => match handover::operation(command.as_ref()) {
            Some(operation) => mutate(cli, &repo, operation),
            None => handover::read(&repo, command.as_ref()),
        },
        Command::Journal {
            restore: Some(id), ..
        } => mutate(cli, &repo, Operation::Restore { id: id.clone() }),
        Command::Journal {
            limit,
            cursor: Some(cursor),
            ..
        } => {
            let limit = (*limit).clamp(1, LIST_LIMIT);
            paged(query::journal_page(&repo, Some(cursor), limit)?)
        }
        Command::Journal { limit, .. } => {
            let entries = repo.journal(*limit)?;
            let mut text = String::new();
            for entry in &entries {
                let _ = writeln!(
                    text,
                    "{} {} UTC {:?} {} {}{}{}",
                    entry.id,
                    output::date(entry.time),
                    entry.actor,
                    gitxium_i18n::action_name(&entry.action),
                    entry.target,
                    if entry.success { "" } else { " (failed)" },
                    if entry.undone_by.is_some() {
                        " (undone)"
                    } else {
                        ""
                    }
                );
            }
            let page = query::journal_page(&repo, None, *limit)?;
            // Entries stay complete here; the page only adds how to continue
            let data = json!({
                "entries": entries,
                "total": page["total"],
                "next_cursor": page["next_cursor"],
            });
            if let Some(cursor) = data["next_cursor"].as_str() {
                let _ = writeln!(text, "more: --cursor {cursor}");
            }
            Ok(Reply { data, text })
        }
        Command::Undo => mutate(cli, &repo, Operation::Undo),
        Command::Redo => mutate(cli, &repo, Operation::Redo),
        Command::Check { whitespace, todos } => {
            let findings = repo.check_staged_with(CheckOptions {
                whitespace: *whitespace,
                todos: *todos,
                ..CheckOptions::default()
            })?;
            let blocked = ops::refuse_secrets(&findings).is_err();
            let mut text = String::new();
            for finding in &findings {
                let line = finding.line.map_or_else(String::new, |line| format!(":{line}"));
                let _ = writeln!(
                    text,
                    "{}{line}  {}  {}",
                    finding.path, finding.rule, finding.excerpt
                );
            }
            if findings.is_empty() {
                text.push_str("No problems found\n");
            }
            reply(&json!({ "findings": findings, "blocks_commit": blocked }), text)
        }
        Command::Pr { remote, command } => hosting::pr(cli, &repo, remote.as_deref(), command),
        Command::Issue { remote, command } => hosting::issue(cli, &repo, remote.as_deref(), command),
        Command::Web(target) => hosting::web(&repo, target, true),
        Command::Proxy { remote, value } => hosting::proxy(cli, &repo, remote, value.as_deref()),
        Command::Explain { command } => explain::run(cli, &repo, command),
        Command::Annotations { command: None } => explain::annotations(&repo),
        Command::Annotations {
            command: Some(command),
        } => explain::change_annotations(cli, &repo, command),
        Command::File(args) => files::file(cli, &repo, args),
        Command::Files(args) => files::files(&repo, args),
        Command::Refs(command) => refs_cli::run(cli, &repo, command),
        Command::Fix(command) => crate::fixes_cli::run(cli, &repo, command),
        Command::Mcp(_)
        | Command::Open { .. }
        | Command::CompareFiles(_)
        | Command::Mergetool { .. }
        | Command::Difftool { .. }
        | Command::ToolSetup
        | Command::Capabilities
        | Command::Account { .. }
        | Command::Ssh { .. }
        | Command::Project { .. }
        | Command::Group { .. }
        | Command::Recap(_)
        | Command::Clone(_)
        | Command::Init { .. } => Err(GitError::invalid("handled before opening a repository").into()),
    }
}

pub fn patch_text(diffs: &[gitxium_core::model::FileDiff]) -> String {
    let mut text = String::new();
    for diff in diffs {
        let old = diff.change.old_path.as_deref().unwrap_or(&diff.change.path);
        let _ = writeln!(text, "--- a/{old}\n+++ b/{}", diff.change.path);
        if diff.binary {
            text.push_str("Binary file\n");
        }
        for line in query::patch_lines(diff) {
            let _ = writeln!(text, "{line}");
        }
    }
    text
}

fn branch(cli: &Cli, repo: &Repository, command: Option<&BranchCommand>) -> Outcome {
    let operation = match command {
        Some(BranchCommand::List(paging)) if paging.wanted() => {
            let groups = vec![("refs", page::values(&repo.refs()?)?)];
            let limit = paging.limit.unwrap_or(LIST_LIMIT);
            let data = page::lists("branch", repo.root(), groups, paging.cursor.as_deref(), limit)?;
            return paged(Value::Object(data));
        }
        None | Some(BranchCommand::List(_)) => {
            let refs = repo.refs()?;
            let mut text = String::new();
            for info in &refs {
                let mark = if info.is_head { '*' } else { ' ' };
                let kind = match info.kind {
                    RefKind::LocalBranch => "",
                    RefKind::RemoteBranch => "remote ",
                    RefKind::Tag => "tag ",
                };
                let _ = writeln!(
                    text,
                    "{mark} {kind}{}  {}",
                    info.name,
                    output::short(&info.target)
                );
            }
            return reply(&json!({ "refs": refs }), text);
        }
        Some(BranchCommand::Create { name, start, switch }) => Operation::BranchCreate {
            name: name.clone(),
            start: start.clone(),
            switch: *switch,
        },
        Some(BranchCommand::Rename { from, to }) => Operation::BranchRename {
            from: from.clone(),
            to: to.clone(),
        },
        Some(BranchCommand::Upstream { name, upstream, .. }) => {
            return change(cli, repo, "branch.set_upstream", || {
                refs_steps::set_upstream(repo, name, upstream.as_deref())
            });
        }
        Some(BranchCommand::Delete { name, more, force }) if !more.is_empty() => {
            return change(cli, repo, "branch.delete", || {
                let names: Vec<String> = std::iter::once(name).chain(more).cloned().collect();
                refs_steps::delete(repo, "refs/heads/", &names, *force)
            });
        }
        Some(BranchCommand::Delete { name, force, .. }) => Operation::BranchDelete {
            name: name.clone(),
            force: *force,
        },
        Some(BranchCommand::Pull {
            names,
            this_worktree_only,
        }) => Operation::BranchPull {
            options: BranchPullOptions {
                names: names.clone(),
                this_worktree_only: *this_worktree_only,
            },
        },
        Some(BranchCommand::TakeNew) => {
            return change(cli, repo, "sync.take_new", || branch_sync::take_new(repo));
        }
        Some(BranchCommand::DeleteGone { names, force }) => {
            return change(cli, repo, "branch.delete", || {
                branches::delete_gone(repo, names, *force)
            });
        }
        Some(BranchCommand::DeleteRemote { remote, branch }) => Operation::BranchDeleteRemote {
            remote: remote.clone(),
            branch: branch.clone(),
        },
    };
    mutate(cli, repo, operation)
}

fn stash(cli: &Cli, repo: &Repository, command: Option<&StashCommand>) -> Outcome {
    let operation = match command {
        None | Some(StashCommand::List) => {
            let stashes = repo.stashes()?;
            let mut text = String::new();
            for stash in &stashes {
                let _ = writeln!(text, "stash@{{{}}}  {}", stash.index, stash.message);
            }
            return reply(&json!({ "stashes": stashes }), text);
        }
        Some(StashCommand::More(command)) => return refs_cli::stash(cli, repo, command),
        Some(StashCommand::Push {
            message,
            include_untracked,
            keep_index,
            paths,
            choice,
        }) if *keep_index || !paths.is_empty() || !choice.choice().is_empty() => {
            let options = StashOptions {
                message: message.clone(),
                include_untracked: *include_untracked,
                keep_index: *keep_index,
                paths: paths.clone(),
            };
            return refs_cli::stash_some(cli, repo, options, choice);
        }
        Some(StashCommand::Push {
            message,
            include_untracked,
            ..
        }) => Operation::StashPush {
            message: message.clone(),
            include_untracked: *include_untracked,
        },
        Some(StashCommand::Apply { index }) => Operation::StashApply {
            index: *index,
            pop: false,
        },
        Some(StashCommand::Pop { index }) => Operation::StashApply {
            index: *index,
            pop: true,
        },
        Some(StashCommand::Drop { index }) => Operation::StashDrop { index: *index },
    };
    mutate(cli, repo, operation)
}

/// Relative worktree paths are resolved against `-C`, as git does.
pub fn absolute(cli: &Cli, path: &Path) -> Result<PathBuf> {
    Ok(std::path::absolute(directory(cli).join(path))?)
}

fn worktree(cli: &Cli, repo: &Repository, command: Option<&WorktreeCommand>) -> Outcome {
    let operation = match command {
        None | Some(WorktreeCommand::List) => {
            let worktrees = repo.worktrees()?;
            let mut text = String::new();
            for worktree in &worktrees {
                let _ = writeln!(
                    text,
                    "{}  {}",
                    worktree.path.display(),
                    worktree.branch.as_deref().unwrap_or("(detached)")
                );
            }
            return reply(&json!({ "worktrees": worktrees }), text);
        }
        Some(WorktreeCommand::Add {
            path,
            branch,
            create,
            start: None,
            detach: false,
            carry,
        }) if carry.is_empty() => Operation::WorktreeAdd {
            path: absolute(cli, path)?,
            branch: branch.clone(),
            create: *create,
        },
        Some(WorktreeCommand::Add {
            path,
            branch,
            create,
            start,
            detach,
            carry,
        }) => TreeChange::Add(NewWorktree {
            path: absolute(cli, path)?,
            start: trees::start(Some(branch.clone()), *create, start.clone(), *detach)?,
            carry: carry.clone(),
        })
        .into(),
        Some(WorktreeCommand::Overview) => {
            let data = trees::overview(repo)?;
            let text = format!("{data:#}\n");
            return reply(&data, text);
        }
        Some(WorktreeCommand::Carry { parent }) => {
            let parent = match parent {
                Some(parent) => absolute(cli, parent)?,
                None => repo.root().parent().unwrap_or(repo.root()).to_owned(),
            };
            let choice = repo.carry_choice(&parent)?;
            let mut text = choice.entries.join("\n");
            if let Some(reason) = &choice.unsupported {
                let _ = write!(text, "\nnothing can be taken along: {reason}");
            }
            text.push('\n');
            return reply(&choice, text);
        }
        Some(WorktreeCommand::Move { from, to }) => TreeChange::Move {
            from: absolute(cli, from)?,
            to: absolute(cli, to)?,
        }
        .into(),
        Some(WorktreeCommand::Lock { path, reason }) => TreeChange::Lock {
            path: absolute(cli, path)?,
            reason: reason.clone(),
        }
        .into(),
        Some(WorktreeCommand::Unlock { path }) => TreeChange::Unlock {
            path: absolute(cli, path)?,
        }
        .into(),
        Some(WorktreeCommand::Detach { path }) => TreeChange::Detach {
            path: absolute(cli, path)?,
        }
        .into(),
        Some(WorktreeCommand::Repair { moved }) => TreeChange::Repair {
            moved: moved
                .iter()
                .map(|path| absolute(cli, path))
                .collect::<Result<_>>()?,
        }
        .into(),
        Some(WorktreeCommand::Prune) => return change(cli, repo, "worktree.prune", || trees::prune(repo)),
        Some(WorktreeCommand::Remove { path, force }) => Operation::WorktreeRemove {
            path: absolute(cli, path)?,
            force: *force,
        },
    };
    mutate(cli, repo, operation)
}

/// How to start the desktop app: an explicit override, the binary shipped with this one, then the installed app.
pub fn app_command(target: Vec<OsString>) -> (OsString, Vec<OsString>) {
    if let Some(custom) = std::env::var_os("GITXIUM_APP") {
        return (custom, target);
    }
    // Packaged layouts: Contents/Helpers beside Contents/MacOS, `cli\` below the Windows install folder,
    // and both binaries in one folder on Linux and in development builds
    let relative: &[&str] = if cfg!(windows) {
        &["../GitXium.exe", "gitxium-app.exe"]
    } else if cfg!(target_os = "macos") {
        &["../MacOS/GitXium", "gitxium-app"]
    } else {
        &["gitxium-app"]
    };
    let folder = std::env::current_exe()
        .and_then(dunce::canonicalize)
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_owned));
    let shipped = folder.and_then(|folder| {
        relative
            .iter()
            .map(|path| folder.join(path))
            .find(|path| path.is_file())
    });
    if let Some(shipped) = shipped {
        return (shipped.into(), target);
    }
    if cfg!(target_os = "macos") {
        let args = ["-n", "-a", "GitXium", "--args"].map(OsString::from);
        return ("open".into(), args.into_iter().chain(target).collect());
    }
    ("gitxium-app".into(), target)
}

fn open_app(cli: &Cli, path: Option<&Path>) -> Outcome {
    let base = directory(cli);
    let target = path.map_or_else(|| base.clone(), |path| base.join(path));
    let target = dunce::canonicalize(&target).map_err(|_| {
        GitError::new(
            ErrorCode::NotFound,
            format!("folder not found: {}", target.display()),
        )
    })?;
    start_app(
        vec![target.clone().into()],
        json!({ "path": target }),
        cli.dry_run,
    )
}

/// Starts the desktop app with these arguments; `data` is what the reply tells about them.
pub fn start_app(target: Vec<OsString>, mut data: Value, dry_run: bool) -> Outcome {
    let names: Vec<_> = target.iter().map(|arg| arg.to_string_lossy()).collect();
    let text = format!("Opening {}\n", names.join(" "));
    let (program, args) = app_command(target);
    data["program"] = program.to_string_lossy().into();
    data["args"] = args.iter().map(|arg| arg.to_string_lossy()).collect();
    data["dry_run"] = dry_run.into();
    if !dry_run {
        let mut process = Process::new(&program);
        process
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let missing = || {
            GitError::new(ErrorCode::NotFound, "the GitXium desktop app was not found")
                .with_hint("Install GitXium, or set GITXIUM_APP to the path of the app binary.")
        };
        if program == "open" {
            // `open` exits at once and reports a missing application through its status
            if !process.status().map_err(|_| missing())?.success() {
                return Err(missing().into());
            }
        } else {
            process.spawn().map_err(|_| missing())?;
        }
    }
    Ok(Reply { data, text })
}
