//! Every mutation the command line and the MCP server offer, with its risk, preview and execution.
//! Keeping them in one place guarantees both entry points gate dangerous work identically.

use std::{
    path::{Component, Path, PathBuf},
    sync::Arc,
};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    branches::{BranchPull, BranchPullOptions},
    candidate::{Candidate, CandidateId, CandidateInfo, CommitScope},
    commit::CommitOptions,
    conflict::Resolution,
    fingerprint::Watch,
    handover::{Piece, Statement, TaskSource},
    history::HistoryQuery,
    impact::{Change, Impact},
    index::LineEdit,
    integrate::{Combined, MergeMode, RebaseStep},
    integration::{IntegrationPlan, RebaseOptions, Strategy},
    journal::{next_redo, next_undo},
    model::{DiffSource, FileChange, Hunk, JournalEntry, LineSelection, Ongoing, RefKind, Risk},
    patch::PatchFile,
    prediction::{Prediction, Unpredictable},
    publish::{PushEffect, PushPlan},
    remote::{FetchOptions, Progress, PullOptions, PushOptions},
    rewrite::RebasePlan,
    runner::Cancel,
    safety::{Finding, FindingKind},
    sequence::{ReplayAction, ReplayPlan},
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    blocks, branch_sync,
    branches::{self, Gone},
    missing, output,
    plan::Plan,
    rewriting,
    step::Step,
};

/// Commits listed in a preview; enough to recognize what is affected.
const PREVIEW_COMMITS: usize = 20;

#[derive(Debug, Clone)]
pub enum Operation {
    Stage {
        paths: Vec<String>,
    },
    Unstage {
        paths: Vec<String>,
    },
    Discard {
        paths: Vec<String>,
    },
    Commit {
        scope: CommitScope,
        message: String,
        options: CommitOptions,
        /// Only a person at the command line may set this; agents never can.
        allow_secrets: bool,
    },
    BranchCreate {
        name: String,
        start: Option<String>,
        switch: bool,
    },
    BranchRename {
        from: String,
        to: String,
    },
    BranchDelete {
        name: String,
        force: bool,
    },
    /// Deletes branches whose upstream is gone, as chosen when they were looked at.
    BranchDeleteGone {
        gone: Box<Gone>,
    },
    /// Fetches and moves several branches forward.
    BranchPull {
        options: BranchPullOptions,
    },
    BranchDeleteRemote {
        remote: String,
        branch: String,
    },
    Switch {
        name: String,
    },
    Detach {
        revision: String,
    },
    Fetch {
        options: FetchOptions,
    },
    Pull {
        options: PullOptions,
    },
    Push {
        options: PushOptions,
    },
    Merge {
        revision: String,
        mode: MergeMode,
    },
    Rebase {
        onto: String,
        options: RebaseOptions,
    },
    Continue,
    Skip,
    Abort,
    StashPush {
        message: Option<String>,
        include_untracked: bool,
    },
    StashApply {
        index: usize,
        pop: bool,
    },
    StashDrop {
        index: usize,
    },
    WorktreeAdd {
        path: PathBuf,
        branch: String,
        create: bool,
    },
    WorktreeRemove {
        path: PathBuf,
        force: bool,
    },
    Resolve {
        path: String,
        resolution: Resolution,
        /// The conflict version the resolution was made from.
        expected: Option<String>,
    },
    Checkpoint {
        name: String,
    },
    /// Leaves a statement about the work in this folder; nothing else changes.
    HandOver {
        statement: Statement,
    },
    Restore {
        id: String,
    },
    /// Stages or unstages blocks or lines of one file.
    EditLines {
        path: String,
        unstage: bool,
        selection: LineSelection,
        /// The blocks as they were when the choice was made.
        seen: Vec<Hunk>,
    },
    /// Brings back one file of a version, on disk or in the index.
    RestoreFile {
        change: Change,
    },
    TagCreate {
        name: String,
        /// The commit it points to, already looked up.
        target: String,
        message: Option<String>,
    },
    /// Changes, combines, reorders or drops the latest commits.
    Rewrite {
        plan: Box<RebasePlan>,
        steps: Vec<RebaseStep>,
        /// What comes out of it.
        result: Vec<Combined>,
    },
    /// Copies or reverts commits, as core planned it.
    Replay {
        plan: Box<ReplayPlan>,
        /// The parent a merge commit is compared with, from 1.
        mainline: Option<usize>,
    },
    /// Brings in all commits of a task.
    Integrate {
        plan: Box<IntegrationPlan>,
        strategy: Strategy,
        left_out: usize,
    },
    /// Writes files, blocks or lines of a task into the files here.
    TakeParts {
        source: TaskSource,
        pieces: Vec<Piece>,
        /// The task as people call it.
        from: String,
    },
    Undo,
    Redo,
    /// Everything that describes itself.
    Step(Arc<dyn Step>),
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewCommit {
    pub id: String,
    pub subject: String,
}

/// What an operation would do, computed without changing anything.
#[derive(Debug, Clone, Serialize)]
pub struct Preview {
    pub action: &'static str,
    pub target: String,
    pub risk: Risk,
    /// Whether `undo` can restore the complete previous state.
    pub undoable: bool,
    pub summary: String,
    pub files: Vec<FileChange>,
    pub commits: Vec<PreviewCommit>,
    pub findings: Vec<Finding>,
    pub notes: Vec<String>,
    /// For a merge or rebase: files that will conflict. Missing when that cannot be told; `notes` say why.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<Vec<String>>,
    /// For a merge or rebase: changes it leaves out without a conflict, because a revert took them back before.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taken_back: Option<Value>,
    /// For a push: every ref that would be sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push: Option<PushPlan>,
    /// For a commit: exactly what it would contain and what stays behind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<CandidateInfo>,
    /// For discarding, undoing, restoring and deleting branches: everything that changes, goes or stays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub impact: Option<Impact>,
    /// Commands that contact a remote to work this out. They only ask; nothing is fetched.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub remote_queries: Vec<String>,
    /// For pulling several branches: what each of them needs, as far as known.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pulls: Vec<BranchPull>,
    /// For deleting branches whose upstream is gone: which go and which stay.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gone: Option<Gone>,
    /// For parts of a task: every file that is written.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub taken: Vec<PatchFile>,
    /// For a rewrite: the commits it leads to, oldest first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resulting_commits: Vec<rewriting::Resulting>,
    /// More about it, in the form the reading commands use.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
    /// What is needed to carry out exactly this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<Plan>,
    /// Why the remote could not be asked.
    #[serde(skip)]
    pub remote_error: Option<GitError>,
    /// Where the remote branch to delete points now.
    #[serde(skip)]
    pub remote_branch: Option<String>,
}

/// What was looked at before running, so that exactly this is carried out.
#[derive(Debug, Default)]
pub struct Bound {
    pub candidate: Option<CandidateId>,
    pub push: Option<PushPlan>,
    /// Where a remote branch pointed when it was looked at.
    pub remote_branch: Option<String>,
    /// What going back would do, compared once more by core.
    pub effect: Option<Impact>,
}

/// Rejects paths that could reach outside the repository.
pub fn check_path(path: &str) -> Result<()> {
    let parsed = Path::new(path);
    let escapes = parsed.components().any(|part| {
        matches!(
            part,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    });
    if path.is_empty() || path.contains('\0') || escapes {
        return Err(GitError::invalid(format!("invalid repository path: {path:?}"))
            .with_hint("Use a path relative to the repository root, without '..'."));
    }
    Ok(())
}

/// Names and revisions must never be readable as options by git.
pub fn check_name(name: &str) -> Result<()> {
    gitxium_core::repo::check_revision(name)
}

/// Keeps changes under any of the paths; an empty list keeps everything.
pub fn matching(changes: Vec<FileChange>, paths: &[String]) -> Vec<FileChange> {
    changes
        .into_iter()
        .filter(|change| {
            paths.is_empty()
                || paths.iter().any(|path| {
                    let path = path.trim_end_matches('/');
                    path == "."
                        || change.path == path
                        || change
                            .path
                            .strip_prefix(path)
                            .is_some_and(|rest| rest.starts_with('/'))
                })
        })
        .collect()
}

pub fn recent_commits(repo: &Repository, revision: &str, limit: usize) -> Result<Vec<PreviewCommit>> {
    let mut commits = Vec::new();
    if limit == 0 {
        return Ok(commits);
    }
    let query = HistoryQuery {
        revisions: vec![revision.to_owned()],
        limit: Some(limit),
        ..HistoryQuery::default()
    };
    repo.history(&query, &Cancel::new(), &mut |batch| {
        commits.extend(batch.into_iter().map(|commit| PreviewCommit {
            id: commit.id,
            subject: commit.subject,
        }));
        commits.len() < limit
    })?;
    commits.truncate(limit);
    Ok(commits)
}

/// Ignored files are the one case in which neither helps, so the first sentence stays general.
const CARRY_HINT: &str = "Uncommitted changes can come along or wait on this branch: switch with --bring or --leave \
(over MCP `changes` set to bring or leave). Ignored files have to be moved away first.";

pub const REMOTE_UNDO_NOTE: &str = "Only local state is restored; the remote keeps what was sent to it.";

/// How far back journal lookups for previews and caveats go.
const JOURNAL_DEPTH: usize = 1000;

/// Whether something was sent to a remote at or after the entry being reverted.
fn remote_caveat(entries: &[JournalEntry], until: &str) -> bool {
    // Entries are newest first
    let end = entries
        .iter()
        .position(|entry| entry.id == until)
        .map_or(entries.len(), |index| index + 1);
    entries[..end].iter().any(|entry| {
        matches!(
            entry.action.as_str(),
            "push" | "remote.branch.delete" | "remote.tag.delete"
        )
    })
}

fn entry_json(entry: &JournalEntry) -> Value {
    json!({ "entry": entry })
}

fn reverted(entry: &JournalEntry, caveat: bool) -> Value {
    let mut reply = entry_json(entry);
    if caveat {
        reply["note"] = json!(REMOTE_UNDO_NOTE);
    }
    reply
}

impl Operation {
    /// Stable identifier, matching the journal and the localized action names.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Stage { .. } => "stage",
            Self::Unstage { .. } => "unstage",
            Self::Discard { .. } => "discard",
            Self::Commit { options, .. } if options.amend => "commit.amend",
            Self::Commit { .. } => "commit",
            Self::BranchCreate { .. } => "branch.create",
            Self::BranchRename { .. } => "branch.rename",
            Self::BranchDelete { .. } | Self::BranchDeleteGone { .. } => "branch.delete",
            Self::BranchPull { .. } => "branch.pull",
            Self::BranchDeleteRemote { .. } => "remote.branch.delete",
            Self::Switch { .. } => "switch",
            Self::Detach { .. } => "checkout.detached",
            Self::Fetch { .. } => "fetch",
            Self::Pull { .. } => "pull",
            Self::Push { .. } => "push",
            Self::Merge { .. } => "merge",
            Self::Rebase { .. } => "rebase",
            Self::Continue => "continue",
            Self::Skip => "skip",
            Self::Abort => "abort",
            Self::StashPush { .. } => "stash.push",
            Self::StashApply { pop: true, .. } => "stash.pop",
            Self::StashApply { .. } => "stash.apply",
            Self::StashDrop { .. } => "stash.drop",
            Self::WorktreeAdd { .. } => "worktree.add",
            Self::WorktreeRemove { .. } => "worktree.remove",
            Self::Resolve { .. } => "conflict.resolve",
            Self::Checkpoint { .. } => "checkpoint",
            Self::HandOver { .. } => "handover",
            Self::EditLines { unstage: true, .. } => "unstage.lines",
            Self::EditLines { .. } => "stage.lines",
            Self::RestoreFile {
                change: Change::StageFile { .. },
            } => "restore_file.index",
            Self::RestoreFile { .. } => "restore_file",
            Self::TagCreate { .. } => "tag.create",
            Self::Rewrite { .. } => "rebase.interactive",
            Self::Replay { plan, .. } => match plan.action {
                ReplayAction::CherryPick => "cherry_pick",
                ReplayAction::Revert => "revert",
            },
            Self::Integrate { .. } => "merge",
            Self::TakeParts { .. } => "handover.accept",
            Self::Restore { .. } => "restore",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::Step(step) => step.action(),
        }
    }

    pub fn risk(&self) -> Risk {
        match self {
            // Snapshots hold neither other worktrees' files nor remote state
            Self::Push { .. }
            | Self::BranchDeleteRemote { .. }
            | Self::WorktreeRemove { force: true, .. } => Risk::Danger,
            // Nothing but the snapshot has these commits afterwards
            Self::BranchDeleteGone { gone } if gone.lonely_commits > 0 => Risk::Danger,
            // Others may have these commits, and the way to publish the new ones is a force push
            Self::Rewrite { plan, .. } if plan.published() > 0 => Risk::Danger,
            Self::Step(step) => step.risk(),
            Self::Stage { .. }
            | Self::EditLines { unstage: false, .. }
            | Self::TagCreate { .. }
            | Self::Fetch { .. }
            | Self::BranchCreate { switch: false, .. }
            | Self::WorktreeAdd { .. }
            | Self::Checkpoint { .. }
            | Self::HandOver { .. } => Risk::Safe,
            _ => Risk::Caution,
        }
    }

    /// Whether it changes something other people see.
    pub fn writes_remote(&self) -> bool {
        match self {
            Self::Step(step) => step.writes_remote(),
            _ => matches!(self, Self::Push { .. } | Self::BranchDeleteRemote { .. }),
        }
    }

    /// The local state that decides what this operation does.
    pub fn watched(&self) -> Vec<Watch> {
        let index = |paths: &[String]| Watch::Index(paths.to_vec());
        let files = |paths: &[String]| Watch::Files(paths.to_vec());
        let branch = |name: &str| Watch::Revision(format!("refs/heads/{name}"));
        let mut watched = match self {
            // These do not depend on what is checked out
            Self::Fetch { .. }
            | Self::Push { .. }
            | Self::BranchDeleteRemote { .. }
            | Self::StashDrop { .. }
            | Self::TagCreate { .. }
            | Self::WorktreeRemove { .. }
            | Self::Step(_) => vec![],
            _ => vec![Watch::Head],
        };
        watched.extend(match self {
            Self::Stage { paths } | Self::Unstage { paths } | Self::Discard { paths } => {
                vec![index(paths), files(paths)]
            }
            Self::EditLines { path, .. } => {
                let path = std::slice::from_ref(path);
                vec![index(path), files(path)]
            }
            // The impact covers the version and the file as well
            Self::RestoreFile {
                change: Change::RestoreFile { path, .. } | Change::StageFile { path, .. },
            } => {
                let path = std::slice::from_ref(path);
                vec![index(path), files(path)]
            }
            Self::RestoreFile { .. } => vec![],
            Self::TagCreate { name, target, .. } => vec![
                Watch::Revision(format!("refs/tags/{name}")),
                Watch::Revision(target.clone()),
            ],
            Self::Rewrite { .. } => vec![index(&[]), Watch::Ongoing],
            // The plans of core have the rest, and are compared once more under the lock
            Self::Replay { .. } => vec![index(&[]), Watch::Ongoing],
            Self::Integrate { plan, .. } => {
                vec![Watch::Revision(plan.source.clone()), index(&[]), Watch::Ongoing]
            }
            Self::TakeParts { pieces, .. } => {
                let paths = pieces
                    .iter()
                    .flat_map(|piece| piece.old_path.iter().chain([&piece.path]));
                vec![files(&paths.cloned().collect::<Vec<_>>())]
            }
            // The candidate covers the content
            Self::Commit { .. } => vec![Watch::Ongoing],
            Self::BranchCreate { name, start, .. } => {
                let start = start.as_ref().map(|start| Watch::Revision(start.clone()));
                std::iter::once(branch(name)).chain(start).collect()
            }
            Self::BranchRename { from, to } => vec![branch(from), branch(to)],
            Self::BranchDelete { name, .. } => vec![branch(name)],
            Self::BranchDeleteGone { .. } => vec![Watch::Branches],
            Self::BranchPull { .. } => {
                vec![Watch::Branches, Watch::Remotes, index(&[]), Watch::Ongoing]
            }
            Self::BranchDeleteRemote { .. } | Self::Fetch { .. } | Self::Push { .. } => {
                vec![Watch::Remotes]
            }
            Self::Switch { name } => vec![Watch::Revision(name.clone()), index(&[]), Watch::Ongoing],
            Self::Detach { revision } => vec![Watch::Revision(revision.clone()), index(&[]), Watch::Ongoing],
            Self::Pull { .. } => vec![Watch::Remotes, Watch::Upstream, index(&[]), Watch::Ongoing],
            Self::Merge { revision, .. } | Self::Rebase { onto: revision, .. } => {
                vec![Watch::Revision(revision.clone()), index(&[]), Watch::Ongoing]
            }
            Self::Continue | Self::Skip | Self::Abort => vec![Watch::Ongoing, index(&[]), files(&[])],
            Self::StashPush { .. } => vec![index(&[]), files(&[])],
            Self::StashApply { index: number, .. } => vec![Watch::Stash(*number), index(&[])],
            Self::StashDrop { index } => vec![Watch::Stash(*index)],
            Self::WorktreeAdd { branch: name, .. } => vec![branch(name)],
            Self::WorktreeRemove { path, .. } => vec![Watch::Worktree(path.clone())],
            Self::Resolve { path, .. } => vec![Watch::Conflict(path.clone())],
            Self::Checkpoint { .. } | Self::HandOver { .. } => vec![],
            // Whatever else was done in between would be taken back instead. The impact covers the rest and leaves
            // out edits that going back does not touch
            Self::Undo | Self::Restore { .. } => vec![Watch::Journal],
            Self::Redo => vec![Watch::Journal, index(&[]), Watch::Ongoing],
            Self::Step(step) => step.watched(),
        });
        watched
    }

    /// The journal entry `undo` or `redo` would take back.
    pub fn reverted_id(&self, repo: &Repository) -> Result<Option<String>> {
        let entries = repo.journal(JOURNAL_DEPTH)?;
        Ok(self.reverts(&entries).map(|entry| entry.id.clone()))
    }

    pub fn target(&self) -> String {
        match self {
            Self::Stage { paths } | Self::Unstage { paths } | Self::Discard { paths } => {
                if paths.is_empty() {
                    "all files".to_owned()
                } else {
                    paths.join(", ")
                }
            }
            Self::Commit { message, .. } => message.lines().next().unwrap_or_default().to_owned(),
            Self::BranchCreate { name, .. } | Self::BranchDelete { name, .. } | Self::Switch { name } => {
                name.clone()
            }
            Self::BranchRename { from, to } => format!("{from} -> {to}"),
            Self::BranchDeleteGone { gone } => {
                let names: Vec<_> = gone.delete.iter().map(|branch| branch.name.as_str()).collect();
                names.join(", ")
            }
            Self::BranchPull { options } if options.names.is_empty() => "all local branches".to_owned(),
            Self::BranchPull { options } => options.names.join(", "),
            Self::BranchDeleteRemote { remote, branch } => format!("{remote}/{branch}"),
            Self::Detach { revision } | Self::Merge { revision, .. } => revision.clone(),
            Self::Fetch { options } => options.remote.clone().unwrap_or_else(|| "all remotes".to_owned()),
            Self::Push {
                options:
                    PushOptions {
                        remote,
                        tag: Some(tag),
                        ..
                    },
            } => format!("{} tag {tag}", remote.as_deref().unwrap_or("default remote")),
            Self::Push { options } if options.tags_only => format!(
                "{} all tags",
                options.remote.as_deref().unwrap_or("default remote")
            ),
            Self::Push { options } => format!(
                "{} {}",
                options.remote.as_deref().unwrap_or("default remote"),
                options.branch.as_deref().unwrap_or("current branch")
            ),
            Self::Rebase { onto, .. } => onto.clone(),
            Self::StashPush { message, .. } => message.clone().unwrap_or_default(),
            Self::StashApply { index, .. } | Self::StashDrop { index } => format!("stash@{{{index}}}"),
            Self::WorktreeAdd { path, .. } | Self::WorktreeRemove { path, .. } => path.display().to_string(),
            Self::Resolve { path, .. } => path.clone(),
            Self::Checkpoint { name } => name.clone(),
            Self::HandOver { statement } => statement.title.trim().to_owned(),
            Self::Replay { plan, .. } => match plan.commits.as_slice() {
                [only] => only.title.subject.clone(),
                all => format!("{} commits", all.len()),
            },
            Self::Integrate { plan, .. } => plan.source_name().to_owned(),
            Self::EditLines { path, .. } => path.clone(),
            Self::RestoreFile {
                change: Change::RestoreFile { path, .. } | Change::StageFile { path, .. },
            } => path.clone(),
            Self::RestoreFile { .. } => String::new(),
            Self::TagCreate { name, .. } => name.clone(),
            Self::Rewrite { plan, .. } => format!(
                "{} after {}",
                plan.branch.as_deref().unwrap_or("HEAD"),
                plan.base.subject
            ),
            Self::TakeParts { pieces, .. } => {
                let names: Vec<_> = pieces.iter().map(|piece| piece.path.as_str()).collect();
                names.join(", ")
            }
            Self::Restore { id } => id.clone(),
            Self::Step(step) => step.target(),
            Self::Pull { .. } | Self::Continue | Self::Skip | Self::Abort | Self::Undo | Self::Redo => {
                String::new()
            }
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Stage { paths } | Self::Unstage { paths } | Self::Discard { paths } => {
                paths.iter().try_for_each(|path| check_path(path))
            }
            Self::Commit {
                scope,
                message,
                options,
                ..
            } => {
                if message.trim().is_empty() && !options.amend {
                    return Err(GitError::invalid("the commit message is empty"));
                }
                match scope {
                    CommitScope::Index => Ok(()),
                    CommitScope::Paths(paths) | CommitScope::IndexAndPaths(paths) => {
                        paths.iter().try_for_each(|path| check_path(path))
                    }
                    CommitScope::Lines(part) => check_path(&part.path),
                }
            }
            Self::BranchCreate { name, start, .. } => {
                check_name(name)?;
                start.as_deref().map_or(Ok(()), check_name)
            }
            Self::BranchRename { from, to } => {
                check_name(from)?;
                check_name(to)
            }
            Self::BranchDelete { name, .. } | Self::Switch { name } => check_name(name),
            Self::BranchPull { options } => options.names.iter().try_for_each(|name| check_name(name)),
            Self::BranchDeleteRemote { remote, branch } => {
                check_name(remote)?;
                check_name(branch)
            }
            Self::Detach { revision } | Self::Merge { revision, .. } => check_name(revision),
            Self::Rebase { onto, .. } => check_name(onto),
            Self::Fetch { options } => options.remote.as_deref().map_or(Ok(()), check_name),
            Self::Push { options } => {
                options.remote.as_deref().map_or(Ok(()), check_name)?;
                options.branch.as_deref().map_or(Ok(()), check_name)?;
                options.tag.as_deref().map_or(Ok(()), check_name)
            }
            Self::WorktreeAdd { branch, .. } => check_name(branch),
            Self::Resolve { path, .. } => check_path(path),
            Self::Step(step) => step.validate(),
            _ => Ok(()),
        }
    }

    /// The entry `undo` or `redo` would act on, following the same rules as the engine.
    fn reverts<'a>(&self, entries: &'a [JournalEntry]) -> Option<&'a JournalEntry> {
        match self {
            Self::Undo => next_undo(entries),
            Self::Redo => next_redo(entries),
            _ => None,
        }
    }

    /// The same operation as core describes it completely, for those that take something away.
    pub fn change(&self, repo: &Repository) -> Result<Option<Change>> {
        Ok(match self {
            Self::Discard { paths } => Some(Change::Discard {
                paths: paths.clone(),
                staged: false,
            }),
            Self::RestoreFile { change } => Some(change.clone()),
            Self::Undo => self.reverted_id(repo)?.map(|id| Change::Undo { id }),
            Self::Restore { id } => Some(Change::RestoreSnapshot { id: id.clone() }),
            Self::BranchDelete { name, .. } => Some(Change::DeleteBranch { name: name.clone() }),
            Self::BranchDeleteRemote { remote, branch } => Some(Change::DeleteRemoteBranch {
                remote: remote.clone(),
                branch: branch.clone(),
            }),
            Self::Step(step) => step.change(),
            _ => None,
        })
    }

    /// Adds the effect as core works it out, instead of describing it a second time.
    pub fn describe_effect(&self, repo: &Repository, preview: &mut Preview) -> Result<()> {
        let Some(change) = self.change(repo)? else {
            return Ok(());
        };
        let impact = match repo.inspect(&change) {
            // The remote may have a branch that was never fetched
            Err(error)
                if error.code == ErrorCode::NotFound && matches!(self, Self::BranchDeleteRemote { .. }) =>
            {
                return Ok(());
            }
            result => result?,
        };
        if impact.remote.stays() && matches!(self, Self::Undo | Self::Restore { .. }) {
            preview.notes.push(REMOTE_UNDO_NOTE.into());
        }
        if let Some(worktree) = impact.blocked_by() {
            preview.notes.push(format!(
                "The branch is checked out in {}, which rules this out.",
                worktree.path.display()
            ));
        }
        if preview.commits.is_empty() || matches!(self, Self::BranchDelete { .. }) {
            // What would be gone from here says more than the tip
            let lost = impact.refs.iter().flat_map(|moved| &moved.commits);
            let lost: Vec<_> = lost
                .take(PREVIEW_COMMITS)
                .map(|commit| PreviewCommit {
                    id: commit.id.clone(),
                    subject: commit.subject.clone(),
                })
                .collect();
            if !lost.is_empty() {
                preview.commits = lost;
            }
        }
        preview.undoable &= impact.undoable;
        preview.impact = Some(impact);
        Ok(())
    }

    pub fn preview(&self, repo: &Repository, cancel: &Cancel) -> Result<Preview> {
        self.validate()?;
        let target = self.target();
        let mut preview = Preview {
            action: self.action(),
            summary: format!("{} {target}", self.action()).trim().to_owned(),
            target,
            risk: self.risk(),
            undoable: match self {
                Self::Step(step) => step.undoable(),
                _ => self.risk() != Risk::Danger,
            },
            files: Vec::new(),
            commits: Vec::new(),
            findings: Vec::new(),
            conflicts: None,
            taken_back: None,
            notes: Vec::new(),
            push: None,
            candidate: None,
            impact: None,
            taken: Vec::new(),
            pulls: Vec::new(),
            gone: None,
            resulting_commits: Vec::new(),
            remote_queries: Vec::new(),
            details: None,
            plan: None,
            remote_error: None,
            remote_branch: None,
        };
        match self {
            Self::Stage { paths } => {
                let status = repo.status()?;
                preview.files = matching(status.unstaged, paths);
                preview.summary = format!("stage {} file(s)", preview.files.len());
            }
            Self::Unstage { paths } => {
                preview.files = matching(repo.status()?.staged, paths);
                preview.summary = format!("unstage {} file(s)", preview.files.len());
            }
            Self::Discard { paths } => {
                preview.files = matching(repo.status()?.unstaged, paths);
                preview.summary = format!("discard unstaged changes in {} file(s)", preview.files.len());
                preview
                    .notes
                    .push("Untracked files are deleted; the snapshot taken first can restore them.".into());
            }
            Self::Commit { scope, options, .. } => {
                let candidate = candidate(repo, scope, cancel)?;
                let info = &candidate.info;
                preview.files = info.files.clone();
                preview.findings = candidate.check()?;
                let verb = if options.amend { "amend with" } else { "commit" };
                preview.summary = format!("{verb} {} file(s)", preview.files.len());
                for path in &info.whole_files {
                    preview
                        .notes
                        .push(format!("{path} was staged in part and is committed as a whole."));
                }
                if !info.left_out.is_empty() {
                    preview.notes.push(format!(
                        "{} other staged file(s) stay staged and are not committed.",
                        info.left_out.len()
                    ));
                }
                preview.candidate = Some(candidate.info);
                if preview
                    .findings
                    .iter()
                    .any(|finding| finding.kind == FindingKind::Secret)
                {
                    preview
                        .notes
                        .push("Staged content looks like it contains secrets.".into());
                }
            }
            Self::BranchDelete { name, force } => {
                let found = repo
                    .refs()?
                    .into_iter()
                    .find(|info| info.kind == RefKind::LocalBranch && info.name == *name)
                    .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("no local branch {name}")))?;
                preview.commits = recent_commits(repo, &found.target, 1)?;
                preview.summary = format!("delete local branch {name}");
                if *force {
                    preview
                        .notes
                        .push("Deletes the branch even when it is not merged.".into());
                }
            }
            Self::BranchDeleteGone { gone } => branches::preview_deletion(gone, &mut preview),
            Self::BranchPull { options } => branches::preview_pull(repo, options, &mut preview)?,
            Self::BranchDeleteRemote { remote, branch } => {
                preview.summary = format!("delete branch {branch} on remote {remote}");
                let name = format!("refs/heads/{branch}");
                preview.remote_queries.push(format!("git ls-remote {remote}"));
                match repo.remote_refs(remote, &[&name], cancel) {
                    Ok(found) => {
                        preview.remote_branch = found.get(&name).cloned();
                        if preview.remote_branch.is_none() {
                            preview.notes.push("The remote has no such branch.".into());
                        }
                    }
                    Err(error) if matches!(error.code, ErrorCode::Cancelled | ErrorCode::NotFound) => {
                        return Err(error);
                    }
                    Err(error) => {
                        preview.notes.push(unreachable_note(&error));
                        preview.remote_error = Some(error);
                    }
                }
                preview
                    .notes
                    .push("Other people lose access to this branch.".into());
            }
            Self::Push { options } => preview_push(repo, options, cancel, &mut preview)?,
            Self::Pull { .. } => {
                let status = repo.status()?;
                preview.summary = format!(
                    "pull {} known new commit(s) into the current branch",
                    status.behind
                );
                preview.notes.push("The count reflects the last fetch.".into());
                preview.notes.extend(branch_sync::warn_of_rewritten(repo));
            }
            Self::Merge { revision, mode } => {
                let source = DiffSource::Range {
                    from: repo.resolve("HEAD")?,
                    to: repo.resolve(revision)?,
                    three_dot: true,
                };
                preview.files = repo.changed_files(&source)?;
                preview.summary = format!("merge {revision}, touching {} file(s)", preview.files.len());
                preview.commits = recent_commits(repo, revision, 1)?;
                let strategy = match mode {
                    MergeMode::FastForwardOnly => Strategy::FastForward,
                    _ => Strategy::Merge,
                };
                predict(repo, revision, strategy, false, cancel, &mut preview)?;
            }
            Self::Rebase { onto, options } => {
                let source = DiffSource::Range {
                    from: repo.resolve(onto)?,
                    to: repo.resolve("HEAD")?,
                    three_dot: true,
                };
                preview.files = repo.changed_files(&source)?;
                preview.summary = format!("rebase the current branch onto {onto}; its commits are rewritten");
                predict(
                    repo,
                    onto,
                    Strategy::Rebase,
                    options.keep_merges,
                    cancel,
                    &mut preview,
                )?;
            }
            Self::Continue | Self::Skip | Self::Abort => {
                let status = repo.status()?;
                let ongoing = status.ongoing.ok_or_else(|| {
                    GitError::invalid("no merge, rebase, cherry-pick or revert is in progress")
                })?;
                preview.summary = format!("{} the ongoing {ongoing:?}", self.action()).to_lowercase();
                preview.files = status.conflicts;
            }
            Self::StashDrop { index } | Self::StashApply { index, .. } => {
                let stash = repo
                    .stashes()?
                    .into_iter()
                    .find(|stash| stash.index == *index)
                    .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("no stash {index}")))?;
                preview.summary = format!("{} \"{}\"", self.action(), stash.message);
            }
            Self::WorktreeRemove { path, force } => {
                let found = repo
                    .worktrees()?
                    .into_iter()
                    .find(|worktree| same_path(&worktree.path, path))
                    .ok_or_else(|| {
                        GitError::new(ErrorCode::NotFound, format!("no worktree at {}", path.display()))
                    })?;
                preview.summary = format!("remove the worktree at {}", found.path.display());
                preview.details = Some(json!({ "removal": repo.inspect_worktree_removal(path)? }));
                if *force {
                    preview
                        .notes
                        .push("Uncommitted changes in that worktree are lost for good.".into());
                }
            }
            Self::EditLines {
                path,
                unstage,
                selection,
                ..
            } => blocks::preview_lines(path, *unstage, selection, &mut preview),
            Self::RestoreFile { change } => {
                if let Change::RestoreFile { revision, path } | Change::StageFile { revision, path } = change
                {
                    let place = match change {
                        Change::StageFile { .. } => "the index",
                        _ => "the folder",
                    };
                    let version = revision.get(..8).unwrap_or(revision);
                    preview.summary = format!("bring back {path} of {version} in {place}");
                }
            }
            Self::TagCreate { name, target, .. } => {
                preview.commits = recent_commits(repo, target, 1)?;
                preview.summary = format!("create tag {name}");
                preview
                    .notes
                    .push("The tag stays on this computer until it is pushed.".into());
            }
            Self::Rewrite { plan, steps, result } => {
                rewriting::preview_rewrite(plan, steps, result, &mut preview);
            }
            Self::Replay { plan, .. } => rewriting::preview_replay(repo, plan, &mut preview)?,
            Self::Integrate { plan, left_out, .. } => {
                rewriting::preview_integration(repo, plan, *left_out, &mut preview)?;
            }
            Self::TakeParts { source, pieces, from } => {
                blocks::preview_taking(repo, source, pieces, from, &mut preview)?;
            }
            Self::Undo | Self::Redo => {
                let entries = repo.journal(JOURNAL_DEPTH)?;
                match self.reverts(&entries) {
                    Some(entry) => {
                        preview.summary = format!("{} {} {}", self.action(), entry.action, entry.target);
                        if matches!(self, Self::Redo) && remote_caveat(&entries, &entry.id) {
                            preview.notes.push(REMOTE_UNDO_NOTE.into());
                        }
                    }
                    None => preview.summary = format!("nothing to {}", self.action()),
                }
            }
            Self::Step(step) => step.preview(repo, cancel, &mut preview)?,
            _ => {}
        }
        Ok(preview)
    }

    pub fn run(
        &self,
        repo: &Repository,
        bound: &Bound,
        cancel: &Cancel,
        on_progress: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        let done = json!({ "action": self.action(), "target": self.target() });
        match self {
            Self::Stage { paths } => repo.stage(paths)?,
            Self::Unstage { paths } => repo.unstage(paths)?,
            Self::Discard { paths } => repo.discard(paths)?,
            Self::Commit {
                scope,
                message,
                options,
                allow_secrets,
            } => {
                let candidate = candidate(repo, scope, cancel)?;
                if bound
                    .candidate
                    .as_ref()
                    .is_some_and(|id| *id != candidate.info.id)
                {
                    return Err(GitError::stale("the content of the commit"));
                }
                // A failing check stops the commit: better to refuse than to leak a key
                let findings = candidate.check()?;
                if !allow_secrets {
                    refuse_secrets(&findings)?;
                }
                // Refuses when anything changed since the check
                let done = repo.commit_candidate(scope, &candidate.info.id, message, options)?;
                let mut reply = json!({
                    "action": self.action(),
                    "commit": done.id,
                    "warnings": findings,
                    "files": candidate.info.files,
                    "left_staged": candidate.info.left_out,
                });
                let mut notes = vec![];
                if !done.changed_by_hooks.is_empty() {
                    notes.push("A hook changed files after the check; review the commit.");
                    reply["changed_by_hooks"] = json!(done.changed_by_hooks);
                }
                if let Some(error) = done.index_error {
                    notes.push(
                        "The commit exists, but the index was not updated: its files still look changed.",
                    );
                    reply["index_error"] = json!(error);
                }
                if !notes.is_empty() {
                    reply["note"] = json!(notes.join(" "));
                }
                return Ok(reply);
            }
            Self::BranchCreate { name, start, switch } => {
                repo.create_branch(name, start.as_deref(), *switch)?;
            }
            Self::BranchRename { from, to } => repo.rename_branch(from, to)?,
            Self::BranchDelete { name, force } => repo.delete_branch(name, *force)?,
            Self::BranchDeleteGone { gone } => {
                // Nothing to delete is a result and not a mistake
                if !gone.delete.is_empty() {
                    repo.delete_refs_planned(&gone.picked(), &gone.agreed)?;
                }
                let mut reply = done;
                reply["gone"] = json!(gone);
                return Ok(reply);
            }
            Self::BranchPull { options } => {
                let mut reply = done;
                reply["branches"] = json!(repo.pull_branches(options, cancel, on_progress)?);
                return Ok(reply);
            }
            Self::BranchDeleteRemote { remote, branch } => {
                repo.delete_remote_branch_at(remote, branch, bound.remote_branch.as_deref())?;
            }
            Self::Switch { name } => {
                repo.switch(name).map_err(|error| match error.code {
                    ErrorCode::DirtyWorktree => error.with_hint(CARRY_HINT),
                    _ => error,
                })?;
                let mut reply = done;
                branch_sync::add_waiting(repo, &mut reply);
                return Ok(reply);
            }
            Self::Detach { revision } => repo.checkout_detached(revision)?,
            Self::Fetch { options } => repo.fetch_with(options, cancel, on_progress)?,
            Self::Pull { options } => repo.pull_with(*options, cancel, on_progress)?,
            Self::Push { options } => match &bound.push {
                Some(plan) => repo.push_planned(options, plan, cancel, on_progress)?,
                None => repo.push(options, cancel, on_progress)?,
            },
            Self::Merge { revision, mode } => repo.merge(revision, *mode)?,
            Self::Rebase { onto, options } => repo.rebase_with(onto, *options)?,
            Self::Continue => repo.continue_ongoing()?,
            Self::Skip => repo.skip_ongoing()?,
            Self::Abort => repo.abort_ongoing()?,
            Self::StashPush {
                message,
                include_untracked,
            } => repo.stash_push(message.as_deref(), *include_untracked)?,
            Self::StashApply { index, pop } => repo.stash_apply(*index, *pop)?,
            Self::StashDrop { index } => repo.stash_drop(*index)?,
            Self::WorktreeAdd { path, branch, create } => repo.add_worktree(path, branch, *create)?,
            Self::WorktreeRemove { path, force } => repo.remove_worktree(path, *force)?,
            Self::Resolve {
                path,
                resolution,
                expected,
            } => repo.resolve_conflict_if(path, resolution, expected.as_deref())?,
            Self::Checkpoint { name } => return Ok(entry_json(&repo.checkpoint(name)?)),
            Self::HandOver { statement } => {
                let note = repo.hand_over(statement)?;
                return Ok(json!({ "action": self.action(), "target": self.target(), "note_id": note.id }));
            }
            Self::EditLines {
                path,
                unstage,
                selection,
                seen,
            } => {
                let edit = if *unstage {
                    LineEdit::Unstage
                } else {
                    LineEdit::Stage
                };
                repo.edit_seen_lines(edit, path, selection, seen)?;
            }
            Self::RestoreFile { change } => match &bound.effect {
                Some(effect) => repo.carry_out(&effect.change, &effect.state)?,
                None => repo.carry_out(change, &repo.inspect(change)?.state)?,
            },
            Self::TagCreate {
                name,
                target,
                message,
            } => {
                repo.create_tag(name, target, message.as_deref())?;
            }
            Self::Rewrite { plan, steps, .. } => {
                let done_as = repo.rebase_planned(plan, steps)?;
                let mut reply = done;
                reply["commits"] = json!(rewriting::listed(done_as.after));
                reply["same_files"] = json!(done_as.same_files);
                return Ok(reply);
            }
            Self::Replay { plan, mainline } => {
                let ids: Vec<_> = plan
                    .commits
                    .iter()
                    .map(|commit| commit.title.id.clone())
                    .collect();
                repo.replay_planned(plan, &ids, *mainline)?;
            }
            Self::Integrate { plan, strategy, .. } => repo.integrate(plan, *strategy)?,
            Self::TakeParts { source, pieces, .. } => {
                repo.accept_pieces(&repo.inspect_acceptance(source, pieces)?)?;
            }
            Self::Restore { id } => {
                let caveat = remote_caveat(&repo.journal(JOURNAL_DEPTH)?, id);
                let entry = match &bound.effect {
                    Some(effect) => go_back(repo, effect)?,
                    None => repo.restore_snapshot(id)?,
                };
                return Ok(reverted(&entry, caveat));
            }
            Self::Undo | Self::Redo => {
                // Looked up first: afterwards the journal no longer shows what was about to be reverted
                let entries = repo.journal(JOURNAL_DEPTH)?;
                let caveat = self
                    .reverts(&entries)
                    .is_some_and(|entry| remote_caveat(&entries, &entry.id));
                let entry = match (self, &bound.effect) {
                    (Self::Undo, Some(effect)) => go_back(repo, effect)?,
                    (Self::Undo, None) => repo.undo()?,
                    _ => repo.redo()?,
                };
                return Ok(reverted(&entry, caveat));
            }
            Self::Step(step) => {
                let mut reply = done;
                if let Value::Object(more) = step.run(repo, bound, cancel, on_progress)? {
                    reply
                        .as_object_mut()
                        .into_iter()
                        .for_each(|reply| reply.extend(more.clone()));
                }
                return Ok(reply);
            }
        }
        Ok(done)
    }
}

/// Goes back exactly as described and returns the entry that did it.
fn go_back(repo: &Repository, effect: &Impact) -> Result<JournalEntry> {
    repo.carry_out(&effect.change, &effect.state)?;
    match repo.execution().and_then(|execution| execution.entry()) {
        Some(id) => Ok(repo.operation(id)?.entry),
        None => Err(GitError::new(
            ErrorCode::NotFound,
            "the operation left no journal entry",
        )),
    }
}

fn candidate(repo: &Repository, scope: &CommitScope, cancel: &Cancel) -> Result<Candidate> {
    let candidate = repo.candidate(scope, cancel)?;
    let missing = |path: &&String| repo.root().join(path).symlink_metadata().is_err();
    // Leaving out a mistyped file silently would make an incomplete commit look complete
    if let Some(path) = candidate.info.unmatched.iter().find(missing) {
        return Err(
            GitError::new(ErrorCode::NotFound, format!("no file or change named {path:?}"))
                .with_hint("Check the path with `status`; it is relative to the repository root."),
        );
    }
    Ok(candidate)
}

/// The scope for `paths` when the caller did not say what happens to other staged files. Neither committing them nor
/// leaving them out may happen silently, so the caller has to choose when there are any.
pub fn choose_scope(
    repo: &Repository,
    paths: Vec<String>,
    only: Option<bool>,
    cancel: &Cancel,
) -> Result<CommitScope> {
    if paths.is_empty() {
        return match only {
            Some(true) => Err(GitError::invalid("only_paths needs at least one path")),
            _ => Ok(CommitScope::Index),
        };
    }
    paths.iter().try_for_each(|path| check_path(path))?;
    match only {
        Some(true) => return Ok(CommitScope::Paths(paths)),
        Some(false) => return Ok(CommitScope::IndexAndPaths(paths)),
        None => {}
    }
    if matches!(
        repo.status()?.ongoing,
        Some(Ongoing::Merge | Ongoing::CherryPick | Ongoing::Revert)
    ) {
        // Such a commit always contains everything that is staged
        return Ok(CommitScope::IndexAndPaths(paths));
    }
    let scope = CommitScope::Paths(paths.clone());
    let others = candidate(repo, &scope, cancel)?.info.left_out;
    if others.is_empty() {
        return Ok(CommitScope::IndexAndPaths(paths));
    }
    let names: Vec<_> = others.iter().take(10).map(|file| file.path.as_str()).collect();
    Err(GitError::new(
        ErrorCode::ConfirmationRequired,
        format!("{} other staged file(s): {}", others.len(), names.join(", ")),
    )
    .with_hint(
        "They may belong to someone else. Repeat with only_paths=true to leave them staged, \
or only_paths=false to commit them as well.",
    ))
}

fn unreachable_note(error: &GitError) -> String {
    format!(
        "The remote could not be asked for its current state: {}",
        error.message.lines().next().unwrap_or_default()
    )
}

fn preview_push(
    repo: &Repository,
    options: &PushOptions,
    cancel: &Cancel,
    preview: &mut Preview,
) -> Result<()> {
    let plan = match repo.inspect_push(options, cancel) {
        Ok(plan) => plan,
        Err(error) if error.code == ErrorCode::Cancelled => return Err(error),
        Err(error) => {
            // Problems with the request itself show up again here; anything else came from the network
            let plan = repo.push_plan(options)?;
            preview.notes.push(unreachable_note(&error));
            preview.remote_error = Some(error);
            plan
        }
    };
    preview
        .remote_queries
        .push(format!("git ls-remote {}", plan.remote));
    let what = match plan.updates.as_slice() {
        [only] => only
            .source
            .trim_start_matches("refs/heads/")
            .trim_start_matches("refs/")
            .to_owned(),
        many => format!("{} refs", many.len()),
    };
    preview.summary = format!(
        "push {what} to {} ({} new commit(s))",
        plan.remote, plan.commit_count
    );
    preview.commits = plan
        .commits
        .iter()
        .take(PREVIEW_COMMITS)
        .map(|commit| PreviewCommit {
            id: commit.id.clone(),
            subject: commit.subject.clone(),
        })
        .collect();
    if repo
        .pending_pushes()
        .iter()
        .any(|pending| pending.remote == plan.remote)
    {
        preview.notes.push(format!(
            "An earlier push to {} has an unknown result. The remote is asked about it before anything is sent.",
            plan.remote
        ));
    }
    if plan.is_up_to_date() {
        preview.notes.push("The remote already has all of this.".into());
    }
    for update in &plan.updates {
        if update.effect == PushEffect::Occupied {
            preview.notes.push(format!(
                "{} exists on the remote and points elsewhere; the push will be refused.",
                update.destination
            ));
        }
    }
    if plan.sets_upstream {
        preview
            .notes
            .push("The branch will track its new remote branch.".into());
    }
    let status = repo.status()?;
    let sends_branch = plan
        .updates
        .iter()
        .any(|update| Some(update.source.trim_start_matches("refs/heads/")) == status.branch.as_deref());
    if sends_branch && status.behind > 0 {
        preview
            .notes
            .push(format!("The upstream has {} commit(s) you lack.", status.behind));
    }
    if plan.force {
        preview
            .notes
            .push("Force push (with lease): commits on the remote branch can be replaced.".into());
    }
    if options.tags {
        preview.notes.push("Tags are pushed too.".into());
    }
    preview
        .notes
        .push("A push cannot be undone on the remote.".into());
    preview.push = Some(plan);
    Ok(())
}

/// Fails when the staged content holds anything that looks like a secret.
fn predict(
    repo: &Repository,
    source: &str,
    strategy: Strategy,
    keep_merges: bool,
    cancel: &Cancel,
    preview: &mut Preview,
) -> Result<()> {
    let plan = repo.integration_plan(source)?;
    if plan.unrelated {
        return Ok(());
    }
    let search = repo.taken_back_for(&plan, strategy, cancel)?;
    for found in &search.found {
        preview.notes.push(format!(
            "{} commit(s) stay out without a conflict, because {} ({}) took them back. To get them, revert that commit first.",
            found.count,
            output::short(&found.revert.id),
            found.revert.subject
        ));
    }
    preview.taken_back = missing::taken_back(&search);
    if plan.needs_force(strategy) {
        preview.notes.push(format!(
            "{} rewritten commit(s) are on a remote; the next push has to replace them there.",
            plan.own_published
        ));
    }
    match repo.predict(&plan, strategy, keep_merges, cancel)? {
        Prediction::Clean => preview.conflicts = Some(vec![]),
        Prediction::Conflicts { files, at } => {
            if let Some(at) = at {
                preview.notes.push(format!(
                    "It will stop at {} ({}); later commits may conflict as well.",
                    &at.id[..10],
                    at.subject
                ));
            }
            preview.conflicts = Some(files);
        }
        Prediction::Unknown(reason) => preview.notes.push(match reason {
            Unpredictable::OldGit(major, minor) => {
                format!("Conflicts cannot be predicted: that needs Git {major}.{minor} or newer.")
            }
            Unpredictable::TooManyCommits => "Too many commits to predict conflicts.".into(),
            Unpredictable::Merges => "Conflicts cannot be predicted while merges are kept.".into(),
            Unpredictable::NoBase => "Conflicts cannot be predicted for a first commit.".into(),
        }),
    }
    Ok(())
}

pub fn refuse_secrets(findings: &[Finding]) -> Result<()> {
    let secrets: Vec<String> = findings
        .iter()
        .filter(|finding| finding.kind == FindingKind::Secret)
        .map(|finding| match finding.line {
            Some(line) => format!("{}:{line} ({})", finding.path, finding.rule),
            None => format!("{} ({})", finding.path, finding.rule),
        })
        .collect();
    if secrets.is_empty() {
        return Ok(());
    }
    Err(GitError::new(
        ErrorCode::SecretDetected,
        format!("refusing to commit possible secrets: {}", secrets.join(", ")),
    )
    .with_hint("Remove the secret from the staged change and rotate it if it was ever shared."))
}

/// Compares paths after resolving symlinks, so `/tmp` and `/private/tmp` match.
pub fn same_path(a: &Path, b: &Path) -> bool {
    let canonical = |path: &Path| dunce::canonicalize(path).unwrap_or_else(|_| path.to_owned());
    canonical(a) == canonical(b)
}
