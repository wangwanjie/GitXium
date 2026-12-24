//! Every mutation the command line and the MCP server offer, with its risk, preview and execution.
//! Keeping them in one place guarantees both entry points gate dangerous work identically.

use std::path::{Component, Path, PathBuf};

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    candidate::{Candidate, CandidateInfo, CommitScope},
    commit::CommitOptions,
    conflict::Resolution,
    history::HistoryQuery,
    integrate::MergeMode,
    model::{DiffSource, FileChange, JournalEntry, Ongoing, RefKind, Risk},
    publish::{PushEffect, PushPlan},
    remote::{Progress, PullMode, PushOptions},
    runner::Cancel,
    safety::{Finding, FindingKind},
};
use serde::Serialize;
use serde_json::{Value, json};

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
        remote: Option<String>,
    },
    Pull {
        mode: PullMode,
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
    Restore {
        id: String,
    },
    Undo,
    Redo,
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
    /// For a push: every ref that would be sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push: Option<PushPlan>,
    /// For a commit: exactly what it would contain and what stays behind.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate: Option<CandidateInfo>,
}

/// An error plus, when confirmation is missing, what the operation would have done.
#[derive(Debug)]
pub struct Failure {
    pub error: GitError,
    pub preview: Option<Box<Preview>>,
}

impl From<GitError> for Failure {
    fn from(error: GitError) -> Self {
        Self { error, preview: None }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Gate {
    pub dry_run: bool,
    /// The caller explicitly accepted a `Danger` operation.
    pub confirmed: bool,
}

pub fn execute(
    repo: &Repository,
    operation: &Operation,
    gate: Gate,
    cancel: &Cancel,
    on_progress: &mut (dyn FnMut(Progress) + Send),
) -> std::result::Result<Value, Failure> {
    operation.validate()?;
    if gate.dry_run {
        let preview = operation.preview(repo, cancel)?;
        return Ok(json!({ "dry_run": true, "preview": preview }));
    }
    if operation.risk() == Risk::Danger && !gate.confirmed {
        let preview = operation.preview(repo, cancel)?;
        let error = GitError::new(
            ErrorCode::ConfirmationRequired,
            format!(
                "{} needs explicit confirmation: {}",
                operation.action(),
                preview.summary
            ),
        )
        .with_hint("Show the preview to the user, then repeat the call with confirmation.");
        return Err(Failure {
            error,
            preview: Some(Box::new(preview)),
        });
    }
    Ok(operation.run(repo, cancel, on_progress)?)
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
fn check_name(name: &str) -> Result<()> {
    gitxium_core::repo::check_revision(name)
}

/// Keeps changes under any of the paths; an empty list keeps everything.
fn matching(changes: Vec<FileChange>, paths: &[String]) -> Vec<FileChange> {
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

fn recent_commits(repo: &Repository, revision: &str, limit: usize) -> Result<Vec<PreviewCommit>> {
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

pub const REMOTE_UNDO_NOTE: &str = "Only local state is restored; the remote keeps what was sent to it.";

/// How far back journal lookups for previews and caveats go.
const JOURNAL_DEPTH: usize = 100;

/// Whether something was sent to a remote at or after the entry being reverted.
fn remote_caveat(entries: &[JournalEntry], until: &str) -> bool {
    // Entries are newest first
    let end = entries
        .iter()
        .position(|entry| entry.id == until)
        .map_or(entries.len(), |index| index + 1);
    entries[..end]
        .iter()
        .any(|entry| matches!(entry.action.as_str(), "push" | "remote.branch.delete"))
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
            Self::BranchDelete { .. } => "branch.delete",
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
            Self::Restore { .. } => "restore",
            Self::Undo => "undo",
            Self::Redo => "redo",
        }
    }

    pub fn risk(&self) -> Risk {
        match self {
            // Snapshots hold neither other worktrees' files nor remote state
            Self::Push { .. }
            | Self::BranchDeleteRemote { .. }
            | Self::WorktreeRemove { force: true, .. } => Risk::Danger,
            Self::Stage { .. }
            | Self::Fetch { .. }
            | Self::BranchCreate { switch: false, .. }
            | Self::WorktreeAdd { .. }
            | Self::Checkpoint { .. } => Risk::Safe,
            _ => Risk::Caution,
        }
    }

    fn target(&self) -> String {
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
            Self::BranchDeleteRemote { remote, branch } => format!("{remote}/{branch}"),
            Self::Detach { revision } | Self::Merge { revision, .. } => revision.clone(),
            Self::Fetch { remote } => remote.clone().unwrap_or_else(|| "all remotes".to_owned()),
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
            Self::Rebase { onto } => onto.clone(),
            Self::StashPush { message, .. } => message.clone().unwrap_or_default(),
            Self::StashApply { index, .. } | Self::StashDrop { index } => format!("stash@{{{index}}}"),
            Self::WorktreeAdd { path, .. } | Self::WorktreeRemove { path, .. } => path.display().to_string(),
            Self::Resolve { path, .. } => path.clone(),
            Self::Checkpoint { name } => name.clone(),
            Self::Restore { id } => id.clone(),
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
            Self::BranchDeleteRemote { remote, branch } => {
                check_name(remote)?;
                check_name(branch)
            }
            Self::Detach { revision } | Self::Merge { revision, .. } => check_name(revision),
            Self::Rebase { onto } => check_name(onto),
            Self::Fetch { remote } => remote.as_deref().map_or(Ok(()), check_name),
            Self::Push { options } => {
                options.remote.as_deref().map_or(Ok(()), check_name)?;
                options.branch.as_deref().map_or(Ok(()), check_name)?;
                options.tag.as_deref().map_or(Ok(()), check_name)
            }
            Self::WorktreeAdd { branch, .. } => check_name(branch),
            Self::Resolve { path, .. } => check_path(path),
            _ => Ok(()),
        }
    }

    /// The entry `undo` or `redo` would act on, following the same rules as the engine.
    fn reverts<'a>(&self, entries: &'a [JournalEntry]) -> Option<&'a JournalEntry> {
        let local = |entry: &&JournalEntry| {
            !matches!(
                entry.action.as_str(),
                "fetch" | "push" | "remote.branch.delete" | "checkpoint" | "redo"
            ) && entry.undone_by.is_none()
        };
        let mut candidates = entries.iter().filter(local);
        match self {
            Self::Undo => candidates.find(|entry| entry.action != "undo" && entry.undoable),
            Self::Redo => candidates.next().filter(|entry| entry.action == "undo"),
            _ => None,
        }
    }

    pub fn preview(&self, repo: &Repository, cancel: &Cancel) -> Result<Preview> {
        self.validate()?;
        let target = self.target();
        let mut preview = Preview {
            action: self.action(),
            summary: format!("{} {target}", self.action()).trim().to_owned(),
            target,
            risk: self.risk(),
            undoable: self.risk() != Risk::Danger,
            files: Vec::new(),
            commits: Vec::new(),
            findings: Vec::new(),
            notes: Vec::new(),
            push: None,
            candidate: None,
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
            Self::BranchDeleteRemote { remote, branch } => {
                preview.summary = format!("delete branch {branch} on remote {remote}");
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
            }
            Self::Merge { revision, .. } => {
                let source = DiffSource::Range {
                    from: repo.resolve("HEAD")?,
                    to: repo.resolve(revision)?,
                    three_dot: true,
                };
                preview.files = repo.changed_files(&source)?;
                preview.summary = format!("merge {revision}, touching {} file(s)", preview.files.len());
                preview.commits = recent_commits(repo, revision, 1)?;
            }
            Self::Rebase { onto } => {
                let source = DiffSource::Range {
                    from: repo.resolve(onto)?,
                    to: repo.resolve("HEAD")?,
                    three_dot: true,
                };
                preview.files = repo.changed_files(&source)?;
                preview.summary = format!("rebase the current branch onto {onto}; its commits are rewritten");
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
                if *force {
                    preview
                        .notes
                        .push("Uncommitted changes in that worktree are lost for good.".into());
                }
            }
            Self::Undo | Self::Redo => {
                let entries = repo.journal(JOURNAL_DEPTH)?;
                match self.reverts(&entries) {
                    Some(entry) => {
                        preview.summary = format!("{} {} {}", self.action(), entry.action, entry.target);
                        if remote_caveat(&entries, &entry.id) {
                            preview.notes.push(REMOTE_UNDO_NOTE.into());
                        }
                    }
                    None => preview.summary = format!("nothing to {}", self.action()),
                }
            }
            Self::Restore { id } => {
                let caveat = remote_caveat(&repo.journal(JOURNAL_DEPTH)?, id);
                preview.notes.extend(caveat.then(|| REMOTE_UNDO_NOTE.to_owned()));
            }
            _ => {}
        }
        Ok(preview)
    }

    fn run(
        &self,
        repo: &Repository,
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
            Self::BranchDeleteRemote { remote, branch } => repo.delete_remote_branch(remote, branch)?,
            Self::Switch { name } => repo.switch(name)?,
            Self::Detach { revision } => repo.checkout_detached(revision)?,
            Self::Fetch { remote } => repo.fetch(remote.as_deref(), cancel, on_progress)?,
            Self::Pull { mode } => repo.pull(*mode, cancel, on_progress)?,
            Self::Push { options } => repo.push(options, cancel, on_progress)?,
            Self::Merge { revision, mode } => repo.merge(revision, *mode)?,
            Self::Rebase { onto } => repo.rebase(onto)?,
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
            Self::Restore { id } => {
                let caveat = remote_caveat(&repo.journal(JOURNAL_DEPTH)?, id);
                return Ok(reverted(&repo.restore_snapshot(id)?, caveat));
            }
            Self::Undo | Self::Redo => {
                // Looked up first: afterwards the journal no longer shows what was about to be reverted
                let entries = repo.journal(JOURNAL_DEPTH)?;
                let caveat = self
                    .reverts(&entries)
                    .is_some_and(|entry| remote_caveat(&entries, &entry.id));
                let entry = if matches!(self, Self::Undo) {
                    repo.undo()?
                } else {
                    repo.redo()?
                };
                return Ok(reverted(&entry, caveat));
            }
        }
        Ok(done)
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
            preview.notes.push(format!(
                "The remote could not be asked for its current state: {}",
                error.message.lines().next().unwrap_or_default()
            ));
            plan
        }
    };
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
