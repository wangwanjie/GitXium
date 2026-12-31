//! Submodules, large files kept by Git LFS, partial checkouts, and tidying up the object store.

use std::fmt::Write as _;

use clap::Subcommand;
use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    fingerprint::Watch,
    lfs::LfsLock,
    maintenance::MaintenanceTask,
    model::{DiffSource, Risk},
    remote::Progress,
    runner::Cancel,
    submodule::{NewSubmodule, SubmoduleEdit, SubmoduleRemoval, SubmoduleState},
};
use serde_json::{Value, json};

use crate::{
    args::Cli,
    commands::{Outcome, change, reply},
    ops::{Bound, Operation, Preview, check_path},
    step::Step,
};

#[derive(Debug, Subcommand)]
pub enum SubmoduleCommand {
    /// Submodules with the recorded and the checked out commit.
    List,
    /// Take over the addresses from .gitmodules, so that `update` downloads them; all without paths.
    Init { paths: Vec<String> },
    /// Download what is missing and check out the recorded commits, also inside submodules; all without paths.
    Update {
        paths: Vec<String>,
        /// Go to the latest commit of the followed branch instead, which then differs from what is recorded.
        #[arg(long)]
        latest: bool,
    },
    /// Ask the remotes for new commits without checking anything out; all downloaded ones without paths.
    Fetch { paths: Vec<String> },
    /// Download a repository into a folder and stage it as a submodule.
    Add {
        /// Saved in .gitmodules for everyone. May be relative, such as ../library.git.
        url: String,
        /// Folder below the repository root; named after the address when left out.
        path: Option<String>,
        /// Follow this branch instead of the default one.
        #[arg(short, long)]
        branch: Option<String>,
    },
    /// Change the address or the followed branch.
    Edit {
        path: String,
        #[arg(long)]
        url: Option<String>,
        /// Follow this branch; `.` stands for the one checked out here.
        #[arg(long, conflicts_with = "default_branch")]
        branch: Option<String>,
        /// Follow the default branch of the remote again.
        #[arg(long)]
        default_branch: bool,
    },
    /// Take a submodule out of this repository. Its downloaded repository is kept for undo.
    Remove {
        path: String,
        /// Also delete the downloaded repository; undo then needs a download.
        #[arg(long)]
        purge: bool,
        /// Agree to lose uncommitted changes, and with --purge commits and stashes nobody else has.
        #[arg(long)]
        discard: bool,
    },
    /// Remove the files of a submodule, but leave it in this repository.
    Deinit {
        path: String,
        /// Agree to lose uncommitted changes.
        #[arg(long)]
        discard: bool,
    },
    /// Take over changed addresses from .gitmodules; all without paths.
    Sync { paths: Vec<String> },
    /// Commits between the recorded and the checked out version of one submodule.
    Commits {
        path: String,
        /// Compare what is staged with the last commit instead.
        #[arg(long)]
        staged: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum LfsCommand {
    /// Hand files matching these patterns to LFS from now on.
    Track {
        #[arg(required = true)]
        patterns: Vec<String>,
        /// Files must be locked before they can be edited.
        #[arg(long)]
        lockable: bool,
    },
    /// Stop handing files matching these patterns to LFS.
    Untrack {
        #[arg(required = true)]
        patterns: Vec<String>,
    },
    /// Download missing content; everything the current version needs without paths.
    Pull { paths: Vec<String> },
    /// Ask the server who has locked what.
    Locks,
    /// Lock a file on the server, for everyone.
    Lock { path: String },
    /// Give a file back on the server.
    Unlock {
        path: String,
        /// Break the lock of somebody else; needs --yes.
        #[arg(short, long)]
        force: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SparseCommand {
    /// Which folders are checked out, and which there are to choose from.
    Show {
        /// List the folders in this one instead of the topmost ones.
        #[arg(long, value_name = "FOLDER", default_value = "")]
        within: String,
    },
    /// Keep only these folders on disk, and the files directly above them.
    Set {
        #[arg(required = true)]
        folders: Vec<String>,
    },
    /// Bring back all files.
    Disable,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Task {
    /// Everything below, and remove what nothing has led to for two weeks.
    Gc,
    /// Put all objects into one pack.
    Repack,
    /// Speed up walking the history.
    CommitGraph,
    /// Put branches and tags into one file.
    PackRefs,
}

impl From<Task> for MaintenanceTask {
    fn from(task: Task) -> Self {
        match task {
            Task::Gc => Self::CollectGarbage,
            Task::Repack => Self::Repack,
            Task::CommitGraph => Self::CommitGraph,
            Task::PackRefs => Self::PackRefs,
        }
    }
}

#[derive(Debug)]
pub enum ModuleChange {
    Init(Vec<String>),
    Update {
        paths: Vec<String>,
        latest: bool,
    },
    Fetch(Vec<String>),
    Sync(Vec<String>),
    /// With the commit that was found, so that a plan stands for it.
    Add(NewSubmodule),
    Edit {
        path: String,
        edit: SubmoduleEdit,
    },
    /// With what would be lost, so that a plan stands for it.
    Remove {
        removal: SubmoduleRemoval,
        purge: bool,
        discard: bool,
    },
    Deinit {
        removal: SubmoduleRemoval,
        discard: bool,
    },
}

/// Asks the remote what adding would bring.
pub fn addition(repo: &Repository, mut new: NewSubmodule, cancel: &Cancel) -> Result<Operation> {
    new.commit = Some(repo.inspect_submodule(&new, cancel)?.commit);
    Ok(ModuleChange::Add(new).into())
}

/// Finds out what would be lost. Work that nobody agreed to lose rules it out.
pub fn removal(repo: &Repository, path: &str, purge: bool, discard: bool) -> Result<Operation> {
    let removal = repo.inspect_submodule_removal(path)?;
    removal.check(purge, discard)?;
    let step = ModuleChange::Remove {
        removal,
        purge,
        discard,
    };
    Ok(step.into())
}

pub fn deinit(repo: &Repository, path: &str, discard: bool) -> Result<Operation> {
    let removal = repo.inspect_submodule_removal(path)?;
    removal.check(false, discard)?;
    Ok(ModuleChange::Deinit { removal, discard }.into())
}

#[derive(Debug)]
pub enum LfsChange {
    Track {
        patterns: Vec<String>,
        lockable: bool,
    },
    Untrack(Vec<String>),
    Pull(Vec<String>),
    Lock(String),
    Unlock {
        lock: LfsLock,
        /// It belongs to somebody else, or the server does not say whose it is.
        breaks: bool,
    },
}

#[derive(Debug)]
pub enum StoreChange {
    SparseSet(Vec<String>),
    SparseOff,
    Unshallow { remote: String },
    Maintain(MaintenanceTask),
}

/// Unknown paths would otherwise be passed over in silence.
fn known_modules(repo: &Repository, paths: &[String]) -> Result<()> {
    let modules = repo.submodules()?;
    if modules.is_empty() {
        return Err(GitError::new(
            ErrorCode::NotFound,
            "this repository has no submodules",
        ));
    }
    for path in paths {
        check_path(path)?;
        let path = path.trim_end_matches('/');
        if !modules.iter().any(|module| module.path == path) {
            return Err(
                GitError::new(ErrorCode::NotFound, format!("no submodule at {path}"))
                    .with_hint("List the submodules to see their paths."),
            );
        }
    }
    Ok(())
}

fn all_or(names: &[String], all: &str) -> String {
    if names.is_empty() {
        all.to_owned()
    } else {
        names.join(", ")
    }
}

impl ModuleChange {
    /// Those it is about; none means all of them.
    fn paths(&self) -> &[String] {
        match self {
            Self::Init(paths) | Self::Update { paths, .. } | Self::Fetch(paths) | Self::Sync(paths) => paths,
            Self::Edit { path, .. } => std::slice::from_ref(path),
            Self::Remove { removal, .. } | Self::Deinit { removal, .. } => {
                std::slice::from_ref(&removal.path)
            }
            Self::Add(new) => new.path.as_slice(),
        }
    }
}

fn describe_loss(removal: &SubmoduleRemoval, purge: bool, preview: &mut Preview) {
    if removal.changed > 0 {
        preview.notes.push(format!(
            "{} files with uncommitted changes go away.",
            removal.changed
        ));
    }
    if !removal.ignored.is_empty() {
        preview.notes.push(format!(
            "Ignored files go away for good: {}.",
            removal.ignored.join(", ")
        ));
    }
    if purge && removal.unpushed + removal.stashes > 0 {
        preview.notes.push(format!(
            "{} commits and {} stashes that no remote has are deleted.",
            removal.unpushed, removal.stashes
        ));
    }
    preview.notes.push(
        if purge {
            "The downloaded repository is deleted. Undo restores the entry; its content has to be downloaded again."
        } else {
            "The downloaded repository is kept below the Git directory, so undo needs no download."
        }
        .into(),
    );
}

impl Step for ModuleChange {
    fn action(&self) -> &'static str {
        match self {
            Self::Init(_) => "submodule.init",
            Self::Update { latest: false, .. } => "submodule.update",
            Self::Update { latest: true, .. } => "submodule.update_latest",
            Self::Fetch(_) => "submodule.fetch",
            Self::Sync(_) => "submodule.sync",
            Self::Add(_) => "submodule.add",
            Self::Edit { .. } => "submodule.edit",
            Self::Remove { .. } => "submodule.remove",
            Self::Deinit { .. } => "submodule.deinit",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Add(new) => new
                .path
                .clone()
                .unwrap_or_else(|| gitxium_core::error::redact(&new.url)),
            _ => all_or(self.paths(), "all submodules"),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::Fetch(_) => Risk::Safe,
            Self::Remove { removal, purge, .. } if removal.is_final(*purge) => Risk::Danger,
            Self::Deinit { removal, .. } if removal.is_final(false) => Risk::Danger,
            _ => Risk::Caution,
        }
    }

    /// Undo does not reach into submodules.
    fn undoable(&self) -> bool {
        match self {
            Self::Init(_) | Self::Add(_) | Self::Edit { .. } => true,
            Self::Remove { .. } | Self::Deinit { .. } => self.risk() != Risk::Danger,
            Self::Update { .. } | Self::Fetch(_) | Self::Sync(_) => false,
        }
    }

    fn watched(&self) -> Vec<Watch> {
        vec![
            Watch::Index(self.paths().to_vec()),
            Watch::Index(vec![".gitmodules".into()]),
            Watch::Files(vec![".gitmodules".into()]),
        ]
    }

    fn preview(&self, repo: &Repository, cancel: &Cancel, preview: &mut Preview) -> Result<()> {
        if let Self::Add(new) = self {
            let plan = repo.inspect_submodule(new, cancel)?;
            preview.summary = format!(
                "add {} at commit {} as the submodule {}",
                plan.url, plan.commit, plan.path
            );
            if plan.reuses {
                preview
                    .notes
                    .push("An earlier download from this address is still there and is used again.".into());
            }
            preview
                .notes
                .push("Its entry and .gitmodules are staged, not committed. Undo leaves the download below the Git directory.".into());
            preview.details = Some(json!({ "addition": plan }));
            return Ok(());
        }
        let paths = self.paths();
        known_modules(repo, paths)?;
        let mut modules = repo.submodules()?;
        modules.retain(|module| {
            paths.is_empty() || paths.iter().any(|path| path.trim_end_matches('/') == module.path)
        });
        let count = modules.len();
        preview.summary = match self {
            Self::Init(_) => format!("register the addresses of {count} submodule(s)"),
            Self::Sync(_) => format!("take over the addresses of {count} submodule(s) from .gitmodules"),
            Self::Fetch(_) => {
                modules.retain(|module| module.is_downloaded());
                format!(
                    "ask the remotes of {} submodule(s) for new commits",
                    modules.len()
                )
            }
            Self::Update { latest, .. } => {
                if !latest {
                    modules.retain(|module| module.state != SubmoduleState::UpToDate);
                }
                preview
                    .notes
                    .push("Missing commits are downloaded, also of submodules inside. Undo does not reach into submodules.".into());
                if modules.iter().any(|module| module.dirty) {
                    preview
                        .notes
                        .push("A submodule with uncommitted changes that has to move rules this out.".into());
                }
                let count = modules.len();
                if *latest {
                    format!("check out the latest commit of the followed branch in {count} submodule(s)")
                } else {
                    format!("check out the recorded commit in {count} submodule(s)")
                }
            }
            Self::Edit { edit, .. } => {
                let url = edit.url.as_deref().map(gitxium_core::error::redact);
                let branch = edit.branch.as_ref();
                let branch = branch.map(|branch| branch.as_deref().unwrap_or("the default branch"));
                let parts = [
                    url.map(|url| format!("use the address {url}")),
                    branch.map(|branch| format!("follow {branch}")),
                ];
                parts.into_iter().flatten().collect::<Vec<_>>().join(" and ")
            }
            Self::Remove { removal, purge, .. } => {
                describe_loss(removal, *purge, preview);
                format!("remove the submodule {}", removal.path)
            }
            Self::Deinit { removal, .. } => {
                describe_loss(removal, false, preview);
                format!("remove the files of the submodule {}", removal.path)
            }
            Self::Add(_) => String::new(),
        };
        let mut details = json!({ "submodules": modules });
        if let Self::Remove { removal, .. } | Self::Deinit { removal, .. } = self {
            details["removal"] = json!(removal);
        }
        preview.details = Some(details);
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        if !matches!(self, Self::Add(_)) {
            known_modules(repo, self.paths())?;
        }
        match self {
            Self::Init(paths) => repo.init_submodules(paths)?,
            Self::Update { paths, latest: false } => repo.update_submodules(paths, cancel, on_progress)?,
            Self::Update { paths, latest: true } => {
                repo.update_submodules_to_latest(paths, cancel, on_progress)?;
            }
            Self::Fetch(paths) => repo.fetch_submodules(paths, cancel, on_progress)?,
            Self::Sync(paths) => repo.sync_submodules(paths)?,
            Self::Add(new) => drop(repo.add_submodule(new, cancel, on_progress)?),
            Self::Edit { path, edit } => repo.edit_submodule(path, edit)?,
            Self::Remove {
                removal,
                purge,
                discard,
            } => repo.remove_submodule(&removal.path, *purge, *discard)?,
            Self::Deinit { removal, discard } => repo.deinit_submodule(&removal.path, *discard)?,
        }
        Ok(json!({ "submodules": repo.submodules()? }))
    }
}

/// What a new pointer of a submodule brings: from the last recorded commit to the one checked out or staged.
pub fn module_commits(repo: &Repository, path: &str, staged: bool) -> Result<Value> {
    known_modules(repo, std::slice::from_ref(&path.to_owned()))?;
    let source = if staged {
        DiffSource::Staged
    } else {
        DiffSource::Unstaged
    };
    let path = path.trim_end_matches('/');
    let [from, to] = repo.submodule_pointers(&source, path)?;
    let commits = repo.submodule_commits(path, from.as_deref(), to.as_deref())?;
    Ok(json!({ "path": path, "from": from, "to": to, "commits": commits }))
}

/// Finds the lock of a file on the server. One of somebody else is only broken when that was asked for.
pub fn unlock(repo: &Repository, path: &str, force: bool, cancel: &Cancel) -> Result<Operation> {
    check_path(path)?;
    let lock = repo
        .lfs_locks(cancel)?
        .into_iter()
        .find(|lock| lock.path == path)
        .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("{path} is not locked")))?;
    let breaks = lock.ours != Some(true);
    if breaks && !force {
        return Err(GitError::new(
            ErrorCode::ConfirmationRequired,
            format!("{path} is locked by {}", lock.owner),
        )
        .with_hint("Ask them to give it back. Breaking the lock needs force, and they are not told."));
    }
    Ok(LfsChange::Unlock { lock, breaks }.into())
}

impl Step for LfsChange {
    fn action(&self) -> &'static str {
        match self {
            Self::Track { .. } => "lfs.track",
            Self::Untrack(_) => "lfs.untrack",
            Self::Pull(_) => "lfs.pull",
            Self::Lock(_) => "lfs.lock",
            Self::Unlock { .. } => "lfs.unlock",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Track { patterns, .. } | Self::Untrack(patterns) => patterns.join(", "),
            Self::Pull(paths) => all_or(paths, "all missing files"),
            Self::Lock(path) => path.clone(),
            Self::Unlock { lock, .. } => lock.path.clone(),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::Unlock { breaks: true, .. } => Risk::Danger,
            _ => Risk::Caution,
        }
    }

    fn undoable(&self) -> bool {
        matches!(self, Self::Track { .. } | Self::Untrack(_))
    }

    /// Locks are kept by the server, for everyone.
    fn writes_remote(&self) -> bool {
        matches!(self, Self::Lock(_) | Self::Unlock { .. })
    }

    fn watched(&self) -> Vec<Watch> {
        match self {
            Self::Track { .. } | Self::Untrack(_) => vec![
                Watch::Index(vec![".gitattributes".into()]),
                Watch::Files(vec![".gitattributes".into()]),
            ],
            Self::Pull(_) => vec![Watch::Head, Watch::Remotes],
            Self::Lock(_) | Self::Unlock { .. } => vec![Watch::Remotes],
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::Pull(paths) => paths.iter().try_for_each(|path| check_path(path)),
            Self::Lock(path) => check_path(path),
            _ => Ok(()),
        }
    }

    fn preview(&self, repo: &Repository, cancel: &Cancel, preview: &mut Preview) -> Result<()> {
        let overview = repo.lfs_overview(cancel)?;
        if overview.program.is_none() {
            preview
                .notes
                .push("The git-lfs program is not installed, which rules this out.".into());
        }
        preview.summary = match self {
            Self::Track { patterns, .. } => {
                preview
                    .notes
                    .push("Changes .gitattributes. Versions that exist already are not rewritten.".into());
                format!("hand {} to Git LFS from now on", patterns.join(", "))
            }
            Self::Untrack(patterns) => {
                preview
                    .notes
                    .push("Changes .gitattributes; only rules in the topmost one can go this way.".into());
                format!("stop handing {} to Git LFS", patterns.join(", "))
            }
            Self::Pull(_) => {
                let missing: Vec<_> = overview.missing().collect();
                let size: u64 = missing.iter().map(|file| file.size).sum();
                format!(
                    "download missing content; {} file(s) with {size} bytes are missing here",
                    missing.len()
                )
            }
            Self::Lock(path) => {
                preview
                    .notes
                    .push("Takes effect on the server at once, for everyone.".into());
                format!("lock {path} on the server")
            }
            Self::Unlock { lock, breaks } => {
                preview.remote_queries.push("git lfs locks --verify".into());
                preview.details = Some(json!({ "lock": lock }));
                if *breaks {
                    preview
                        .notes
                        .push("They are not told, and may lose work that cannot be merged.".into());
                    format!("break the lock {} has on {}", lock.owner, lock.path)
                } else {
                    format!("give {} back", lock.path)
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
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match self {
            Self::Track { patterns, lockable } => repo.lfs_track(patterns, *lockable)?,
            Self::Untrack(patterns) => repo.lfs_untrack(patterns)?,
            Self::Pull(paths) => repo.lfs_pull(paths, cancel, on_progress)?,
            Self::Lock(path) => repo.lfs_lock(path, cancel)?,
            Self::Unlock { lock, breaks } => repo.lfs_unlock(&lock.id, *breaks, cancel)?,
        }
        Ok(Value::Null)
    }

    fn next_step(&self) -> Option<&'static str> {
        match self {
            Self::Track { .. } | Self::Untrack(_) => {
                Some("Commit .gitattributes when the user wants it, so that it applies to everyone.")
            }
            _ => None,
        }
    }
}

/// Which folders are on disk, how large the object store is, and whether history is missing.
pub fn storage(repo: &Repository, within: &str) -> Result<Value> {
    Ok(json!({
        "sparse": repo.sparse_checkout()?,
        "folders_in": within,
        "folders": repo.folders_in(within)?,
        "shallow": repo.is_shallow()?,
        "objects": repo.object_store()?,
    }))
}

/// Downloads the history a limited clone left out. The remote may be left open when there is only one.
pub fn unshallow(repo: &Repository, remote: Option<String>) -> Result<Operation> {
    let remote = match remote {
        Some(remote) => remote,
        None => match repo.remotes()?.as_slice() {
            [only] => only.name.clone(),
            [] => return Err(GitError::new(ErrorCode::NotFound, "there is no remote to ask")),
            _ => return Err(GitError::invalid("there are several remotes; name one")),
        },
    };
    crate::ops::check_name(&remote)?;
    if !repo.is_shallow()? {
        return Err(GitError::invalid("the history is already complete"));
    }
    Ok(StoreChange::Unshallow { remote }.into())
}

impl Step for StoreChange {
    fn action(&self) -> &'static str {
        match self {
            Self::SparseSet(_) => "sparse.set",
            Self::SparseOff => "sparse.disable",
            Self::Unshallow { .. } => "fetch.unshallow",
            Self::Maintain(MaintenanceTask::CollectGarbage) => "maintenance.gc",
            Self::Maintain(MaintenanceTask::Repack) => "maintenance.repack",
            Self::Maintain(MaintenanceTask::CommitGraph) => "maintenance.commit_graph",
            Self::Maintain(MaintenanceTask::PackRefs) => "maintenance.pack_refs",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::SparseSet(folders) => folders.join(", "),
            Self::Unshallow { remote } => remote.clone(),
            Self::SparseOff | Self::Maintain(_) => String::new(),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::Unshallow { .. } => Risk::Safe,
            _ => Risk::Caution,
        }
    }

    fn undoable(&self) -> bool {
        matches!(self, Self::SparseSet(_) | Self::SparseOff)
    }

    fn watched(&self) -> Vec<Watch> {
        match self {
            Self::SparseSet(_) | Self::SparseOff => {
                vec![
                    Watch::Head,
                    Watch::Index(vec![]),
                    Watch::Files(vec![]),
                    Watch::Ongoing,
                ]
            }
            Self::Unshallow { .. } => vec![Watch::Remotes],
            Self::Maintain(_) => vec![],
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        preview.summary = match self {
            Self::SparseSet(folders) => {
                preview.details = Some(json!({ "sparse": repo.sparse_checkout()? }));
                preview.notes.push(
                    "All other folders leave the disk but stay in the repository. Files with changes stay where they are.".into(),
                );
                format!("check out only {}", folders.join(", "))
            }
            Self::SparseOff => {
                let now = repo.sparse_checkout()?;
                if !now.enabled {
                    return Err(GitError::invalid("everything is checked out already"));
                }
                preview.details = Some(json!({ "sparse": now }));
                "bring back all files".into()
            }
            Self::Unshallow { remote } => format!("download the missing history from {remote}"),
            Self::Maintain(_) => {
                preview.details = Some(json!({ "objects": repo.object_store()? }));
                preview
                    .notes
                    .push("Branches, files and everything undo can go back to stay as they are.".into());
                self.action().replace("maintenance.", "tidy up: ")
            }
        };
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        _: &Bound,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match self {
            Self::SparseSet(folders) => {
                repo.set_sparse_folders(folders, cancel, on_progress)?;
                Ok(json!({ "sparse": repo.sparse_checkout()? }))
            }
            Self::SparseOff => {
                repo.disable_sparse(cancel, on_progress)?;
                Ok(json!({ "sparse": repo.sparse_checkout()? }))
            }
            Self::Unshallow { remote } => {
                repo.unshallow(remote, cancel, on_progress)?;
                Ok(Value::Null)
            }
            Self::Maintain(task) => Ok(json!({ "report": repo.maintain(*task, cancel, on_progress)? })),
        }
    }
}

pub fn submodule(cli: &Cli, repo: &Repository, command: Option<&SubmoduleCommand>) -> Outcome {
    let step = match command {
        None | Some(SubmoduleCommand::List) => {
            let modules = repo.submodules()?;
            let mut text = String::new();
            for module in &modules {
                let commit = module.recorded.as_deref().unwrap_or("-");
                let _ = writeln!(text, "{} {commit} {:?}", module.path, module.state);
            }
            return reply(&modules, text);
        }
        Some(SubmoduleCommand::Commits { path, staged }) => {
            let data = module_commits(repo, path, *staged)?;
            let text = format!("{data:#}\n");
            return reply(&data, text);
        }
        Some(SubmoduleCommand::Init { paths }) => ModuleChange::Init(paths.clone()),
        Some(SubmoduleCommand::Update { paths, latest }) => ModuleChange::Update {
            paths: paths.clone(),
            latest: *latest,
        },
        Some(SubmoduleCommand::Fetch { paths }) => ModuleChange::Fetch(paths.clone()),
        Some(SubmoduleCommand::Edit {
            path,
            url,
            branch,
            default_branch,
        }) => ModuleChange::Edit {
            path: path.clone(),
            edit: SubmoduleEdit {
                url: url.clone(),
                branch: branch.clone().map(Some).or(default_branch.then_some(None)),
            },
        },
        Some(SubmoduleCommand::Add { url, path, branch }) => {
            let new = NewSubmodule {
                url: url.clone(),
                path: path.clone(),
                branch: branch.clone(),
                commit: None,
            };
            return change(cli, repo, "submodule.add", || addition(repo, new, &Cancel::new()));
        }
        Some(SubmoduleCommand::Remove { path, purge, discard }) => {
            return change(cli, repo, "submodule.remove", || {
                removal(repo, path, *purge, *discard)
            });
        }
        Some(SubmoduleCommand::Deinit { path, discard }) => {
            return change(cli, repo, "submodule.deinit", || deinit(repo, path, *discard));
        }
        Some(SubmoduleCommand::Sync { paths }) => ModuleChange::Sync(paths.clone()),
    };
    change(cli, repo, step.action(), || Ok(step.into()))
}

pub fn lfs(cli: &Cli, repo: &Repository, command: Option<&LfsCommand>) -> Outcome {
    let step = match command {
        None => {
            let overview = repo.lfs_overview(&Cancel::new())?;
            let mut text = String::new();
            for file in &overview.files {
                let state = if file.downloaded { "here" } else { "missing" };
                let _ = writeln!(text, "{state} {} {}", file.size, file.path);
            }
            return reply(&overview, text);
        }
        Some(LfsCommand::Locks) => {
            let locks = repo.lfs_locks(&Cancel::new())?;
            let mut text = String::new();
            for lock in &locks {
                let _ = writeln!(text, "{} {} {}", lock.path, lock.owner, lock.locked_at);
            }
            return reply(&json!({ "locks": locks }), text);
        }
        Some(LfsCommand::Unlock { path, force }) => {
            return change(cli, repo, "lfs.unlock", || {
                unlock(repo, path, *force, &Cancel::new())
            });
        }
        Some(LfsCommand::Track { patterns, lockable }) => LfsChange::Track {
            patterns: patterns.clone(),
            lockable: *lockable,
        },
        Some(LfsCommand::Untrack { patterns }) => LfsChange::Untrack(patterns.clone()),
        Some(LfsCommand::Pull { paths }) => LfsChange::Pull(paths.clone()),
        Some(LfsCommand::Lock { path }) => LfsChange::Lock(path.clone()),
    };
    change(cli, repo, step.action(), || Ok(step.into()))
}

pub fn sparse(cli: &Cli, repo: &Repository, command: Option<&SparseCommand>) -> Outcome {
    let within = match command {
        Some(SparseCommand::Set { folders }) => {
            return change(cli, repo, "sparse.set", || {
                Ok(StoreChange::SparseSet(folders.clone()).into())
            });
        }
        Some(SparseCommand::Disable) => {
            return change(cli, repo, "sparse.disable", || Ok(StoreChange::SparseOff.into()));
        }
        Some(SparseCommand::Show { within }) => within.as_str(),
        None => "",
    };
    let (sparse, folders) = (repo.sparse_checkout()?, repo.folders_in(within)?);
    let mut text = match (sparse.enabled, sparse.by_folder) {
        (false, _) => "Everything is checked out\n".to_owned(),
        (true, true) => format!("Checked out: {}\n", sparse.folders.join(", ")),
        (true, false) => format!("Patterns: {}\n", sparse.folders.join(", ")),
    };
    for folder in &folders {
        let _ = writeln!(text, "  {folder}");
    }
    reply(&json!({ "sparse": sparse, "folders": folders }), text)
}

pub fn maintenance(cli: &Cli, repo: &Repository, task: Option<Task>) -> Outcome {
    let Some(task) = task else {
        let store = repo.object_store()?;
        let text = format!(
            "{} loose, {} packed in {} pack(s), {} bytes\n",
            store.loose,
            store.packed,
            store.packs,
            store.size()
        );
        return reply(&json!({ "objects": store, "shallow": repo.is_shallow()? }), text);
    };
    let step = StoreChange::Maintain(task.into());
    change(cli, repo, step.action(), || Ok(step.into()))
}
