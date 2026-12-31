//! Changing one commit that is not the latest: splitting it, or adding what is staged. Later commits are carried over.
//!
//! The new commits are complete before the branch moves. Neither operation writes a file of the worktree or an entry of
//! the index, so uncommitted work stays exactly as it is.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::PathBuf,
};

use crate::{
    error::{ErrorCode, GitError, Result},
    index::{check_editable, with_lines},
    journal::Raw,
    model::{ChangeKind, DiffOptions, DiffSource, FileChange, FileDiff, LineKind, Oid},
    rebuild::{Built, Entry, Obstacle, Rebuild, TreeChange, answer, texts},
    repo::Repository,
    rewrite::{CommitTitle, MAX_COMMITS, Rewritten},
    safety::Finding,
};

/// Files with more changed and unchanged lines than this can only be assigned as a whole.
const MAX_LINES: usize = 10_000;
/// Beyond this many lines in one commit, the remaining files can only be assigned as a whole.
const MAX_TOTAL_LINES: usize = 50_000;

/// Why a commit cannot be changed now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditBlocker {
    /// It does not belong to the history of the current branch.
    NotIncluded,
    /// It is a merge.
    Merge,
    /// Some remote-tracking branch contained it at the last fetch.
    Published,
    TooManyCommits,
    /// A merge, rebase or similar operation is unfinished, or files have conflicts.
    Ongoing,
    /// This other worktree has the same branch checked out.
    OtherWorktree(PathBuf),
    /// The history before it is missing in this shallow clone.
    Shallow,
    /// The commit has nothing that could be divided.
    NothingToSplit,
    NothingStaged,
    Obstacle(Obstacle),
}

/// A commit that is to be changed, and what depends on it. As it was when the plan was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditPlan {
    pub commit: CommitTitle,
    /// The complete message without trailing newlines.
    pub message: String,
    pub head: Oid,
    /// `None` when HEAD is detached.
    pub branch: Option<String>,
    /// Commits built on it, oldest first. They get new IDs.
    pub later: Vec<Oid>,
    /// How many of all these commits are signed. The new ones will not be.
    pub signed: usize,
    /// Other branches and folders that contain the commit and keep it as it is.
    pub kept_by: Vec<String>,
    pub blockers: Vec<EditBlocker>,
}

/// The parts a commit can be divided into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitPlan {
    pub basis: EditPlan,
    pub files: Vec<FileDiff>,
}

/// What a new commit takes from one file of the old one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitPiece {
    /// Position in `SplitPlan::files`.
    pub file: usize,
    /// The new name or mode, or all of a file that cannot be divided. See `has_header`.
    pub header: bool,
    /// Changed lines as `(hunk, line)`.
    pub lines: Vec<(usize, usize)>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitPart {
    pub message: String,
    pub pieces: Vec<SplitPiece>,
}

/// Staged changes that are to become part of an older commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmendPlan {
    pub basis: EditPlan,
    /// The staged content.
    pub staged: Oid,
    pub files: Vec<FileChange>,
    /// Secrets, large files and the like in what is staged. No hook gets to see it.
    pub findings: Vec<Finding>,
}

/// Whether single lines of the file can be assigned.
pub fn is_divisible(file: &FileDiff) -> bool {
    // The source of a copy may change in the same commit, so half a copy means nothing
    file.change.kind != ChangeKind::Copied && !file.hunks.is_empty() && check_editable(file).is_ok()
}

/// Whether the file has something to assign besides its lines: another name or mode, or all of it.
pub fn has_header(file: &FileDiff) -> bool {
    !is_divisible(file)
        || file.change.kind == ChangeKind::Renamed
        || (file.change.kind == ChangeKind::Modified && file.old_mode != file.new_mode)
}

/// The positions of all changed lines.
pub fn changed_lines(file: &FileDiff) -> Vec<(usize, usize)> {
    let hunks = file.hunks.iter().enumerate();
    hunks
        .flat_map(|(hunk, content)| {
            let lines = content.lines.iter().enumerate();
            lines
                .filter(|(_, line)| line.kind != LineKind::Context)
                .map(move |(line, _)| (hunk, line))
        })
        .collect()
}

/// New commits that exist only in a scratch folder so far.
struct Prepared {
    rebuild: Rebuild,
    head: Oid,
    parts: Vec<Oid>,
}

impl Repository {
    /// Works out how a commit could be split. Changes nothing.
    pub fn split_plan(&self, commit: &str) -> Result<SplitPlan> {
        let mut basis = self.edit_plan(commit)?;
        let mut files = vec![];
        if basis.blockers.is_empty() {
            let source = DiffSource::Commit {
                id: basis.commit.id.clone(),
            };
            let options = DiffOptions {
                max_lines: MAX_LINES,
                ..DiffOptions::default()
            };
            files = self.diff(&source, options)?;
            let mut total = 0;
            for file in &mut files {
                total += file.hunks.iter().map(|hunk| hunk.lines.len()).sum::<usize>();
                if file.truncated || total > MAX_TOTAL_LINES {
                    // An incomplete list must not be taken for the whole
                    file.truncated = true;
                    file.hunks.clear();
                }
            }
            let units: usize = files
                .iter()
                .map(|file| {
                    let lines = if is_divisible(file) {
                        changed_lines(file).len()
                    } else {
                        0
                    };
                    usize::from(has_header(file)) + lines
                })
                .sum();
            if units < 2 {
                basis.blockers.push(EditBlocker::NothingToSplit);
            }
        }
        Ok(SplitPlan { basis, files })
    }

    /// Tries the split without changing anything. Returns the new commits instead of the old one, oldest first.
    pub fn split_preview(
        &self,
        plan: &SplitPlan,
        parts: &[SplitPart],
        rest: &str,
    ) -> Result<std::result::Result<Vec<CommitTitle>, Obstacle>> {
        let prepared = match answer(self.prepare_split(plan, parts, rest))? {
            Ok(prepared) => prepared,
            Err(obstacle) => return Ok(Err(obstacle)),
        };
        prepared.rebuild.view.titles(&prepared.parts).map(Ok)
    }

    /// Replaces a commit by several. `parts` come first; what they leave becomes the last one, with the message `rest`.
    ///
    /// Fails with `StalePlan` when the branch is not as in `plan` any more. One step in the journal.
    pub fn split_commit(&self, plan: &SplitPlan, parts: &[SplitPart], rest: &str) -> Result<Rewritten> {
        self.recheck_edit(&plan.basis)?;
        refuse_blocked(&plan.basis)?;
        let prepared = self.prepare_split(plan, parts, rest)?;
        let expected = plan.basis.clone();
        self.adopt(
            ("commit.split", &plan.basis.commit.subject),
            &prepared.rebuild.view,
            (&plan.basis.head, &prepared.head),
            move |repo| repo.recheck_edit(&expected),
        )?;
        Ok(Rewritten {
            before: vec![plan.basis.commit.clone()],
            after: self.titles(&prepared.parts)?,
            same_files: true,
        })
    }

    fn prepare_split(&self, plan: &SplitPlan, parts: &[SplitPart], rest: &str) -> Built<Prepared> {
        if parts.is_empty() {
            return Err(GitError::invalid("there is only one commit").into());
        }
        let messages = parts.iter().map(|part| part.message.as_str()).chain([rest]);
        for (ix, message) in messages.enumerate() {
            if message.trim().is_empty() {
                return Err(Obstacle::NoMessage(ix).into());
            }
            if message.contains('\0') {
                return Err(GitError::invalid("a message contains a NUL character").into());
            }
        }
        let basis = &plan.basis;
        let id = &basis.commit.id;
        let mut rebuild = self.rebuild_after(basis)?;
        let commit = rebuild.commit(id)?.clone();
        let before = rebuild.tree(commit.parents.first())?;
        let mut parents = commit.parents.clone();
        let mut previous = before.clone();
        let mut created = vec![];
        let changes = Changes::new(rebuild.view.tree_changes(&before, &commit.tree)?);
        let mut taken: BTreeMap<usize, Taken> = BTreeMap::new();
        for (ix, part) in parts.iter().enumerate() {
            take(plan, &part.pieces, &mut taken)?;
            let entries = match changes.entries(&rebuild, plan, &taken)? {
                Ok(entries) => entries,
                Err(files) => return Err(Obstacle::Together { part: ix, files }.into()),
            };
            let tree = match rebuild.with_entries(&before, &entries)? {
                Ok(tree) => tree,
                Err(files) => {
                    return Err(Obstacle::Together {
                        part: ix,
                        files: texts(&files),
                    }
                    .into());
                }
            };
            if tree == previous {
                return Err(Obstacle::EmptyPart(ix).into());
            }
            let new = rebuild.write(id, &tree, &parents, Some(&part.message), false)?;
            parents = vec![new.clone()];
            created.push(new);
            previous = tree;
        }
        if previous == commit.tree {
            return Err(Obstacle::EmptyPart(parts.len()).into());
        }
        // An unchanged message keeps its bytes and its encoding
        let rest = Some(rest).filter(|rest| rest.trim_end() != basis.message);
        let last = rebuild.write(id, &commit.tree, &parents, rest, true)?;
        created.push(last.clone());
        rebuild.becomes(id, Some(last));
        let head = carry_later(&mut rebuild, basis)?;
        // The promise of a split, asked from git instead of taken from the bookkeeping above
        let view = &rebuild.view;
        let last = &created[created.len() - 1];
        if view.tree_id(last)? != view.tree_id(id)? || view.tree_id(&head)? != view.tree_id(&basis.head)? {
            return Err(GitError::new(
                ErrorCode::CommandFailed,
                "the new commits do not add up to the old one",
            )
            .with_hint("Nothing was changed.")
            .into());
        }
        Ok(Prepared {
            rebuild,
            head,
            parts: created,
        })
    }

    /// Works out whether what is staged can become part of an older commit. Changes nothing.
    pub fn amend_plan(&self, commit: &str) -> Result<AmendPlan> {
        let (mut basis, staged) = self.amend_basis(commit)?;
        let mut plan = AmendPlan {
            files: vec![],
            findings: vec![],
            staged,
            basis: basis.clone(),
        };
        if basis.blockers.is_empty() {
            plan.files = self.changed_files(&DiffSource::Staged)?;
            plan.findings = self.check_staged()?;
            if let Err(obstacle) = answer(self.prepare_amend(&basis, &plan.staged))? {
                basis.blockers.push(EditBlocker::Obstacle(obstacle));
                plan.basis = basis;
            }
        }
        Ok(plan)
    }

    /// Makes what is staged a part of an older commit. Files that are not staged stay as they are.
    ///
    /// Fails with `StalePlan` when the branch or the index is not as in `plan` any more. One step in the journal.
    pub fn amend_into(&self, plan: &AmendPlan) -> Result<Rewritten> {
        let expected = (plan.basis.clone(), plan.staged.clone());
        let recheck = move |repo: &Repository| {
            let (now, staged) = repo.amend_basis(&expected.0.commit.id)?;
            if staged != expected.1 {
                return Err(GitError::stale("what is staged"));
            }
            compare(&now, &expected.0)
        };
        refuse_blocked(&plan.basis)?;
        recheck(self)?;
        let prepared = self.prepare_amend(&plan.basis, &plan.staged)?;
        let old = &plan.basis.head;
        self.adopt_with(
            ("commit.amend_into", &plan.basis.commit.subject),
            &prepared.rebuild.view,
            (old, &prepared.head),
            // The new version is what is staged, so only the branch has to move
            true,
            recheck,
        )?;
        Ok(Rewritten {
            before: vec![plan.basis.commit.clone()],
            after: self.titles(&prepared.parts)?,
            same_files: self.tree_id(old)? == plan.staged,
        })
    }

    fn prepare_amend(&self, basis: &EditPlan, staged: &str) -> Built<Prepared> {
        let id = &basis.commit.id;
        let mut rebuild = self.rebuild_after(basis)?;
        if rebuild.staged()? != staged {
            return Err(GitError::stale("what is staged").into());
        }
        let commit = rebuild.commit(id)?.clone();
        let latest = rebuild.tree(Some(&basis.head))?;
        let tree = rebuild.transfer(id, &latest, staged, &commit.tree)?;
        if tree == rebuild.tree(commit.parents.first())? {
            return Err(Obstacle::Emptied(basis.commit.clone()).into());
        }
        let new = rebuild.write(id, &tree, &commit.parents, None, true)?;
        rebuild.becomes(id, Some(new.clone()));
        let head = carry_later(&mut rebuild, basis)?;
        let result = rebuild.view.tree_id(&head)?;
        if result != staged {
            let changes = rebuild.view.tree_changes(&result, staged)?;
            let files: Vec<Raw> = changes.into_iter().map(|change| change.path).collect();
            return Err(Obstacle::OtherResult(texts(&files)).into());
        }
        Ok(Prepared {
            rebuild,
            head,
            parts: vec![new],
        })
    }

    fn amend_basis(&self, commit: &str) -> Result<(EditPlan, Oid)> {
        let mut basis = self.edit_plan(commit)?;
        if !self.conflicted()?.is_empty() {
            if !basis.blockers.contains(&EditBlocker::Ongoing) {
                basis.blockers.push(EditBlocker::Ongoing);
            }
            return Ok((basis, String::new()));
        }
        // On a copy, because writing a tree updates the index
        let view = self.with_overlay(self.scratch_index(true)?);
        let staged = view
            .git()
            .writes()
            .args(["write-tree", "--missing-ok"])
            .run()?
            .line();
        if staged == self.tree_id(&basis.head)? {
            basis.blockers.push(EditBlocker::NothingStaged);
        }
        Ok((basis, staged))
    }

    fn edit_plan(&self, commit: &str) -> Result<EditPlan> {
        let id = self.resolve(commit)?;
        let head = self.resolve("HEAD")?;
        let branch = self.current_branch()?;
        let mut blockers = vec![];
        if self.ongoing_blocks() {
            blockers.push(EditBlocker::Ongoing);
        }
        let raw = self.raw_commits(std::slice::from_ref(&id))?;
        let visible = self.parents(&id)?;
        if raw.iter().any(|commit| commit.parents != visible) {
            blockers.push(EditBlocker::Shallow);
        }
        if visible.len() > 1 {
            blockers.push(EditBlocker::Merge);
        }
        let mut later = vec![];
        let mut signed = 0;
        if self.is_ancestor(&id, &head)? {
            let limit = format!("--max-count={MAX_COMMITS}");
            let range = format!("{id}..{head}");
            let output = self
                .git()
                .args(["rev-list", "--topo-order", "--reverse", "--ancestry-path"])
                .args([&limit, &range])
                .run()?
                .text();
            later = output.lines().map(str::to_owned).collect();
            // Together with the commit itself
            if later.len() >= MAX_COMMITS {
                blockers.push(EditBlocker::TooManyCommits);
                later.clear();
            }
            let all: Vec<Oid> = [id.clone()].into_iter().chain(later.iter().cloned()).collect();
            signed = self
                .raw_commits(&all)?
                .iter()
                .filter(|commit| commit.is_signed())
                .count();
        } else {
            blockers.push(EditBlocker::NotIncluded);
        }
        let own = self
            .git()
            .args(["rev-list", "--max-count=1", &id, "--not", "--remotes"])
            .run()?;
        if own.stdout.is_empty() {
            blockers.push(EditBlocker::Published);
        }
        if let Some(path) = self.branch_elsewhere(branch.as_deref())? {
            blockers.push(EditBlocker::OtherWorktree(path));
        }
        Ok(EditPlan {
            commit: self.title(&id)?,
            message: self.message_of(&id)?.trim_end().to_owned(),
            kept_by: self.other_holders(&id, branch.as_deref())?,
            head,
            branch,
            later,
            signed,
            blockers,
        })
    }

    /// Other local branches, tags and folders without a branch that have the commit in their history.
    pub(crate) fn other_holders(&self, commit: &str, branch: Option<&str>) -> Result<Vec<String>> {
        let own = branch.map(|branch| format!("refs/heads/{branch}"));
        let output = self
            .git()
            .args(["for-each-ref", "--format=%(refname)", "--contains", commit])
            .args(["refs/heads", "refs/tags"])
            .run()?
            .text();
        let mut holders: Vec<String> = output
            .lines()
            .filter(|name| Some(*name) != own.as_deref())
            .map(|name| {
                let short = name.strip_prefix("refs/heads/");
                short
                    .or(name.strip_prefix("refs/tags/"))
                    .unwrap_or(name)
                    .to_owned()
            })
            .collect();
        let here = crate::worktree::canonical(self.root());
        for worktree in self.worktrees()? {
            if let (None, Some(head)) = (&worktree.branch, &worktree.head)
                && crate::worktree::canonical(&worktree.path) != here
                && self.is_ancestor(commit, head)?
            {
                holders.push(worktree.path.display().to_string());
            }
        }
        Ok(holders)
    }

    fn recheck_edit(&self, expected: &EditPlan) -> Result<()> {
        compare(&self.edit_plan(&expected.commit.id)?, expected)
    }

    fn rebuild_after(&self, basis: &EditPlan) -> Result<Rebuild> {
        let mut commits = vec![basis.commit.id.clone()];
        commits.extend(basis.later.iter().cloned());
        Rebuild::new(self, &commits)
    }
}

fn compare(now: &EditPlan, expected: &EditPlan) -> Result<()> {
    if now == expected {
        return Ok(());
    }
    Err(GitError::stale("the branch or its commits"))
}

fn refuse_blocked(basis: &EditPlan) -> Result<()> {
    match basis.blockers.first() {
        None => Ok(()),
        Some(EditBlocker::Obstacle(obstacle)) => Err(obstacle.clone().into()),
        Some(_) => Err(GitError::invalid("this commit cannot be changed now")
            .with_hint("Preview it again to see what is in the way.")),
    }
}

/// Puts the later commits on the new version and returns the new end of the branch.
fn carry_later(rebuild: &mut Rebuild, basis: &EditPlan) -> Built<Oid> {
    for id in &basis.later {
        rebuild.carry(id)?;
    }
    let head = rebuild.now(&basis.head);
    head.ok_or_else(|| GitError::invalid("nothing would be left").into())
}

/// What the new commits up to some point take from a file.
#[derive(Default)]
struct Taken {
    header: bool,
    lines: BTreeSet<(usize, usize)>,
}

/// Adds the pieces of one more commit. Nothing may be taken twice.
fn take(plan: &SplitPlan, pieces: &[SplitPiece], taken: &mut BTreeMap<usize, Taken>) -> Result<()> {
    for piece in pieces {
        let file = plan
            .files
            .get(piece.file)
            .ok_or_else(|| GitError::invalid("there is no such file in the commit"))?;
        let name = &file.change.path;
        if piece.header && !has_header(file) || !piece.lines.is_empty() && !is_divisible(file) {
            return Err(GitError::invalid(format!("{name} cannot be divided like this")));
        }
        let own = taken.entry(piece.file).or_default();
        if piece.header && std::mem::replace(&mut own.header, true) {
            return Err(GitError::invalid(format!("{name} is assigned twice")));
        }
        for (hunk, line) in &piece.lines {
            let found = file.hunks.get(*hunk).and_then(|hunk| hunk.lines.get(*line));
            if found.is_none_or(|line| line.kind == LineKind::Context) {
                return Err(GitError::invalid(format!("{name} has no such changed line")));
            }
            if !own.lines.insert((*hunk, *line)) {
                return Err(GitError::invalid(format!("a line of {name} is assigned twice")));
            }
        }
    }
    taken.retain(|_, own| own.header || !own.lines.is_empty());
    Ok(())
}

/// What the old commit changed, by path.
struct Changes {
    by_path: HashMap<Raw, TreeChange>,
}

type Entries = Vec<(Raw, Option<Entry>)>;

impl Changes {
    fn new(changes: Vec<TreeChange>) -> Self {
        Self {
            by_path: changes
                .into_iter()
                .map(|change| (change.path.clone(), change))
                .collect(),
        }
    }

    /// Names in a diff are text, which is not always the real name.
    fn find(&self, name: &str) -> Result<&TreeChange> {
        if let Some(change) = self.by_path.get(&Raw::from(name)) {
            return Ok(change);
        }
        let mut same = self.by_path.values().filter(|change| change.path.text() == name);
        match (same.next(), same.next()) {
            (Some(only), None) => Ok(only),
            _ => Err(GitError::invalid(format!("the name of {name} is not clear"))
                .with_hint("Leave this file to the last commit.")),
        }
    }

    /// How the tree before the commit has to change, or the files that cannot be taken alone.
    fn entries(
        &self,
        rebuild: &Rebuild,
        plan: &SplitPlan,
        taken: &BTreeMap<usize, Taken>,
    ) -> Result<std::result::Result<Entries, Vec<String>>> {
        let mut gone: HashSet<Raw> = HashSet::new();
        let mut set: Vec<(Raw, Entry)> = vec![];
        for (ix, own) in taken {
            let file = &plan.files[*ix];
            let change = &file.change;
            let new = self.find(&change.path)?;
            let old = match &change.old_path {
                Some(path) if change.kind == ChangeKind::Renamed => self.find(path)?,
                _ => new,
            };
            let renamed = old.path != new.path;
            if !is_divisible(file) {
                if renamed {
                    gone.insert(old.path.clone());
                }
                match &new.new {
                    Some(entry) => set.push((new.path.clone(), entry.clone())),
                    None => {
                        gone.insert(new.path.clone());
                    }
                }
                continue;
            }
            let complete = own.lines.len() == changed_lines(file).len();
            let Some(after) = &new.new else {
                // A deleted file stays until its last line is taken
                let before = required(&old.old, file)?;
                if complete {
                    gone.insert(old.path.clone());
                } else {
                    set.push((
                        old.path.clone(),
                        partial(rebuild, before, &before.mode, file, own)?,
                    ));
                }
                continue;
            };
            let Some(before) = &old.old else {
                // An added file exists from its first line on
                let entry = if complete {
                    after.clone()
                } else {
                    let empty = Entry {
                        mode: after.mode.clone(),
                        oid: rebuild.write_blob(vec![])?,
                    };
                    partial(rebuild, &empty, &after.mode, file, own)?
                };
                set.push((new.path.clone(), entry));
                continue;
            };
            let header = own.header || !has_header(file);
            let mode = if header { &after.mode } else { &before.mode };
            let entry = if complete {
                Entry {
                    mode: mode.clone(),
                    oid: after.oid.clone(),
                }
            } else {
                partial(rebuild, before, mode, file, own)?
            };
            if renamed && header {
                gone.insert(old.path.clone());
                set.push((new.path.clone(), entry));
            } else {
                set.push((old.path.clone(), entry));
            }
        }
        // Another file may still be in the place, for example when two files swapped their names
        let mut blocked = vec![];
        let mut placed = HashSet::new();
        for (path, _) in &set {
            let own = self.by_path.get(path);
            let replaces = own.is_some_and(|change| change.old.is_some());
            let expected = replaces && !gone.contains(path) && !self.is_edited(path, plan, taken);
            if expected || !placed.insert(path) {
                blocked.push(path.text());
            }
        }
        if !blocked.is_empty() {
            return Ok(Err(blocked));
        }
        let mut entries: Entries = set.into_iter().map(|(path, entry)| (path, Some(entry))).collect();
        entries.extend(
            gone.into_iter()
                .filter(|path| !entries.iter().any(|(other, _)| other == path))
                .map(|path| (path, None))
                .collect::<Vec<_>>(),
        );
        Ok(Ok(entries))
    }

    /// Whether a taken file had this very name before the commit, so that writing it is an edit.
    fn is_edited(&self, path: &Raw, plan: &SplitPlan, taken: &BTreeMap<usize, Taken>) -> bool {
        let name = path.text();
        taken.keys().any(|ix| {
            let change = &plan.files[*ix].change;
            match change.kind {
                ChangeKind::Renamed => change.old_path.as_ref() == Some(&name),
                ChangeKind::Copied | ChangeKind::Added => false,
                _ => change.path == name,
            }
        })
    }
}

fn required<'a>(entry: &'a Option<Entry>, file: &FileDiff) -> Result<&'a Entry> {
    entry.as_ref().ok_or_else(|| GitError::stale(&file.change.path))
}

fn partial(rebuild: &Rebuild, before: &Entry, mode: &str, file: &FileDiff, own: &Taken) -> Result<Entry> {
    let oid = if own.lines.is_empty() {
        before.oid.clone()
    } else {
        let lines: Vec<_> = own.lines.iter().copied().collect();
        rebuild.write_blob(with_lines(&rebuild.read_blob(&before.oid)?, file, &lines)?)?
    };
    Ok(Entry {
        mode: mode.to_owned(),
        oid,
    })
}

#[cfg(test)]
mod tests;
