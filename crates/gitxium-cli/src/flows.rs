//! Git Flow, and the search for the commit that broke something.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    bisect::{BisectPlan, BisectVerdict},
    fingerprint::Watch,
    flow::{FinishOptions, FinishPlan, FlowConfig, FlowKind},
    model::{RefKind, Risk},
    remote::Progress,
    runner::Cancel,
};
use serde_json::{Value, json};

use crate::{
    args::Cli,
    commands::{Outcome, absolute, change, reply},
    ops::{Bound, Operation, Preview, check_name},
    output,
    step::{Moves, Step},
};

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Kind {
    Feature,
    Bugfix,
    Release,
    Hotfix,
}

impl From<Kind> for FlowKind {
    fn from(kind: Kind) -> Self {
        match kind {
            Kind::Feature => Self::Feature,
            Kind::Bugfix => Self::Bugfix,
            Kind::Release => Self::Release,
            Kind::Hotfix => Self::Hotfix,
        }
    }
}

/// Names to change; everything left out keeps its value, or gets the usual one.
#[derive(Debug, Clone, Default, Args)]
pub struct FlowNames {
    #[arg(long, value_name = "BRANCH")]
    pub main: Option<String>,
    #[arg(long, value_name = "BRANCH")]
    pub develop: Option<String>,
    #[arg(long, value_name = "PREFIX")]
    pub feature: Option<String>,
    #[arg(long, value_name = "PREFIX")]
    pub bugfix: Option<String>,
    #[arg(long, value_name = "PREFIX")]
    pub release: Option<String>,
    #[arg(long, value_name = "PREFIX")]
    pub hotfix: Option<String>,
    /// Put before the version to name its tag.
    #[arg(long, value_name = "PREFIX")]
    pub version_tag: Option<String>,
}

#[derive(Debug, Clone, Subcommand)]
pub enum FlowCommand {
    /// The settings and a finish that waits to be continued.
    Status,
    /// Save the names and create the development branch if there is none.
    Init(FlowNames),
    /// Create a branch of this kind and switch to it.
    Start { kind: Kind, name: String },
    /// Merge a branch where it belongs, tag a version, and delete the branch. Nothing is pushed.
    Finish {
        /// Full name; the current branch by default.
        branch: Option<String>,
        /// Message of the tag; its name by default.
        #[arg(short, long)]
        message: Option<String>,
        #[arg(long)]
        keep_branch: bool,
    },
    /// Go on after the conflicts have been resolved.
    Continue,
    /// Take back everything that finishing has done so far.
    Abort,
}

#[derive(Debug, Subcommand)]
pub enum BisectCommand {
    /// Searches in progress.
    Status,
    /// Search between a good version and a later bad one, in a new folder next to the repository.
    Start {
        good: String,
        #[arg(default_value = "HEAD")]
        bad: String,
    },
    /// The version being tested works.
    Good(Tested),
    /// The version being tested is broken.
    Bad(Tested),
    /// The version being tested cannot be tested.
    Skip(Tested),
    /// Take back the latest verdict.
    UndoMark {
        /// Folder of the search; may be left out when there is only one.
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// End a search and remove the folder that was made for it.
    End {
        #[arg(long)]
        path: Option<PathBuf>,
        /// Even when files were changed in that folder.
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Debug, Args)]
pub struct Tested {
    /// The version the verdict is about; refused when another one is checked out by now.
    #[arg(long, value_name = "ID")]
    pub commit: Option<String>,
    /// Folder of the search; may be left out when there is only one.
    #[arg(long)]
    pub path: Option<PathBuf>,
}

#[derive(Debug)]
pub enum FlowChange {
    Init(FlowConfig),
    Start {
        kind: FlowKind,
        name: String,
        branch: String,
        base: String,
    },
    Finish {
        plan: FinishPlan,
        options: FinishOptions,
    },
    Continue {
        branch: String,
        moved: Vec<String>,
    },
    Abort {
        branch: String,
        moved: Vec<String>,
    },
}

fn has_branch(repo: &Repository, name: &str) -> Result<bool> {
    let refs = repo.refs()?;
    Ok(refs
        .iter()
        .any(|info| info.kind == RefKind::LocalBranch && info.name == name))
}

fn flow_config(repo: &Repository) -> Result<FlowConfig> {
    repo.flow_config()?.ok_or_else(|| {
        GitError::new(ErrorCode::NotFound, "Git Flow is not set up in this repository")
            .with_hint("Initialize it first; that only saves names and creates the development branch.")
    })
}

pub fn flow_status(repo: &Repository) -> Result<Value> {
    Ok(json!({ "config": repo.flow_config()?, "pending": repo.flow_pending()? }))
}

pub fn flow_init(repo: &Repository, names: FlowNames) -> Result<Operation> {
    let mut config = match repo.flow_config()? {
        Some(config) => config,
        None => {
            let mut config = FlowConfig::default();
            if !has_branch(repo, "main")? && has_branch(repo, "master")? {
                config.main = "master".into();
            }
            config
        }
    };
    for (field, given) in [
        (&mut config.main, names.main),
        (&mut config.develop, names.develop),
        (&mut config.feature, names.feature),
        (&mut config.bugfix, names.bugfix),
        (&mut config.release, names.release),
        (&mut config.hotfix, names.hotfix),
        (&mut config.version_tag, names.version_tag),
    ] {
        if let Some(given) = given {
            *field = given;
        }
    }
    Ok(FlowChange::Init(config).into())
}

pub fn flow_start(repo: &Repository, kind: FlowKind, name: &str) -> Result<Operation> {
    let config = flow_config(repo)?;
    let base = if kind == FlowKind::Hotfix {
        &config.main
    } else {
        &config.develop
    };
    Ok(FlowChange::Start {
        kind,
        name: name.to_owned(),
        branch: format!("{}{name}", config.prefix(kind)),
        base: base.clone(),
    }
    .into())
}

pub fn flow_finish(
    repo: &Repository,
    branch: Option<String>,
    message: Option<String>,
    keep_branch: bool,
) -> Result<Operation> {
    let branch = match branch {
        Some(branch) => branch,
        None => repo
            .status()?
            .branch
            .ok_or_else(|| GitError::invalid("no branch is checked out; name the one to finish"))?,
    };
    let plan = repo.flow_finish_plan(&branch)?;
    if message.is_some() && plan.tag.is_none() {
        return Err(GitError::invalid(
            "only releases and hotfixes get a tag that could have a message",
        ));
    }
    let options = FinishOptions { message, keep_branch };
    Ok(FlowChange::Finish { plan, options }.into())
}

/// Goes on with an unfinished finish, or takes it back.
pub fn flow_resume(repo: &Repository, abort: bool) -> Result<Operation> {
    let pending = repo.flow_pending()?.ok_or_else(|| {
        GitError::new(ErrorCode::NotFound, "no branch is being finished")
            .with_hint("It may have been completed or taken back already.")
    })?;
    let config = flow_config(repo)?;
    let mut moved = vec![config.develop, pending.branch.clone()];
    if pending.kind.is_published() {
        moved.push(config.main);
    }
    let branch = pending.branch;
    Ok(if abort {
        FlowChange::Abort { branch, moved }.into()
    } else {
        FlowChange::Continue { branch, moved }.into()
    })
}

impl Step for FlowChange {
    fn action(&self) -> &'static str {
        match self {
            Self::Init(_) => "flow.init",
            Self::Start { .. } => "flow.start",
            Self::Finish { .. } => "flow.finish",
            Self::Continue { .. } => "flow.continue",
            Self::Abort { .. } => "flow.abort",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Init(config) => config.develop.clone(),
            Self::Start { branch, .. } | Self::Continue { branch, .. } | Self::Abort { branch, .. } => {
                branch.clone()
            }
            Self::Finish { plan, .. } => plan.branch.clone(),
        }
    }

    fn risk(&self) -> Risk {
        Risk::Caution
    }

    fn watched(&self) -> Vec<Watch> {
        let mut watched = vec![Watch::Head, Watch::Branches, Watch::Ongoing];
        if !matches!(self, Self::Init(_)) {
            watched.extend([Watch::Index(vec![]), Watch::Files(vec![])]);
        }
        watched
    }

    fn moves(&self) -> Moves {
        match self {
            Self::Init(config) => Moves::names([config.develop.clone()]),
            Self::Start { branch, .. } => Moves::names([branch.clone()]),
            Self::Finish { plan, options } => {
                let deleted = (!options.keep_branch).then(|| plan.branch.clone());
                Moves::names(plan.targets.iter().cloned().chain(deleted))
            }
            Self::Continue { moved, .. } | Self::Abort { moved, .. } => Moves::names(moved.clone()),
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        preview.summary = match self {
            Self::Init(config) => {
                preview.details = Some(json!({ "config": config }));
                if !has_branch(repo, &config.main)? {
                    return Err(GitError::new(
                        ErrorCode::NotFound,
                        format!("there is no branch named {}", config.main),
                    )
                    .with_hint("Name an existing branch as the main one, or make the first commit."));
                }
                if has_branch(repo, &config.develop)? {
                    "save the names for Git Flow".into()
                } else {
                    format!("save the names for Git Flow and create {}", config.develop)
                }
            }
            Self::Start { branch, base, .. } => format!("create {branch} from {base} and switch to it"),
            Self::Finish { plan, options } => {
                preview.details = Some(json!({ "finish": plan }));
                preview.notes.push(
                    "Conflicts are not predicted. If there are any it stops, and can be continued or aborted."
                        .into(),
                );
                preview
                    .notes
                    .push("Everything stays on this computer; nothing is pushed.".into());
                let mut text = format!(
                    "merge {} commit(s) of {} into {}",
                    plan.commits,
                    plan.branch,
                    plan.targets.join(" and ")
                );
                if let Some(tag) = &plan.tag {
                    text.push_str(&format!(", tag {tag}"));
                }
                if !options.keep_branch {
                    text.push_str(", and delete the branch");
                }
                text
            }
            Self::Continue { branch, .. } => {
                preview.details = Some(json!({ "pending": repo.flow_pending()? }));
                format!("go on finishing {branch}")
            }
            Self::Abort { branch, .. } => {
                preview.details = Some(json!({ "pending": repo.flow_pending()? }));
                format!("take back everything that finishing {branch} has done")
            }
        };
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
            Self::Init(config) => repo.flow_init(config)?,
            Self::Start { kind, name, .. } => repo.flow_start(*kind, name)?,
            Self::Finish { plan, options } => {
                repo.flow_finish(&plan.branch, options)?;
                return Ok(json!({ "finish": plan }));
            }
            Self::Continue { .. } => repo.flow_continue()?,
            Self::Abort { .. } => repo.flow_abort()?,
        }
        Ok(Value::Null)
    }

    fn next_step(&self) -> Option<&'static str> {
        match self {
            Self::Finish { .. } | Self::Continue { .. } => Some(
                "Run the project's tests. The branches and the tag are not pushed; push them only when the user wants it.",
            ),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum BisectChange {
    Start(BisectPlan),
    Mark {
        path: PathBuf,
        commit: String,
        verdict: BisectVerdict,
    },
    UndoMark {
        path: PathBuf,
    },
    End {
        path: PathBuf,
        force: bool,
        /// The folder goes away with the search.
        own: bool,
    },
}

pub fn bisect_status(repo: &Repository) -> Result<Value> {
    Ok(json!({ "searches": repo.bisects()? }))
}

/// The search in this folder, or the only one there is.
fn search_at(repo: &Repository, path: Option<PathBuf>) -> Result<gitxium_core::bisect::BisectSession> {
    let mut searches = repo.bisects()?;
    if let Some(path) = &path {
        searches.retain(|search| crate::ops::same_path(&search.path, path));
    }
    match searches.len() {
        0 => Err(
            GitError::new(ErrorCode::NotFound, "no search is in progress there")
                .with_hint("Start one with a good and a bad version."),
        ),
        1 => Ok(searches.remove(0)),
        _ => Err(GitError::invalid(
            "several searches are in progress; name the folder of one",
        )),
    }
}

pub fn bisect_mark(
    repo: &Repository,
    path: Option<PathBuf>,
    commit: Option<String>,
    verdict: BisectVerdict,
) -> Result<Operation> {
    let search = search_at(repo, path)?;
    let commit = match (commit, search.current) {
        // Core compares it with what is checked out, by its full ID
        (Some(commit), _) => repo.resolve(&commit)?,
        (None, Some(current)) if search.outcome.is_none() => current.id,
        _ => return Err(GitError::invalid("there is no version left to test")),
    };
    Ok(BisectChange::Mark {
        path: search.path,
        commit,
        verdict,
    }
    .into())
}

pub fn bisect_undo(repo: &Repository, path: Option<PathBuf>) -> Result<Operation> {
    let path = search_at(repo, path)?.path;
    Ok(BisectChange::UndoMark { path }.into())
}

pub fn bisect_end(repo: &Repository, path: Option<PathBuf>, force: bool) -> Result<Operation> {
    let search = search_at(repo, path)?;
    Ok(BisectChange::End {
        path: search.path,
        force,
        own: search.own,
    }
    .into())
}

impl BisectChange {
    pub fn path(&self) -> &Path {
        match self {
            Self::Start(plan) => &plan.path,
            Self::Mark { path, .. } | Self::UndoMark { path } | Self::End { path, .. } => path,
        }
    }
}

impl Step for BisectChange {
    fn action(&self) -> &'static str {
        match self {
            Self::Start(_) => "bisect.start",
            Self::Mark { .. } => "bisect.mark",
            Self::UndoMark { .. } => "undo",
            Self::End { .. } => "bisect.end",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Start(plan) => {
                format!(
                    "{}..{}",
                    output::short(&plan.good.id),
                    output::short(&plan.bad.id)
                )
            }
            Self::Mark { commit, verdict, .. } => {
                format!(
                    "{} {}",
                    json!(verdict).as_str().unwrap_or_default(),
                    output::short(commit)
                )
            }
            Self::UndoMark { path } | Self::End { path, .. } => path.display().to_string(),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::Start(_) => Risk::Safe,
            _ => Risk::Caution,
        }
    }

    fn watched(&self) -> Vec<Watch> {
        match self {
            Self::Start(plan) => vec![
                Watch::Revision(plan.good.id.clone()),
                Watch::Revision(plan.bad.id.clone()),
            ],
            _ => vec![Watch::Worktree(self.path().to_owned())],
        }
    }

    fn folders(&self) -> Vec<PathBuf> {
        vec![self.path().to_owned()]
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        preview.summary = match self {
            Self::Start(plan) => {
                preview.details = Some(json!({ "search": plan }));
                preview
                    .notes
                    .push("Your own folder, branch and files are not involved.".into());
                format!(
                    "search {} commit(s) in about {} step(s), in the new folder {}",
                    plan.commits,
                    plan.steps,
                    plan.path.display()
                )
            }
            Self::Mark { .. } => format!("record {} and check out the next version to test", self.target()),
            Self::UndoMark { .. } => "take back the latest verdict".into(),
            Self::End { path, own, .. } => {
                let changes = repo.bisect_changes(path)?;
                if changes > 0 {
                    preview.notes.push(format!(
                        "{changes} changed file(s) in that folder leave together with it, which needs force; undo brings them back."
                    ));
                }
                if *own {
                    format!("end the search and remove {}", path.display())
                } else {
                    format!("end the search in {} and go back to where it was", path.display())
                }
            }
        };
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        cancel: &Cancel,
        _: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match self {
            Self::Start(plan) => repo.start_bisect(plan, cancel)?,
            Self::Mark {
                path,
                commit,
                verdict,
            } => repo.mark_bisect(path, commit, *verdict)?,
            Self::UndoMark { path } => repo.undo_bisect_mark(path)?,
            Self::End { path, force, .. } => {
                repo.end_bisect(path, *force)?;
                return Ok(Value::Null);
            }
        }
        Ok(json!({ "search": search_at(repo, Some(self.path().to_owned()))? }))
    }

    fn next_step(&self) -> Option<&'static str> {
        match self {
            Self::End { .. } => None,
            _ => Some(
                "Test the version in the folder of the search and record what came out. With an outcome, tell the user and end the search.",
            ),
        }
    }
}

pub fn flow(cli: &Cli, repo: &Repository, command: Option<FlowCommand>) -> Outcome {
    match command {
        None | Some(FlowCommand::Status) => {
            let data = flow_status(repo)?;
            let text = format!("{data:#}\n");
            reply(&data, text)
        }
        Some(FlowCommand::Init(names)) => change(cli, repo, "flow.init", || flow_init(repo, names)),
        Some(FlowCommand::Start { kind, name }) => {
            change(cli, repo, "flow.start", || flow_start(repo, kind.into(), &name))
        }
        Some(FlowCommand::Finish {
            branch,
            message,
            keep_branch,
        }) => change(cli, repo, "flow.finish", || {
            flow_finish(repo, branch, message, keep_branch)
        }),
        Some(FlowCommand::Continue) => change(cli, repo, "flow.continue", || flow_resume(repo, false)),
        Some(FlowCommand::Abort) => change(cli, repo, "flow.abort", || flow_resume(repo, true)),
    }
}

pub fn bisect(cli: &Cli, repo: &Repository, command: Option<&BisectCommand>) -> Outcome {
    let folder = |path: &Option<PathBuf>| path.as_deref().map(|path| absolute(cli, path)).transpose();
    let mark = |tested: &Tested, verdict| {
        let path = folder(&tested.path)?;
        change(cli, repo, "bisect.mark", || {
            bisect_mark(repo, path, tested.commit.clone(), verdict)
        })
    };
    match command {
        None | Some(BisectCommand::Status) => {
            let data = bisect_status(repo)?;
            let text = format!("{data:#}\n");
            reply(&data, text)
        }
        Some(BisectCommand::Start { good, bad }) => change(cli, repo, "bisect.start", || {
            check_name(good)?;
            check_name(bad)?;
            Ok(BisectChange::Start(repo.inspect_bisect(good, bad)?).into())
        }),
        Some(BisectCommand::Good(tested)) => mark(tested, BisectVerdict::Good),
        Some(BisectCommand::Bad(tested)) => mark(tested, BisectVerdict::Bad),
        Some(BisectCommand::Skip(tested)) => mark(tested, BisectVerdict::Skip),
        Some(BisectCommand::UndoMark { path }) => {
            let path = folder(path)?;
            change(cli, repo, "undo", || bisect_undo(repo, path))
        }
        Some(BisectCommand::End { path, force }) => {
            let path = folder(path)?;
            change(cli, repo, "bisect.end", || bisect_end(repo, path, *force))
        }
    }
}
