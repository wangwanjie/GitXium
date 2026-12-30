//! Going back to versions, dividing commits, stashes, and the smaller chores around a repository.

use std::collections::HashSet;

use gitxium_core::{
    ErrorCode, GitError, Repository, Result,
    commit::ResetMode,
    edit_commit::{
        AmendPlan, EditBlocker, EditPlan, SplitPart, SplitPiece, SplitPlan, changed_lines, has_header,
        is_divisible,
    },
    fingerprint::Watch,
    ignore::{IgnoreKind, IgnorePreview},
    impact::Change,
    index::LineEdit,
    model::{DiffSource, Hunk, LineSelection, Risk, Stash},
    remote::Progress,
    rewrite::Rewritten,
    runner::Cancel,
    stash::StashOptions,
    storage::CleaningPlan,
};
use rmcp::schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    blocks::{self, Choice},
    ops::{Bound, Operation, Preview, check_path, matching, recent_commits, refuse_secrets},
    output::short,
    rewriting::listed,
    step::{Moves, Step},
};

/// A change that core describes and carries out completely.
#[derive(Debug)]
pub struct Described(pub Change);

pub fn reset(repo: &Repository, revision: &str, mode: ResetMode) -> Result<Operation> {
    gitxium_core::repo::check_revision(revision)?;
    let revision = repo.resolve(revision)?;
    Ok(Described(Change::Reset { revision, mode }).into())
}

pub fn restore_version(repo: &Repository, revision: &str) -> Result<Operation> {
    gitxium_core::repo::check_revision(revision)?;
    let revision = repo.resolve(revision)?;
    Ok(Described(Change::RestoreVersion { revision }).into())
}

/// Drops staged changes as well.
pub fn discard_all(paths: Vec<String>) -> Result<Operation> {
    paths.iter().try_for_each(|path| check_path(path))?;
    Ok(Described(Change::Discard { paths, staged: true }).into())
}

impl Step for Described {
    fn action(&self) -> &'static str {
        match self.0 {
            Change::Reset { .. } => "reset",
            Change::RestoreVersion { .. } => "restore_version",
            _ => "discard",
        }
    }

    fn target(&self) -> String {
        match &self.0 {
            Change::Reset { revision, .. } | Change::RestoreVersion { revision } => {
                short(revision).to_owned()
            }
            Change::Discard { paths, .. } if paths.is_empty() => "all files".into(),
            Change::Discard { paths, .. } => paths.join(", "),
            _ => String::new(),
        }
    }

    fn risk(&self) -> Risk {
        Risk::Caution
    }

    fn watched(&self) -> Vec<Watch> {
        match &self.0 {
            Change::Discard { paths, .. } => {
                vec![
                    Watch::Head,
                    Watch::Index(paths.clone()),
                    Watch::Files(paths.clone()),
                ]
            }
            // The state of the impact covers the files that change
            _ => vec![Watch::Head, Watch::Index(vec![]), Watch::Ongoing],
        }
    }

    fn moves(&self) -> Moves {
        match self.0 {
            Change::Reset { .. } => Moves::current(),
            _ => Moves::default(),
        }
    }

    fn change(&self) -> Option<Change> {
        Some(self.0.clone())
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        match &self.0 {
            Change::Reset { revision, mode } => {
                let what = match mode {
                    ResetMode::Soft => "changes since then stay staged",
                    ResetMode::Mixed => "changes since then stay in the files, unstaged",
                    ResetMode::Hard => "files go back to that version, and uncommitted changes are dropped",
                };
                preview.summary = format!("move the current branch to {}; {what}", short(revision));
                let published = DiffSource::Range {
                    from: revision.clone(),
                    to: repo.resolve("HEAD")?,
                    three_dot: false,
                };
                preview.files = repo.changed_files(&published)?;
            }
            Change::RestoreVersion { revision } => {
                preview.summary = format!(
                    "make all files match {}; the history stays, and the difference is staged",
                    short(revision)
                );
                preview.commits = recent_commits(repo, revision, 1)?;
            }
            Change::Discard { paths, .. } => {
                let status = repo.status()?;
                let mut files = matching(status.staged, paths);
                for file in matching(status.unstaged, paths) {
                    if !files.iter().any(|known| known.path == file.path) {
                        files.push(file);
                    }
                }
                preview.summary = format!("discard staged and unstaged changes in {} file(s)", files.len());
                preview.files = files;
            }
            _ => {}
        }
        Ok(())
    }

    fn run(
        &self,
        repo: &Repository,
        bound: &Bound,
        _: &Cancel,
        _: &mut (dyn FnMut(Progress) + Send),
    ) -> Result<Value> {
        match &bound.effect {
            Some(effect) => repo.carry_out(&effect.change, &effect.state)?,
            None => repo.carry_out(&self.0, &repo.inspect(&self.0)?.state)?,
        }
        Ok(Value::Null)
    }

    fn next_step(&self) -> Option<&'static str> {
        match self.0 {
            Change::Reset { .. } => {
                Some("Commits that are on a remote stay there; look at the status before pushing.")
            }
            Change::RestoreVersion { .. } => {
                Some("Look at the staged difference, then commit it when the user wants it.")
            }
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum CommitEdit {
    Split {
        plan: Box<SplitPlan>,
        parts: Vec<SplitPart>,
        rest: String,
    },
    AmendInto {
        plan: Box<AmendPlan>,
        /// Only a person at the command line may set this.
        allow_secrets: bool,
    },
}

/// What one of the new commits takes from a file.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PieceParams {
    pub path: String,
    /// Block numbers from get_split_plan. Without blocks and lines, all of the file that no earlier part took.
    #[serde(default)]
    pub blocks: Vec<usize>,
    /// Changed lines as [block, line] pairs.
    #[serde(default)]
    pub lines: Vec<(usize, usize)>,
    /// With blocks or lines: also take the new name or mode of the file.
    #[serde(default)]
    pub header: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct PartParams {
    pub message: String,
    pub files: Vec<PieceParams>,
}

fn blocked(blocker: &EditBlocker) -> GitError {
    let (message, hint) = match blocker {
        EditBlocker::NotIncluded => (
            "the commit is not in the history of the current branch".to_owned(),
            "Switch to its branch first.",
        ),
        EditBlocker::Merge => (
            "a merge commit cannot be changed this way".into(),
            "Choose one of the commits it brought in.",
        ),
        EditBlocker::Published => (
            "the commit is on a remote already".into(),
            "Add a new commit instead; others may have the old one.",
        ),
        EditBlocker::TooManyCommits => (
            "too many commits are built on it".into(),
            "Choose a more recent commit.",
        ),
        EditBlocker::Ongoing => (
            "a merge, rebase or similar operation is unfinished".into(),
            "Continue or abort it first.",
        ),
        EditBlocker::OtherWorktree(path) => (
            format!("the branch is also checked out in {}", path.display()),
            "Switch that worktree to another branch first.",
        ),
        EditBlocker::Shallow => (
            "the history before it is missing in this shallow clone".into(),
            "Complete the history first.",
        ),
        EditBlocker::NothingToSplit => (
            "the commit has nothing that could be divided".into(),
            "It changes a single line or file as a whole.",
        ),
        EditBlocker::NothingStaged => (
            "nothing is staged".into(),
            "Stage what belongs to that commit first.",
        ),
        EditBlocker::Obstacle(obstacle) => return obstacle.clone().into(),
    };
    GitError::invalid(message).with_hint(hint)
}

fn check_plan(plan: &EditPlan) -> Result<()> {
    plan.blockers
        .first()
        .map_or(Ok(()), |blocker| Err(blocked(blocker)))
}

/// The files of a commit with their blocks, for choosing parts.
pub fn describe_split(repo: &Repository, commit: &str) -> Result<Value> {
    gitxium_core::repo::check_revision(commit)?;
    let plan = repo.split_plan(commit)?;
    let files: Vec<Value> = plan
        .files
        .iter()
        .map(|file| {
            json!({
                "path": file.change.path,
                "old_path": file.change.old_path,
                "kind": file.change.kind,
                "divisible": is_divisible(file),
                "header": has_header(file),
                "blocks": file.hunks.len(),
                "changed_lines": changed_lines(file).len(),
            })
        })
        .collect();
    let blocker = plan
        .basis
        .blockers
        .first()
        .map(|blocker| blocked(blocker).message);
    Ok(json!({
        "commit": plan.basis.commit.id,
        "message": plan.basis.message,
        "later_commits": plan.basis.later.len(),
        "possible": blocker.is_none(),
        "blocked_by": blocker,
        "files": files,
    }))
}

/// The blocks of one file of the commit, numbered as `split` takes them.
pub fn split_blocks(
    repo: &Repository,
    commit: &str,
    path: &str,
    cursor: Option<&str>,
    size: (usize, usize),
) -> Result<Value> {
    gitxium_core::repo::check_revision(commit)?;
    let id = repo.resolve(commit)?;
    blocks::view(repo, &DiffSource::Commit { id }, path, cursor, size)
}

fn piece(
    plan: &SplitPlan,
    wanted: &PieceParams,
    taken: &mut HashSet<(usize, usize, usize)>,
) -> Result<SplitPiece> {
    let path = &wanted.path;
    let (ix, file) = plan
        .files
        .iter()
        .enumerate()
        .find(|(_, file)| file.change.path == *path)
        .ok_or_else(|| GitError::new(ErrorCode::NotFound, format!("the commit does not change {path}")))?;
    let all = if is_divisible(file) {
        changed_lines(file)
    } else {
        vec![]
    };
    let whole = wanted.blocks.is_empty() && wanted.lines.is_empty();
    if !whole && all.is_empty() {
        return Err(GitError::invalid(format!("{path} can only be taken as a whole")));
    }
    let lines: Vec<(usize, usize)> = if whole {
        all.into_iter()
            .filter(|(block, line)| !taken.contains(&(ix, *block, *line)))
            .collect()
    } else {
        let unknown = wanted.blocks.iter().any(|block| *block >= file.hunks.len())
            || wanted.lines.iter().any(|line| !all.contains(line));
        if unknown {
            return Err(
                GitError::invalid(format!("{path} has no such block or changed line"))
                    .with_hint("Use the numbers of the listing for this commit and file."),
            );
        }
        all.into_iter()
            .filter(|line| wanted.blocks.contains(&line.0) || wanted.lines.contains(line))
            .collect()
    };
    for (block, line) in &lines {
        if !taken.insert((ix, *block, *line)) {
            return Err(GitError::invalid(format!(
                "line {line} of block {block} in {path} is in two parts"
            )));
        }
    }
    Ok(SplitPiece {
        file: ix,
        header: if whole { has_header(file) } else { wanted.header },
        lines,
    })
}

/// Replaces a commit by several. What the parts leave becomes the last one, with the message `rest`, or else the old one.
pub fn split(repo: &Repository, commit: &str, parts: &[PartParams], rest: Option<&str>) -> Result<Operation> {
    gitxium_core::repo::check_revision(commit)?;
    let plan = repo.split_plan(commit)?;
    check_plan(&plan.basis)?;
    let mut taken = HashSet::new();
    let parts = parts
        .iter()
        .map(|part| {
            let files = part.files.iter();
            Ok(SplitPart {
                message: part.message.clone(),
                pieces: files
                    .map(|file| piece(&plan, file, &mut taken))
                    .collect::<Result<_>>()?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(CommitEdit::Split {
        rest: rest.map_or_else(|| plan.basis.message.clone(), str::to_owned),
        plan: Box::new(plan),
        parts,
    }
    .into())
}

/// Makes what is staged a part of an older commit.
pub fn amend_into(repo: &Repository, commit: &str, allow_secrets: bool) -> Result<Operation> {
    gitxium_core::repo::check_revision(commit)?;
    let plan = repo.amend_plan(commit)?;
    check_plan(&plan.basis)?;
    Ok(CommitEdit::AmendInto {
        plan: Box::new(plan),
        allow_secrets,
    }
    .into())
}

impl CommitEdit {
    fn basis(&self) -> &EditPlan {
        match self {
            Self::Split { plan, .. } => &plan.basis,
            Self::AmendInto { plan, .. } => &plan.basis,
        }
    }
}

impl Step for CommitEdit {
    fn action(&self) -> &'static str {
        match self {
            Self::Split { .. } => "commit.split",
            Self::AmendInto { .. } => "commit.amend_into",
        }
    }

    fn target(&self) -> String {
        self.basis().commit.subject.clone()
    }

    fn risk(&self) -> Risk {
        Risk::Caution
    }

    fn watched(&self) -> Vec<Watch> {
        vec![Watch::Head, Watch::Index(vec![]), Watch::Ongoing]
    }

    fn moves(&self) -> Moves {
        Moves::current()
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        let basis = self.basis();
        let id = short(&basis.commit.id);
        match self {
            Self::Split { plan, parts, rest } => {
                preview.commits = listed(repo.split_preview(plan, parts, rest)?.map_err(GitError::from)?);
                preview.files = plan.files.iter().map(|file| file.change.clone()).collect();
                preview.summary = format!("replace {id} by {} commits", preview.commits.len());
                preview
                    .notes
                    .push("`commits` are the new ones, oldest first. No file changes.".into());
            }
            Self::AmendInto { plan, .. } => {
                preview.files = plan.files.clone();
                preview.findings = plan.findings.clone();
                preview.commits = listed([basis.commit.clone()]);
                preview.summary = format!("add {} staged file(s) to {id}", plan.files.len());
            }
        }
        preview.notes.push(format!(
            "{} later commit(s) are carried over and get new IDs. No hooks run.",
            basis.later.len()
        ));
        if basis.signed > 0 {
            preview
                .notes
                .push(format!("{} signature(s) are lost.", basis.signed));
        }
        if !basis.kept_by.is_empty() {
            preview
                .notes
                .push(format!("The old commit stays in {}.", basis.kept_by.join(", ")));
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
        let done: Rewritten = match self {
            Self::Split { plan, parts, rest } => repo.split_commit(plan, parts, rest)?,
            Self::AmendInto { plan, allow_secrets } => {
                if !allow_secrets {
                    refuse_secrets(&plan.findings)?;
                }
                repo.amend_into(plan)?
            }
        };
        Ok(json!({ "commits": listed(done.after), "same_files": done.same_files }))
    }

    fn next_step(&self) -> Option<&'static str> {
        Some("Look at the history and run the project's tests before pushing.")
    }
}

/// The stash with this ID, or at this position.
pub fn find_stash(repo: &Repository, id: Option<&str>, index: usize) -> Result<Stash> {
    let known = |stash: &Stash| match id {
        Some(id) => id.len() >= 7 && stash.id.starts_with(id),
        None => stash.index == index,
    };
    repo.stashes()?.into_iter().find(known).ok_or_else(|| {
        let name = id.map_or_else(|| index.to_string(), str::to_owned);
        GitError::new(ErrorCode::NotFound, format!("no stash {name}")).with_hint("List the stashes again.")
    })
}

#[derive(Debug)]
pub enum StashStep {
    Push(StashOptions),
    Lines {
        path: String,
        selection: LineSelection,
        seen: Vec<Hunk>,
        message: Option<String>,
    },
    TakeFile {
        id: String,
        path: String,
    },
    Branch {
        id: String,
        name: String,
    },
}

/// Puts aside only the chosen blocks or lines of one file.
pub fn stash_lines(
    repo: &Repository,
    path: &str,
    choice: &Choice,
    message: Option<String>,
) -> Result<Operation> {
    let diff = blocks::load(repo, &DiffSource::Unstaged, path)?;
    let (selection, seen) = choice.of(&diff)?;
    Ok(StashStep::Lines {
        path: path.to_owned(),
        selection,
        seen,
        message,
    }
    .into())
}

pub fn stash_paths(options: StashOptions) -> Result<Operation> {
    options.paths.iter().try_for_each(|path| check_path(path))?;
    Ok(StashStep::Push(options).into())
}

/// The files of a stash; those Git did not know are in a commit of their own.
pub fn stash_source(repo: &Repository, stash: &Stash, untracked: bool) -> Result<DiffSource> {
    let id = &stash.id;
    Ok(if untracked {
        DiffSource::Commit {
            id: repo.resolve(&format!("{id}^3"))?,
        }
    } else {
        DiffSource::Range {
            from: repo.resolve(&format!("{id}^1"))?,
            to: id.clone(),
            three_dot: false,
        }
    })
}

impl Step for StashStep {
    fn action(&self) -> &'static str {
        match self {
            Self::Push(_) => "stash.push",
            Self::Lines { .. } => "stash.lines",
            Self::TakeFile { .. } => "stash.restore_file",
            Self::Branch { .. } => "stash.branch",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::Push(options) => options
                .message
                .clone()
                .unwrap_or_else(|| options.paths.join(", ")),
            Self::Lines { path, .. } | Self::TakeFile { path, .. } => path.clone(),
            Self::Branch { name, .. } => name.clone(),
        }
    }

    fn risk(&self) -> Risk {
        Risk::Caution
    }

    fn watched(&self) -> Vec<Watch> {
        let these = |paths: Vec<String>| vec![Watch::Head, Watch::Index(paths.clone()), Watch::Files(paths)];
        match self {
            Self::Push(options) => these(options.paths.clone()),
            Self::Lines { path, .. } => these(vec![path.clone()]),
            Self::TakeFile { id, path } => {
                let mut all = these(vec![path.clone()]);
                all.push(Watch::Revision(id.clone()));
                all
            }
            Self::Branch { id, name } => {
                let mut all = these(vec![]);
                all.extend([
                    Watch::Revision(id.clone()),
                    Watch::Revision(format!("refs/heads/{name}")),
                ]);
                all
            }
        }
    }

    fn moves(&self) -> Moves {
        match self {
            Self::Branch { name, .. } => Moves::names([name.clone()]),
            _ => Moves::default(),
        }
    }

    fn validate(&self) -> Result<()> {
        match self {
            Self::TakeFile { path, .. } => check_path(path),
            Self::Branch { name, .. } => gitxium_core::repo::check_revision(name),
            _ => Ok(()),
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        match self {
            Self::Push(options) => {
                let status = repo.status()?;
                let mut files = matching(status.staged, &options.paths);
                for file in matching(status.unstaged, &options.paths) {
                    if !files.iter().any(|known| known.path == file.path) {
                        files.push(file);
                    }
                }
                preview.summary = format!("put changes in {} file(s) aside", files.len());
                preview.files = files;
                if options.keep_index {
                    preview.notes.push("What is staged stays staged as well.".into());
                }
            }
            Self::Lines { path, selection, .. } => {
                let count = match selection {
                    LineSelection::Hunks(blocks) => format!("{} block(s)", blocks.len()),
                    LineSelection::Lines(lines) => format!("{} line(s)", lines.len()),
                };
                preview.summary = format!("put {count} of {path} aside");
            }
            Self::TakeFile { id, path } => {
                if !repo.stash_files(id)?.iter().any(|file| file.change.path == *path) {
                    return Err(GitError::new(
                        ErrorCode::NotFound,
                        format!("{path} is not in this stash"),
                    ));
                }
                preview.summary = format!("take {path} out of the stash; the stash stays");
            }
            Self::Branch { id, name } => {
                preview.files = repo
                    .stash_files(id)?
                    .into_iter()
                    .map(|file| file.change)
                    .collect();
                preview.summary =
                    format!("start {name} where the stash was made, and bring its changes back there");
                preview
                    .notes
                    .push("The stash is dropped once that worked.".into());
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
            Self::Push(options) => repo.stash_with(options)?,
            Self::Lines {
                path,
                selection,
                seen,
                message,
            } => repo.stash_lines(path, selection, seen, message.as_deref())?,
            Self::TakeFile { id, path } => repo.stash_restore_file(id, path)?,
            Self::Branch { id, name } => repo.stash_branch(id, name)?,
        }
        Ok(Value::Null)
    }
}

#[derive(Debug)]
pub enum Chore {
    DiscardLines {
        path: String,
        selection: LineSelection,
        seen: Vec<Hunk>,
    },
    Ignore(IgnorePreview),
    SetIdentity {
        name: String,
        email: String,
        /// For all repositories of the user.
        global: bool,
    },
    ClearIdentity,
    Rescue {
        name: String,
        id: String,
    },
    CleanSnapshots(CleaningPlan),
}

pub fn discard_lines(repo: &Repository, path: &str, choice: &Choice) -> Result<Operation> {
    let diff = blocks::load(repo, &DiffSource::Unstaged, path)?;
    let (selection, seen) = choice.of(&diff)?;
    Ok(Chore::DiscardLines {
        path: path.to_owned(),
        selection,
        seen,
    }
    .into())
}

pub fn ignore(repo: &Repository, path: &str, kind: IgnoreKind) -> Result<Operation> {
    check_path(path)?;
    Ok(Chore::Ignore(repo.preview_ignore(path, kind)?).into())
}

pub fn rescue(repo: &Repository, id: &str, name: &str) -> Result<Operation> {
    repo.check_ref_name("refs/heads/", name)?;
    // Accepts a short ID; core insists on the complete one
    let id = if matches!(id.len(), 40 | 64) {
        id.to_owned()
    } else {
        gitxium_core::repo::check_revision(id)?;
        repo.resolve(id)?
    };
    Ok(Chore::Rescue {
        name: name.to_owned(),
        id,
    }
    .into())
}

pub fn clean_snapshots(repo: &Repository, keep: usize, cancel: &Cancel) -> Result<Operation> {
    let plan = repo.inspect_cleaning(keep, cancel)?;
    if plan.operations.is_empty() {
        return Err(GitError::new(
            ErrorCode::NothingToCommit,
            format!("there are no more than {keep} operations"),
        )
        .with_hint("Nothing was removed. Keep fewer to free space."));
    }
    Ok(Chore::CleanSnapshots(plan).into())
}

impl Step for Chore {
    fn action(&self) -> &'static str {
        match self {
            Self::DiscardLines { .. } => "discard.lines",
            Self::Ignore(_) => "ignore.add",
            Self::SetIdentity { .. } => "identity.set",
            Self::ClearIdentity => "identity.clear",
            Self::Rescue { .. } => "rescue.branch",
            Self::CleanSnapshots(_) => "snapshots.clean",
        }
    }

    fn target(&self) -> String {
        match self {
            Self::DiscardLines { path, .. } => path.clone(),
            Self::Ignore(preview) => preview.rule.clone(),
            Self::SetIdentity { name, email, .. } => format!("{name} <{email}>"),
            Self::ClearIdentity => String::new(),
            Self::Rescue { name, .. } => name.clone(),
            Self::CleanSnapshots(plan) => format!("{} operation(s)", plan.operations.len()),
        }
    }

    fn risk(&self) -> Risk {
        match self {
            Self::Rescue { .. } => Risk::Safe,
            Self::CleanSnapshots(_) => Risk::Danger,
            _ => Risk::Caution,
        }
    }

    fn undoable(&self) -> bool {
        !matches!(
            self,
            Self::CleanSnapshots(_) | Self::SetIdentity { global: true, .. }
        )
    }

    fn scope(&self) -> Option<String> {
        match self {
            Self::CleanSnapshots(_) => Some("records of old operations; no files and no branches".into()),
            Self::SetIdentity { global: true, .. } => Some("the Git settings of this user".into()),
            _ => None,
        }
    }

    fn watched(&self) -> Vec<Watch> {
        match self {
            Self::DiscardLines { path, .. } => {
                let path = vec![path.clone()];
                vec![Watch::Index(path.clone()), Watch::Files(path)]
            }
            Self::Ignore(_) => vec![Watch::Files(vec![".gitignore".into()])],
            Self::SetIdentity { .. } | Self::ClearIdentity => vec![],
            Self::Rescue { name, .. } => vec![Watch::Revision(format!("refs/heads/{name}"))],
            Self::CleanSnapshots(_) => vec![Watch::Journal],
        }
    }

    fn moves(&self) -> Moves {
        match self {
            Self::Rescue { name, .. } => Moves::names([name.clone()]),
            _ => Moves::default(),
        }
    }

    fn preview(&self, repo: &Repository, _: &Cancel, preview: &mut Preview) -> Result<()> {
        let notes = &mut preview.notes;
        preview.summary = match self {
            Self::DiscardLines { path, .. } => format!("discard the chosen unstaged changes in {path}"),
            Self::Ignore(found) => {
                let mut hidden = found.hidden.clone();
                hidden.truncate(20);
                notes.push(format!(
                    "{} new file(s) will not be listed any more: {}",
                    found.hidden.len(),
                    hidden.join(", ")
                ));
                if !found.tracked.is_empty() {
                    notes.push(format!(
                        "{} matching file(s) are tracked already and stay so.",
                        found.tracked.len()
                    ));
                }
                format!("add the rule {} to .gitignore", found.rule)
            }
            Self::SetIdentity { global: true, .. } => {
                notes.push(
                    "This is a setting of the user for all repositories; undo does not cover it.".into(),
                );
                format!("make {} the author in all repositories", self.target())
            }
            Self::SetIdentity { .. } => format!("make {} the author in this repository", self.target()),
            Self::ClearIdentity => "go back to the author all repositories share".into(),
            Self::Rescue { name, id } => {
                preview.commits = recent_commits(repo, id, 1)?;
                format!("create {name} at {}", short(id))
            }
            Self::CleanSnapshots(plan) => {
                notes.push(format!(
                    "{} of them can still be undone now, and {} commit(s) are only in them.",
                    plan.undoable, plan.lost_commits
                ));
                notes.push(format!("All {} checkpoint(s) stay.", plan.checkpoints));
                format!(
                    "forget {} old operation(s) for good and keep the latest {}",
                    plan.operations.len(),
                    plan.keep
                )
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
            Self::DiscardLines {
                path,
                selection,
                seen,
            } => {
                repo.edit_seen_lines(LineEdit::Discard, path, selection, seen)?;
            }
            Self::Ignore(found) => {
                repo.add_ignore_rule(&found.rule)?;
                return Ok(json!({ "rule": found.rule, "hidden": found.hidden.len() }));
            }
            Self::SetIdentity { name, email, global } => {
                repo.set_identity(name, email, *global)?;
                // The repository's own author would win over the one just chosen for everything
                if *global && repo.identity_info()?.is_own() {
                    repo.clear_identity()?;
                }
            }
            Self::ClearIdentity => repo.clear_identity()?,
            Self::Rescue { name, id } => {
                repo.rescue_branch(name, id)?;
                return Ok(json!({ "commit": id }));
            }
            Self::CleanSnapshots(plan) => {
                repo.clean_snapshots(plan)?;
                return Ok(json!({ "removed": plan.operations.len(), "kept": plan.keep }));
            }
        }
        Ok(Value::Null)
    }
}
