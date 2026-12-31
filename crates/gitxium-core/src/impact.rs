//! What an operation that takes something away would change, worked out before it happens.
//!
//! An impact only reads. Its `state` stands for everything it is based on: carrying a change out with that state
//! fails with `StalePlan` as soon as the result would no longer be what was shown.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::PathBuf,
    slice,
};

use serde::{Deserialize, Serialize};

use crate::{
    commit::ResetMode,
    content::Entry,
    error::{ErrorCode, GitError, Result},
    index::{FROM_STDIN, LITERAL, clean_paths, covers, summary},
    integrate::OngoingKind,
    journal::{Blockers, IndexEntry, Raw, blocker, index_entries, nul_joined, nul_split, stamp},
    model::{JournalEntry, Oid},
    publish::PushCommit,
    repo::Repository,
};

/// Files and commits listed one by one; counts are always complete.
const MAX_FILES: usize = 200;
const MAX_REFS: usize = 20;
const MAX_COMMITS: usize = 20;

/// Something that can be previewed and then carried out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    /// Drops changes to files; an empty list means every changed file. With `staged`, staged changes go as well,
    /// back to the last commit.
    Discard {
        paths: Vec<String>,
        staged: bool,
    },
    /// Makes all files match a version; the history stays.
    RestoreVersion {
        revision: String,
    },
    /// Brings back one file from a version, in the folder only.
    RestoreFile {
        revision: String,
        path: String,
    },
    /// Stages one file as it was in a version; the folder stays.
    StageFile {
        revision: String,
        path: String,
    },
    /// Like `RestoreFile` for several files of one version, as one step.
    RestoreFiles {
        revision: String,
        paths: Vec<String>,
    },
    /// Like `StageFile` for several files of one version, as one step.
    StageFiles {
        revision: String,
        paths: Vec<String>,
    },
    /// Moves the current branch.
    Reset {
        revision: String,
        mode: ResetMode,
    },
    /// Takes back one operation, which must still be the next one to undo.
    Undo {
        id: String,
    },
    /// Goes back to how everything was before an operation.
    RestoreSnapshot {
        id: String,
    },
    DeleteBranch {
        name: String,
    },
    DeleteTag {
        name: String,
    },
    DeleteRemoteBranch {
        remote: String,
        branch: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileEffect {
    /// Not in the folder now, and there afterwards.
    Added,
    Overwritten,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileImpact {
    pub path: String,
    pub effect: FileEffect,
    /// The current content is in no commit.
    pub uncommitted: bool,
    pub untracked: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCounts {
    pub added: usize,
    pub overwritten: usize,
    pub deleted: usize,
    /// Of the overwritten and deleted files, how many hold content that is in no commit.
    pub uncommitted: usize,
    /// Of the overwritten and deleted files, how many git does not track.
    pub untracked: usize,
    /// Files whose staged version changes.
    pub staged: usize,
}

impl FileCounts {
    pub fn total(&self) -> usize {
        self.added + self.overwritten + self.deleted
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// Has to be resolved first.
    Conflicted,
    /// Contains a repository of its own, whose history no snapshot covers.
    NestedRepository,
}

/// A selected file the operation leaves alone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    pub path: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefImpact {
    /// Full name.
    pub name: String,
    pub from: Option<Oid>,
    pub to: Option<Oid>,
    /// Commits the ref no longer contains afterwards.
    pub leaving: usize,
    /// Of those, the ones no other branch, tag or remote has. Only the snapshot keeps them.
    pub orphaned: usize,
    /// The newest of the leaving commits.
    pub commits: Vec<PushCommit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorktreeEffect {
    /// Has the branch checked out, which rules the operation out.
    Blocks,
    /// Has a branch checked out, which therefore stays where it is.
    Keeps,
    /// The folder comes back.
    Returns,
    /// The folder is removed.
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeImpact {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub effect: WorktreeEffect,
}

/// What remains, or happens, on remotes. Nothing but `deletes` ever changes one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteImpact {
    /// Commits that go away here and that a remote is known to have; it keeps them.
    pub published: usize,
    /// Something was sent since the operation, and stays there.
    pub sent_since: bool,
    /// The remote branch that is deleted, as `remote/branch`.
    pub deletes: Option<String>,
    /// Remotes that call a branch of the deleted name their default.
    pub default_of: Vec<String>,
    /// The deleted branch tracked one that is gone. That alone does not mean the work was merged.
    pub upstream_gone: bool,
}

impl RemoteImpact {
    /// Whether going back here leaves the remote ahead.
    pub fn stays(&self) -> bool {
        self.published > 0 || self.sent_since
    }
}

/// What an operation does not cover, worth saying next to its effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit {
    /// Ignored files are neither changed nor saved.
    IgnoredFiles,
    /// Remotes are not touched.
    ThisComputer,
}

/// The complete effect of a `Change`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Impact {
    pub change: Change,
    /// The object acted on: a branch, the subject of a version, or the files.
    pub target: String,
    /// Identifies what this description is based on; needed to carry it out.
    pub state: String,
    pub undoable: bool,
    pub counts: FileCounts,
    /// The files that lose something come first; at most `MAX_FILES`.
    pub files: Vec<FileImpact>,
    pub skipped: Vec<Skipped>,
    pub refs: Vec<RefImpact>,
    /// The checked out branch as a full name, or a commit: before and after.
    pub head: Option<(String, String)>,
    /// Operations taken back, newest first.
    pub reverts: Vec<JournalEntry>,
    pub worktrees: Vec<WorktreeImpact>,
    /// An unfinished merge or similar is dropped.
    pub ends_operation: bool,
    /// Stashes, settings or an unfinished operation go back as well.
    pub other: bool,
    pub remote: RemoteImpact,
    pub limits: Vec<Limit>,
}

impl Impact {
    fn new(change: &Change) -> Self {
        Self {
            change: change.clone(),
            target: String::new(),
            state: String::new(),
            undoable: true,
            counts: FileCounts::default(),
            files: vec![],
            skipped: vec![],
            refs: vec![],
            head: None,
            reverts: vec![],
            worktrees: vec![],
            ends_operation: false,
            other: false,
            remote: RemoteImpact::default(),
            limits: vec![Limit::ThisComputer],
        }
    }

    /// The worktree that rules the operation out.
    pub fn blocked_by(&self) -> Option<&WorktreeImpact> {
        self.worktrees
            .iter()
            .find(|worktree| worktree.effect == WorktreeEffect::Blocks)
    }

    /// Whether nothing would be different afterwards, as far as described here.
    pub fn is_empty(&self) -> bool {
        self.counts == FileCounts::default()
            && self.refs.is_empty()
            && self.head.is_none()
            && self.reverts.is_empty()
            && !self.ends_operation
            && !self.other
            && self.remote.deletes.is_none()
    }

    fn set_files(&mut self, mut files: Vec<FileImpact>) {
        for file in &files {
            match file.effect {
                FileEffect::Added => self.counts.added += 1,
                FileEffect::Overwritten => self.counts.overwritten += 1,
                FileEffect::Deleted => self.counts.deleted += 1,
            }
            self.counts.uncommitted += usize::from(file.uncommitted);
            self.counts.untracked += usize::from(file.untracked);
        }
        files.sort_by(|a, b| {
            let rank = |file: &FileImpact| (!file.uncommitted, std::cmp::Reverse(file.effect));
            rank(a).cmp(&rank(b)).then_with(|| a.path.cmp(&b.path))
        });
        files.truncate(MAX_FILES);
        self.files = files;
        self.limits.push(Limit::IgnoredFiles);
    }
}

/// An impact together with what carrying it out needs.
struct Survey {
    impact: Impact,
    affected: Vec<Raw>,
    /// The version or object the change goes to, pinned.
    object: Oid,
}

type Changed = BTreeMap<Raw, FileEffect>;

impl Repository {
    /// Works out what a change would do. The repository stays as it is.
    pub fn inspect(&self, change: &Change) -> Result<Impact> {
        self.survey(change).map(|survey| survey.impact)
    }

    /// Carries out a change, provided it still does what the impact with this `state` said.
    pub fn carry_out(&self, change: &Change, state: &str) -> Result<()> {
        // These compare the plan itself under the lock, before anything is recorded
        match change {
            Change::Undo { id } => return self.undo_as(Some(id), Some(state)).map(drop),
            Change::RestoreSnapshot { id } => {
                return self.restore_snapshot_as(id, Some(state)).map(drop);
            }
            _ => {}
        }
        // A stale preview should not even leave a trace in the journal
        let survey = self.survey(change)?;
        if survey.impact.state != state {
            return Err(stale(change));
        }
        if let Some(worktree) = survey.impact.blocked_by() {
            return Err(GitError::new(
                ErrorCode::ConfirmationRequired,
                format!(
                    "{} is checked out in another worktree: {}",
                    worktree.branch.as_deref().unwrap_or("the branch"),
                    worktree.path.display()
                ),
            )
            .with_hint("Switch that worktree to another branch or remove it first."));
        }
        let known = self.only_if(Some(survey.impact.target.clone()), {
            let (change, state) = (change.clone(), state.to_owned());
            move |repo| {
                if repo.survey(&change)?.impact.state == state {
                    Ok(())
                } else {
                    Err(stale(&change))
                }
            }
        });
        match change {
            Change::Discard { .. } if survey.affected.is_empty() => {
                // An empty list would mean everything
                Err(GitError::new(ErrorCode::NotFound, "nothing to discard")
                    .with_hint("Refresh the status; the files may have been changed already."))
            }
            Change::Discard { staged, .. } => known.discard_files(&survey.affected, *staged),
            Change::RestoreVersion { .. } => known.restore_version(&survey.object),
            Change::RestoreFile { path, .. } => known.restore_files(&survey.object, slice::from_ref(path)),
            Change::RestoreFiles { paths, .. } => known.restore_files(&survey.object, paths),
            Change::StageFile { path, .. } => {
                known.stage_version_files(&survey.object, slice::from_ref(path))
            }
            Change::StageFiles { paths, .. } => known.stage_version_files(&survey.object, paths),
            Change::Reset { mode, .. } => known.reset(&survey.object, *mode),
            Change::Undo { .. } | Change::RestoreSnapshot { .. } => Ok(()),
            // The impact named the commits that exist only there
            Change::DeleteBranch { name } => known.delete_branch(name, true),
            Change::DeleteTag { name } => known.delete_tag(name),
            Change::DeleteRemoteBranch { remote, branch } => {
                known.delete_remote_branch_at(remote, branch, Some(&survey.object))
            }
        }
    }

    fn survey(&self, change: &Change) -> Result<Survey> {
        match change {
            Change::Discard { paths, staged } => self.survey_discard(change, paths, *staged),
            Change::RestoreVersion { revision } => {
                let target = self.resolve(revision)?;
                self.refuse_unfinished()?;
                self.guard_ignored(&target)?;
                let mut impact = Impact::new(change);
                impact.target = self.subject_of(&target)?;
                impact.counts.staged = self.staged_against(&target)?.len();
                self.survey_tree(impact, target)
            }
            Change::RestoreFile { revision, path } => {
                self.survey_files(change, revision, slice::from_ref(path))
            }
            Change::RestoreFiles { revision, paths } => self.survey_files(change, revision, paths),
            Change::StageFile { revision, path } => {
                self.survey_staging(change, revision, slice::from_ref(path))
            }
            Change::StageFiles { revision, paths } => self.survey_staging(change, revision, paths),
            Change::Reset { revision, mode } => self.survey_reset(change, revision, *mode),
            Change::Undo { id } => self.survey_return(change, id, true),
            Change::RestoreSnapshot { id } => self.survey_return(change, id, false),
            Change::DeleteBranch { name } => {
                self.check_ref_name("refs/heads/", name)?;
                self.survey_deletion(change, &format!("refs/heads/{name}"), name)
            }
            Change::DeleteTag { name } => {
                self.check_ref_name("refs/tags/", name)?;
                self.survey_deletion(change, &format!("refs/tags/{name}"), name)
            }
            Change::DeleteRemoteBranch { remote, branch } => {
                self.check_remote(remote)?;
                self.check_ref_name("refs/heads/", branch)?;
                let name = format!("{remote}/{branch}");
                let mut survey = self.survey_deletion(change, &format!("refs/remotes/{name}"), &name)?;
                survey.impact.undoable = false;
                survey.impact.limits.clear();
                survey.impact.remote = RemoteImpact {
                    deletes: Some(name),
                    ..RemoteImpact::default()
                };
                Ok(survey)
            }
        }
    }

    fn survey_discard(&self, change: &Change, paths: &[String], staged: bool) -> Result<Survey> {
        let mut chosen = clean_paths(paths)?;
        let conflicted = self.conflicted()?;
        let base = if staged {
            Some(self.head_or_empty_tree()?)
        } else {
            None
        };
        if let Some(base) = base.as_ref().filter(|_| !chosen.is_empty()) {
            // Taking back a staged rename also means bringing back the old name
            for (old, new) in self.staged_renames(base)? {
                if covers(&chosen, &new) && !covers(&chosen, &old) {
                    chosen.push(old);
                }
            }
        }
        let mut changed: Changed = self.changed_against(base.as_deref())?;
        let untracked: BTreeSet<Raw> = self.listed(&["-o", "--exclude-standard"])?.into_iter().collect();
        for path in &untracked {
            changed.entry(path.clone()).or_insert(FileEffect::Deleted);
        }
        let mut restaged = match &base {
            Some(base) => self.staged_against(base)?,
            None => vec![],
        };
        let selected = |path: &Raw| covers(&chosen, path);
        restaged.retain(|path| selected(path) && !conflicted.contains(path));
        changed.retain(|path, _| selected(path));

        let mut impact = Impact::new(change);
        impact.skipped = conflicted
            .iter()
            .filter(|path| selected(path))
            .map(|path| (path, SkipReason::Conflicted))
            // A trailing slash marks a nested repository
            .chain(
                changed
                    .keys()
                    .filter(|path| path.0.ends_with(b"/"))
                    .map(|path| (path, SkipReason::NestedRepository)),
            )
            .map(|(path, reason)| Skipped {
                path: path.text(),
                reason,
            })
            .collect();
        changed.retain(|path, _| !conflicted.contains(path) && !path.0.ends_with(b"/"));
        impact.counts.staged = restaged.len();
        let mut affected: BTreeSet<Raw> = changed.keys().cloned().collect();
        affected.extend(restaged);
        let affected: Vec<Raw> = affected.into_iter().collect();
        self.refuse_unsaveable(&affected)?;
        impact.target = summary(&affected);
        // Named only for the preview: discarding a link would take back everything that was in its place
        self.add_displaced(&mut changed)?;
        let files = changed
            .iter()
            .map(|(path, effect)| FileImpact {
                path: path.text(),
                effect: *effect,
                uncommitted: *effect != FileEffect::Added,
                untracked: *effect != FileEffect::Added && untracked.contains(path),
            })
            .collect();
        impact.set_files(files);
        self.finish_survey(impact, affected, base.unwrap_or_default())
    }

    /// All files going to `target`, as `reset --hard` and going back to a version do.
    fn survey_tree(&self, mut impact: Impact, target: Oid) -> Result<Survey> {
        let mut changed = self.changed_against(Some(&target))?;
        self.add_displaced(&mut changed)?;
        let uncommitted = self.uncommitted()?;
        let tracked: HashSet<Raw> = self.listed(&["-c"])?.into_iter().collect();
        let mut losing = vec![];
        let files = changed
            .iter()
            .map(|(path, effect)| {
                let present = *effect != FileEffect::Added;
                let untracked = present && !tracked.contains(path);
                let uncommitted = present && (untracked || uncommitted.contains(path));
                if uncommitted {
                    losing.push(path.clone());
                }
                FileImpact {
                    path: path.text(),
                    effect: *effect,
                    uncommitted,
                    untracked,
                }
            })
            .collect();
        self.refuse_unsaveable(&losing)?;
        impact.set_files(files);
        self.finish_survey(impact, changed.into_keys().collect(), target)
    }

    /// A file and a folder of the same name cannot both exist: git removes whichever is in the way, untracked files
    /// included. These belong to the effect as well.
    fn add_displaced(&self, changed: &mut Changed) -> Result<()> {
        let mut displaced = vec![];
        let mut folders = vec![];
        for (path, effect) in changed.iter() {
            match effect {
                FileEffect::Added => displaced.extend(self.file_in_the_way(path)),
                FileEffect::Overwritten if path.under(self.root()).is_dir() => folders.push(path.clone()),
                _ => {}
            }
        }
        if !folders.is_empty() {
            // Links to folders are files for git
            folders.retain(|path| !path.under(self.root()).is_symlink());
            for file in self.listed(&["-o", "--exclude-standard"])? {
                if folders
                    .iter()
                    .any(|path| covers(std::slice::from_ref(path), &file))
                {
                    displaced.push(file);
                }
            }
            for path in folders {
                changed.insert(path, FileEffect::Added);
            }
        }
        for path in displaced {
            changed.entry(path).or_insert(FileEffect::Deleted);
        }
        Ok(())
    }

    /// A file, or a link, where the path needs a folder.
    fn file_in_the_way(&self, path: &Raw) -> Option<Raw> {
        blocker(self.root(), path)
    }

    /// The entries that some paths have in a version, by path. Folders have none.
    fn entries_at(&self, commit: &str, paths: &[String]) -> Result<HashMap<Raw, Entry>> {
        let mut entries = HashMap::new();
        // Windows allows only about 32,000 characters in a command line
        for some in paths.chunks(50) {
            let output = self
                .git()
                .args([LITERAL, "ls-tree", "-z", "--full-tree", commit, "--"])
                .args(some.iter().map(|path| path.trim_end_matches('/')))
                .run()?;
            for record in nul_split(&output.stdout) {
                // <mode> <type> <object>\t<path>
                let Some(tab) = record.0.iter().position(|byte| *byte == b'\t') else {
                    continue;
                };
                let info = String::from_utf8_lossy(&record.0[..tab]).into_owned();
                let fields: Vec<&str> = info.split(' ').collect();
                if let [mode, kind, oid] = fields[..]
                    && kind != "tree"
                {
                    let (mode, oid) = (mode.to_owned(), oid.to_owned());
                    entries.insert(Raw::from(&record.0[tab + 1..]), Entry { mode, oid });
                }
            }
        }
        Ok(entries)
    }

    /// Each file with its entry in a version, in the given order. Fails when the version lacks one of them.
    fn recorded(&self, commit: &str, paths: &[String]) -> Result<Vec<(Raw, Entry)>> {
        let mut entries = self.entries_at(commit, paths)?;
        let found = clean_paths(paths)?.into_iter().zip(paths).map(|(raw, path)| {
            let entry = entries.remove(&raw).filter(|entry| !entry.is_submodule());
            let entry = entry.ok_or_else(|| {
                GitError::new(ErrorCode::NotFound, format!("that version has no file {path}"))
                    .with_hint("The file may have had another name then.")
            })?;
            Ok((raw, entry))
        });
        found.collect()
    }

    /// The objects Git would store for these files, compared with what is expected. Line endings are converted first,
    /// so that they do not count as a difference.
    fn unchanged<'a>(&self, files: &[(&'a Raw, &Oid)]) -> Result<HashSet<&'a Raw>> {
        // The list has one name per line, and a quote at the start has a meaning there
        let (listed, odd): (Vec<_>, Vec<_>) = files
            .iter()
            .partition(|(path, _)| !path.0.contains(&b'\n') && !path.0.starts_with(b"\""));
        let mut same = HashSet::new();
        if !listed.is_empty() {
            let mut input = vec![];
            for (path, _) in &listed {
                input.extend(&path.0);
                input.push(b'\n');
            }
            let output = self
                .git()
                .args(["hash-object", "--stdin-paths"])
                .stdin(input)
                .output()?;
            // One that cannot be read ends the list, and the rest counts as changed
            for ((path, object), found) in listed.iter().zip(output.text().lines()) {
                if *object == found {
                    same.insert(*path);
                }
            }
        }
        for (path, object) in odd {
            let output = self.git().args(["hash-object", "--", &path.text()]).output()?;
            if output.code == 0 && output.line() == *object {
                same.insert(path);
            }
        }
        Ok(same)
    }

    fn survey_staging(&self, change: &Change, revision: &str, paths: &[String]) -> Result<Survey> {
        let head = self.head_commit()?;
        let mut impact = Impact::new(change);
        let mut affected = vec![];
        let target = self.resolve(revision)?;
        let recorded = self.recorded(&target, paths)?;
        let committed = match &head {
            Some(head) => self.entries_at(head, paths)?,
            None => HashMap::new(),
        };
        let mut index: BTreeMap<Raw, Vec<(u8, Entry)>> = BTreeMap::new();
        for IndexEntry {
            stage,
            mode,
            oid,
            path,
            ..
        } in index_entries(self)?
        {
            index.entry(path).or_default().push((stage, Entry { mode, oid }));
        }
        for (path, (raw, wanted)) in paths.iter().zip(recorded) {
            let staged = index.get(&raw).map(Vec::as_slice).unwrap_or_default();
            if staged.iter().any(|(stage, _)| *stage != 0) {
                return Err(
                    GitError::new(ErrorCode::Conflict, format!("{path} has conflicts"))
                        .with_hint("Resolve them first."),
                );
            }
            // Entries below the path, or one that has the name of a parent folder, would be dropped from the index
            let below = Raw([&raw.0[..], b"/"].concat());
            let mut blocked = index
                .range(below.clone()..)
                .next()
                .is_some_and(|(path, _)| path.0.starts_with(&below.0));
            let slashes = raw.0.iter().enumerate().filter(|(_, byte)| **byte == b'/');
            for (end, _) in slashes {
                blocked |= index.contains_key(&Raw(raw.0[..end].to_vec()));
            }
            if blocked {
                return Err(GitError::new(
                    ErrorCode::AlreadyExists,
                    format!("a file and a folder would both be staged as {path}"),
                )
                .with_hint("Unstage or rename the other one first."));
            }
            let now = staged.first().map(|(_, entry)| entry);
            if now != Some(&wanted) {
                impact.counts.staged += 1;
                // Work that was staged and never committed would be gone
                if now.is_some() {
                    impact.counts.uncommitted += usize::from(committed.get(&raw) != now);
                }
            }
            affected.push(raw);
        }
        impact.target = summary(&affected);
        self.finish_survey(impact, affected, target)
    }

    /// Stages files of a version; the folder and everything else that is staged stay.
    pub(crate) fn stage_version_files(&self, revision: &str, paths: &[String]) -> Result<()> {
        self.restore_paths("restore_file.index", "--staged", revision, paths)
    }

    fn survey_files(&self, change: &Change, revision: &str, paths: &[String]) -> Result<Survey> {
        let target = self.resolve(revision)?;
        let recorded = self.recorded(&target, paths)?;
        let tracked: HashSet<Raw> = self.listed(&["-c"])?.into_iter().collect();
        let uncommitted = self.uncommitted()?;
        let mut affected = vec![];
        let mut files = vec![];
        let mut found = vec![];
        for (path, (raw, _)) in paths.iter().zip(&recorded) {
            let present = self.file_metadata(path)?;
            if present.as_ref().is_some_and(fs::Metadata::is_dir) {
                return Err(
                    GitError::new(ErrorCode::AlreadyExists, format!("{path} is a folder now"))
                        .with_hint("Rename the folder first."),
                );
            }
            if let Some(parent) = self.file_in_the_way(raw) {
                return Err(GitError::new(
                    ErrorCode::AlreadyExists,
                    format!("{} is in the way: a folder is needed there", parent.text()),
                )
                .with_hint("Rename that file first."));
            }
            found.push(present);
        }
        let names: Vec<&Raw> = recorded.iter().map(|(raw, _)| raw).collect();
        let untracked: Vec<&Raw> = names
            .iter()
            .zip(&found)
            .filter(|(raw, present)| present.is_some() && !tracked.contains(**raw))
            .map(|(raw, _)| *raw)
            .collect();
        let ignored: HashSet<Raw> = if untracked.is_empty() {
            HashSet::new()
        } else {
            let output = self
                .git()
                .args(["check-ignore", "-z", "--stdin"])
                .stdin(nul_joined(untracked))
                .output()?;
            nul_split(&output.stdout).collect()
        };
        let comparable: Vec<(&Raw, &Oid)> = recorded
            .iter()
            .zip(&found)
            .filter(|((_, entry), present)| {
                entry.mode != "120000" && present.as_ref().is_some_and(fs::Metadata::is_file)
            })
            .map(|((raw, entry), _)| (raw, &entry.oid))
            .collect();
        let unchanged = self.unchanged(&comparable)?;
        for ((path, raw), present) in paths.iter().zip(names).zip(&found) {
            let tracked = tracked.contains(raw);
            if ignored.contains(raw) {
                return Err(GitError::new(
                    ErrorCode::DirtyWorktree,
                    format!("an ignored file would be overwritten: {path}"),
                )
                .with_hint("Move this file away first; it is not part of any version."));
            }
            if !unchanged.contains(raw) {
                let untracked = present.is_some() && !tracked;
                files.push(FileImpact {
                    path: path.clone(),
                    effect: if present.is_some() {
                        FileEffect::Overwritten
                    } else {
                        FileEffect::Added
                    },
                    uncommitted: untracked || (present.is_some() && uncommitted.contains(raw)),
                    untracked,
                });
            }
            affected.push(raw.clone());
        }
        self.refuse_unsaveable(&affected)?;
        let mut impact = Impact::new(change);
        impact.target = summary(&affected);
        impact.set_files(files);
        self.finish_survey(impact, affected, target)
    }

    /// Writes files of a version into the folder; what is staged stays.
    pub(crate) fn restore_files(&self, revision: &str, paths: &[String]) -> Result<()> {
        self.restore_paths("restore_file", "--worktree", revision, paths)
    }

    fn restore_paths(&self, action: &str, place: &str, revision: &str, paths: &[String]) -> Result<()> {
        // Without paths git would take everything
        let paths = clean_paths(paths)?;
        if paths.is_empty() {
            return Err(GitError::invalid("no files to restore"));
        }
        self.mutate(action, &summary(&paths), |git| {
            git.args([LITERAL, "restore", place])
                .arg(format!("--source={revision}"))
                .args(FROM_STDIN)
                .stdin(nul_joined(&paths))
                .run()?;
            Ok(())
        })
    }

    fn survey_reset(&self, change: &Change, revision: &str, mode: ResetMode) -> Result<Survey> {
        let target = self.resolve(revision)?;
        let mut impact = Impact::new(change);
        impact.target = self.subject_of(&target)?;
        impact.ends_operation = mode != ResetMode::Soft
            && matches!(
                self.ongoing_kind(),
                Some(OngoingKind::Merge | OngoingKind::CherryPick | OngoingKind::Revert)
            );
        let branch = self.current_branch()?;
        let head = self.head_commit()?;
        if head.as_ref() != Some(&target) {
            let name = branch
                .as_ref()
                .map_or_else(|| "HEAD".to_owned(), |branch| format!("refs/heads/{branch}"));
            let moved = self.ref_impact(name, head, Some(target.clone()))?;
            impact.remote.published = self.published(&moved, &[])?;
            impact.refs.push(moved);
            if let Some(branch) = &branch {
                impact.worktrees = self.other_checkouts(branch)?;
            }
        }
        if mode != ResetMode::Soft {
            impact.counts.staged = self.staged_against(&target)?.len();
        }
        if mode == ResetMode::Hard {
            self.guard_ignored(&target)?;
            return self.survey_tree(impact, target);
        }
        self.finish_survey(impact, vec![], target)
    }

    fn survey_deletion(&self, change: &Change, name: &str, shown: &str) -> Result<Survey> {
        let object = self.object_of(name)?;
        let mut impact = Impact::new(change);
        impact.target = shown.to_owned();
        if let Some(branch) = name.strip_prefix("refs/heads/") {
            if self.current_branch()?.as_deref() == Some(branch) {
                impact.worktrees.push(WorktreeImpact {
                    path: self.root().to_owned(),
                    branch: Some(branch.to_owned()),
                    effect: WorktreeEffect::Blocks,
                });
            }
            impact.worktrees.extend(self.other_checkouts(branch)?);
            impact.remote.default_of = self.remotes_defaulting_to(branch)?;
            let track = self
                .git()
                .args(["for-each-ref", "--format=%(upstream:track)", name])
                .run()?
                .line();
            impact.remote.upstream_gone = track == "[gone]";
        }
        impact
            .refs
            .push(self.ref_impact(name.to_owned(), Some(object.clone()), None)?);
        self.finish_survey(impact, vec![], object)
    }

    fn survey_return(&self, change: &Change, id: &str, undo: bool) -> Result<Survey> {
        let outline = self.outline_return(id, undo)?;
        let mut impact = Impact::new(change);
        impact.target = outline.entry.target.clone();
        impact.reverts = outline.reverts;
        impact.counts.staged = outline.staged;
        let uncommitted = if self.is_bare() {
            HashSet::new()
        } else {
            let mut paths = self.uncommitted()?;
            paths.extend(self.listed(&["-o", "--exclude-standard"])?);
            paths
        };
        impact.set_files(
            outline
                .files
                .iter()
                .map(|(path, from, to)| FileImpact {
                    path: path.text(),
                    effect: match (from, to) {
                        (None, _) => FileEffect::Added,
                        (_, None) => FileEffect::Deleted,
                        _ => FileEffect::Overwritten,
                    },
                    uncommitted: from.is_some() && uncommitted.contains(path),
                    untracked: false,
                })
                .collect(),
        );
        for (name, from, to) in outline.refs.iter().take(MAX_REFS) {
            let moved = self.ref_impact(name.clone(), from.clone(), to.clone())?;
            impact.remote.published += self.published(&moved, &outline.remotes_then)?;
            impact.refs.push(moved);
        }
        impact.remote.sent_since = outline.sent_since;
        impact.other = outline.other;
        impact.head = outline.head;
        impact.worktrees = outline
            .kept
            .iter()
            .map(|branch| {
                Ok(WorktreeImpact {
                    path: self
                        .other_checkouts(branch)?
                        .pop()
                        .map_or_else(PathBuf::new, |worktree| worktree.path),
                    branch: Some(branch.clone()),
                    effect: WorktreeEffect::Keeps,
                })
            })
            .collect::<Result<_>>()?;
        let places = |paths: Vec<PathBuf>, effect| {
            paths.into_iter().map(move |path| WorktreeImpact {
                path,
                branch: None,
                effect,
            })
        };
        impact
            .worktrees
            .extend(places(outline.returned, WorktreeEffect::Returns));
        impact
            .worktrees
            .extend(places(outline.removed, WorktreeEffect::Removed));
        impact.state = outline.digest;
        Ok(Survey {
            impact,
            affected: vec![],
            object: Oid::new(),
        })
    }

    /// Derives the state from everything that decides the outcome, and from nothing else: an edit to a file the
    /// operation leaves alone must not void the preview.
    fn finish_survey(&self, mut impact: Impact, affected: Vec<Raw>, object: Oid) -> Result<Survey> {
        let mut basis = format!("{:?}\n{object}\n", impact.change);
        if !matches!(
            impact.change,
            Change::DeleteBranch { .. } | Change::DeleteTag { .. } | Change::DeleteRemoteBranch { .. }
        ) {
            basis.push_str(&format!(
                "{:?} {:?}\n",
                self.head_commit()?,
                self.current_branch()?
            ));
        }
        for reference in &impact.refs {
            basis.push_str(&format!(
                "{} {:?} {:?} {} {}\n",
                reference.name, reference.from, reference.to, reference.leaving, reference.orphaned
            ));
        }
        basis.push_str(&format!(
            "{:?}\n{:?}\n{:?}\n{} {:?}\n",
            impact.counts, impact.skipped, impact.worktrees, impact.ends_operation, impact.remote
        ));
        if !affected.is_empty() {
            // Staging leaves the folder alone
            if !matches!(
                impact.change,
                Change::StageFile { .. } | Change::StageFiles { .. }
            ) {
                for path in &affected {
                    basis.push_str(&format!("{path:?} {}\n", stamp(&path.under(self.root()))));
                }
            }
            let wanted: HashSet<&[u8]> = affected.iter().map(|path| path.0.as_slice()).collect();
            let staged = self.git().args(["ls-files", "-s", "-z"]).run()?;
            for record in staged.stdout.split(|byte| *byte == 0) {
                let path = record.splitn(2, |byte| *byte == b'\t').nth(1);
                if path.is_some_and(|path| wanted.contains(path)) {
                    basis.push_str(&String::from_utf8_lossy(record));
                    basis.push('\n');
                }
            }
        }
        impact.state = crate::fingerprint::digest(basis);
        Ok(Survey {
            impact,
            affected,
            object,
        })
    }

    fn listed(&self, args: &[&str]) -> Result<Vec<Raw>> {
        let output = self.git().args(["ls-files", "-z"]).args(args).run()?;
        Ok(nul_split(&output.stdout).collect())
    }

    /// Which tracked files differ on disk from a version, or from the index, and what taking them back does.
    fn changed_against(&self, base: Option<&str>) -> Result<Changed> {
        let mut git = self
            .git()
            .args(["diff", "--name-status", "-z", "--no-renames", "--no-ext-diff"])
            .arg("--ignore-submodules=all");
        if let Some(base) = base {
            git = git.arg(base);
        }
        let output = git.arg("--").run()?;
        let mut fields = nul_split(&output.stdout);
        let mut changed = Changed::new();
        let mut blockers = Blockers::new(self.root());
        while let (Some(status), Some(path)) = (fields.next(), fields.next()) {
            let effect = match status.0.first() {
                Some(b'A') => FileEffect::Deleted,
                // Missing for git, which also applies to a file that is only not tracked any more
                Some(b'D')
                    if blockers.of(&path).is_some()
                        || fs::symlink_metadata(path.under(self.root())).is_err() =>
                {
                    FileEffect::Added
                }
                _ => FileEffect::Overwritten,
            };
            changed.insert(path, effect);
        }
        Ok(changed)
    }

    fn staged_against(&self, base: &str) -> Result<Vec<Raw>> {
        let output = self
            .git()
            .args(["diff", "--cached", "--name-only", "-z", "--no-renames"])
            .args(["--no-ext-diff", base, "--"])
            .run()?;
        Ok(nul_split(&output.stdout).collect())
    }

    fn staged_renames(&self, base: &str) -> Result<Vec<(Raw, Raw)>> {
        let output = self
            .git()
            .args(["diff", "--cached", "--name-status", "-z", "-M", "--diff-filter=R"])
            .args(["--no-ext-diff", base, "--"])
            .run()?;
        let fields: Vec<Raw> = nul_split(&output.stdout).collect();
        Ok(fields
            .as_chunks()
            .0
            .iter()
            .map(|[_, old, new]| (old.clone(), new.clone()))
            .collect())
    }

    /// Tracked files whose current or staged content differs from the last commit.
    fn uncommitted(&self) -> Result<HashSet<Raw>> {
        let base = self.head_or_empty_tree()?;
        let mut paths: HashSet<Raw> = self.changed_against(Some(&base))?.into_keys().collect();
        paths.extend(self.staged_against(&base)?);
        Ok(paths)
    }

    fn refuse_unfinished(&self) -> Result<()> {
        if self.ongoing_kind().is_some() {
            return Err(GitError::new(
                ErrorCode::Conflict,
                "a merge, rebase or similar operation is still in progress",
            )
            .with_hint("Continue or abort it first."));
        }
        Ok(())
    }

    fn subject_of(&self, commit: &str) -> Result<String> {
        let (commits, _) = self.log_range(&["-1", commit], 1)?;
        Ok(commits
            .into_iter()
            .next()
            .map(|commit| commit.subject)
            .filter(|subject| !subject.is_empty())
            .unwrap_or_else(|| commit.to_owned()))
    }

    fn remotes_defaulting_to(&self, branch: &str) -> Result<Vec<String>> {
        let output = self
            .git()
            .args(["for-each-ref", "--format=%(refname)%00%(symref)", "refs/remotes"])
            .run()?
            .text();
        Ok(output
            .lines()
            .filter_map(|line| line.split_once('\0'))
            .filter_map(|(from, to)| {
                let prefix = from.strip_suffix("/HEAD")?;
                let default = to.strip_prefix(prefix)?.strip_prefix('/')?;
                (default == branch).then(|| prefix.trim_start_matches("refs/remotes/").to_owned())
            })
            .collect())
    }

    fn other_checkouts(&self, branch: &str) -> Result<Vec<WorktreeImpact>> {
        // The first entry is the worktree this handle belongs to only for the main one, so compare the folders
        let own = dunce::canonicalize(self.root()).ok();
        Ok(self
            .worktrees()?
            .into_iter()
            .filter(|worktree| worktree.branch.as_deref() == Some(branch))
            .filter(|worktree| dunce::canonicalize(&worktree.path).ok() != own)
            .map(|worktree| WorktreeImpact {
                path: worktree.path,
                branch: worktree.branch,
                effect: WorktreeEffect::Blocks,
            })
            .collect())
    }

    fn ref_impact(&self, name: String, from: Option<Oid>, to: Option<Oid>) -> Result<RefImpact> {
        let mut impact = RefImpact {
            name,
            from,
            to,
            leaving: 0,
            orphaned: 0,
            commits: vec![],
        };
        let Some(from) = impact.from.as_ref().filter(|from| self.is_commit(from)) else {
            return Ok(impact);
        };
        let kept = impact.to.as_ref().filter(|to| self.is_commit(to));
        let mut leaving = vec![from.clone()];
        leaving.extend(kept.map(|to| format!("^{to}")));
        let mut orphaned = leaving.clone();
        orphaned.push("--not".into());
        // The ref itself does not count as a place that keeps the commits
        for (kind, option) in [
            ("refs/heads/", "--branches"),
            ("refs/tags/", "--tags"),
            ("refs/remotes/", "--remotes"),
        ] {
            if let Some(own) = impact.name.strip_prefix(kind) {
                orphaned.push(format!("--exclude={own}"));
            }
            orphaned.push(option.into());
        }
        if impact.to.is_none() {
            orphaned.push("HEAD".into());
        }
        if self.head_commit()?.is_none() {
            orphaned.retain(|part| part != "HEAD");
        }
        if impact.to.is_some() {
            impact.orphaned = self.count(&orphaned, &[])?;
            let args: Vec<&str> = leaving.iter().map(String::as_str).collect();
            (impact.commits, impact.leaving) = self.log_range(&args, MAX_COMMITS)?;
        } else {
            // Deleting a ref only loses what nothing else contains
            let args: Vec<&str> = orphaned.iter().map(String::as_str).collect();
            (impact.commits, impact.leaving) = self.log_range(&args, MAX_COMMITS)?;
            impact.orphaned = impact.leaving;
        }
        Ok(impact)
    }

    /// Leaving commits that a remote has, except those it already had at `then`.
    fn published(&self, moved: &RefImpact, then: &[Oid]) -> Result<usize> {
        let Some(from) = moved.from.as_ref().filter(|from| self.is_commit(from)) else {
            return Ok(0);
        };
        // What is gone by now or is no commit is ignored; asking about each one would take a process per remote branch
        let ids = moved.to.iter().chain(then).filter(|id| !id.starts_with("ref: "));
        let mut all = vec![from.clone()];
        all.extend(ids.map(|id| format!("^{id}")));
        let known = ["--not".to_owned(), "--remotes".to_owned()];
        Ok(self.count(&[], &all)?.saturating_sub(self.count(&known, &all)?))
    }

    fn is_commit(&self, object: &str) -> bool {
        !object.starts_with("ref: ") && self.resolve(object).is_ok()
    }

    /// `listed` goes in through stdin: a repository may have more remote branches than fit on a command line.
    /// Older versions of git take only plain revisions there, so everything else stays an argument.
    fn count(&self, args: &[String], listed: &[String]) -> Result<usize> {
        Ok(self
            .git()
            .args(["rev-list", "--count", "--ignore-missing", "--stdin"])
            .args(args)
            .stdin(listed.join("\n") + "\n")
            .run()?
            .line()
            .parse()
            .unwrap_or(0))
    }

    /// Commits of a range, newest first; at most `limit`, with the complete count.
    pub(crate) fn log_range(&self, range: &[&str], limit: usize) -> Result<(Vec<PushCommit>, usize)> {
        let mut commits = vec![];
        let mut count = 0;
        self.git()
            .args([
                "log",
                "--no-show-signature",
                "--encoding=UTF-8",
                "--format=%H%x00%s",
            ])
            .args(range)
            .arg("--")
            .stream(b'\n', |line| {
                count += 1;
                if commits.len() < limit {
                    let line = String::from_utf8_lossy(line);
                    if let Some((id, subject)) = line.split_once('\0') {
                        commits.push(PushCommit {
                            id: id.to_owned(),
                            subject: subject.to_owned(),
                        });
                    }
                }
                true
            })?;
        Ok((commits, count))
    }
}

fn stale(change: &Change) -> GitError {
    GitError::stale(match change {
        Change::Discard { .. } => "the files to discard",
        Change::RestoreVersion { .. } | Change::RestoreFile { .. } | Change::RestoreFiles { .. } => {
            "the files to restore"
        }
        Change::StageFile { .. } | Change::StageFiles { .. } => "the staged content",
        Change::Reset { .. } => "the branch or the files",
        Change::Undo { .. } | Change::RestoreSnapshot { .. } => "what this step would restore",
        Change::DeleteBranch { .. } | Change::DeleteTag { .. } | Change::DeleteRemoteBranch { .. } => {
            "what would be deleted"
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{commit::CommitOptions, model::DiffSource, testing::TestRepo};

    fn discard(paths: &[&str], staged: bool) -> Change {
        Change::Discard {
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            staged,
        }
    }

    /// Everything a preview must leave alone.
    fn fingerprint_of(repo: &TestRepo) -> String {
        let mut text = repo.git(&["status", "--porcelain=v2", "--branch"]);
        text += &repo.git(&["for-each-ref"]);
        text += &repo.git(&["ls-files", "-s"]);
        text += &repo.git(&["stash", "list"]);
        for path in repo
            .git(&["-c", "core.quotePath=false", "ls-files", "-co"])
            .lines()
        {
            text += &format!("{path} {:?}\n", std::fs::read(repo.path().join(path)).ok());
        }
        text += &format!("{:?}", repo.repo.journal(100).unwrap());
        text
    }

    fn run(repo: &TestRepo, change: &Change) -> Impact {
        let before = fingerprint_of(repo);
        let impact = repo.repo.inspect(change).unwrap();
        assert_eq!(fingerprint_of(repo), before, "a preview changed something");
        // Agents get the same description
        let text = serde_json::to_string(&impact).unwrap();
        assert_eq!(serde_json::from_str::<Impact>(&text).unwrap(), impact);
        repo.repo.carry_out(change, &impact.state).unwrap();
        impact
    }

    fn effects(impact: &Impact) -> Vec<(&str, FileEffect, bool, bool)> {
        impact
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.effect, file.uncommitted, file.untracked))
            .collect()
    }

    fn code(result: Result<()>) -> ErrorCode {
        result.unwrap_err().code
    }

    /// `f` conflicts; `a` is edited, `b` staged and edited, `gone` deleted, `new` untracked.
    fn conflicted() -> TestRepo {
        let repo = TestRepo::new();
        for path in ["a", "b", "gone"] {
            repo.commit(path, "1\n", path);
        }
        repo.commit("f", "base\n", "base");
        repo.git(&["checkout", "-q", "-b", "side"]);
        repo.commit("f", "theirs\n", "theirs");
        repo.git(&["checkout", "-q", "main"]);
        repo.commit("f", "ours\n", "ours");
        assert!(
            repo.repo
                .merge("side", crate::integrate::MergeMode::Auto)
                .is_err()
        );
        repo.write("a", "2\n");
        repo.write("b", "staged\n");
        repo.git(&["add", "b"]);
        repo.write("b", "worktree\n");
        std::fs::remove_file(repo.path().join("gone")).unwrap();
        repo.write("new", "new\n");
        repo
    }

    #[test]
    fn discarding_a_batch_names_conflicts_and_is_one_step() {
        let repo = conflicted();
        let change = discard(&["a", "b", "f", "gone", "new"], true);
        let entries = repo.repo.journal(100).unwrap().len();
        let conflict = repo.read("f");
        let impact = run(&repo, &change);
        assert_eq!(
            effects(&impact),
            [
                ("new", FileEffect::Deleted, true, true),
                ("a", FileEffect::Overwritten, true, false),
                ("b", FileEffect::Overwritten, true, false),
                ("gone", FileEffect::Added, false, false),
            ]
        );
        assert_eq!(impact.counts.total(), 4);
        assert_eq!(
            impact.skipped,
            [Skipped {
                path: "f".into(),
                reason: SkipReason::Conflicted
            }]
        );
        assert!(impact.limits.contains(&Limit::IgnoredFiles));
        assert_eq!((repo.read("a"), repo.read("b")), ("1\n".into(), "1\n".into()));
        assert_eq!(repo.read("gone"), "1\n");
        assert!(!repo.path().join("new").exists());
        assert_eq!(repo.read("f"), conflict);
        assert!(repo.repo.ongoing_kind().is_some());
        // One entry, so one undo brings all of it back, staged version included
        assert_eq!(repo.repo.journal(100).unwrap().len(), entries + 1);
        repo.repo.undo().unwrap();
        assert_eq!(
            (repo.read("a"), repo.read("b")),
            ("2\n".into(), "worktree\n".into())
        );
        assert_eq!(repo.git(&["show", ":b"]), "staged");
        assert_eq!(repo.read("new"), "new\n");
        assert!(!repo.path().join("gone").exists());

        // Naming the conflicted file directly is refused as well
        assert_eq!(code(repo.repo.discard(&["f".into()])), ErrorCode::Conflict);
        assert_eq!(repo.read("f"), conflict);
        // Only conflicts selected: nothing to do, and certainly not everything
        let only = discard(&["f"], true);
        let impact = repo.repo.inspect(&only).unwrap();
        assert!(impact.is_empty());
        assert_eq!(
            code(repo.repo.carry_out(&only, &impact.state)),
            ErrorCode::NotFound
        );
        assert_eq!(repo.read("a"), "2\n");
    }

    #[test]
    fn discarding_takes_back_renames_and_keeps_what_is_staged_unless_told() {
        let repo = TestRepo::new();
        repo.commit("old", "one\ntwo\nthree\n", "one");
        repo.git(&["mv", "old", "new"]);
        run(&repo, &discard(&["new"], true));
        assert_eq!(repo.read("old"), "one\ntwo\nthree\n");
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
        repo.write("old", "staged\n");
        repo.git(&["add", "old"]);
        repo.write("old", "later\n");
        let impact = run(&repo, &discard(&["old"], false));
        assert_eq!(impact.counts.staged, 0);
        assert_eq!(repo.read("old"), "staged\n");
        // Before the first commit there is nothing to go back to
        let empty = TestRepo::new();
        empty.write("a", "a");
        empty.git(&["add", "a"]);
        let impact = run(&empty, &discard(&["a"], true));
        assert_eq!(impact.counts.deleted, 1);
        assert!(!empty.path().join("a").exists());
    }

    #[test]
    fn a_preview_is_void_once_a_listed_file_changes() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.commit("b", "1\n", "two");
        repo.write("a", "2\n");
        let change = discard(&["a"], true);
        let impact = repo.repo.inspect(&change).unwrap();
        // Something else changing is no reason to ask again
        repo.write("b", "2\n");
        assert_eq!(repo.repo.inspect(&change).unwrap().state, impact.state);
        repo.write("a", "3 longer\n");
        let entries = repo.repo.journal(100).unwrap();
        assert_eq!(
            code(repo.repo.carry_out(&change, &impact.state)),
            ErrorCode::StalePlan
        );
        assert_eq!(repo.read("a"), "3 longer\n");
        assert_eq!(repo.repo.journal(100).unwrap(), entries);
        // A new file joining a batch counts as well
        let every = discard(&[], true);
        let impact = repo.repo.inspect(&every).unwrap();
        repo.write("later", "later");
        assert_eq!(
            code(repo.repo.carry_out(&every, &impact.state)),
            ErrorCode::StalePlan
        );
        assert_eq!(repo.read("later"), "later");
    }

    #[test]
    fn a_change_between_check_and_start_is_caught_under_the_lock() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.write("a", "2\n");
        let path = repo.path().join("a");
        let guarded = repo.repo.only_if(None, move |_| {
            std::fs::write(&path, "newer")?;
            Err(GitError::stale("test"))
        });
        assert_eq!(code(guarded.discard(&[])), ErrorCode::StalePlan);
        assert_eq!(repo.read("a"), "newer");
    }

    #[test]
    fn going_back_to_a_version_names_what_is_lost() {
        let repo = TestRepo::new();
        repo.write(".gitignore", "*.log\n");
        repo.commit("old", "old\n", "one");
        repo.commit("same", "same\n", "two");
        let first = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["rm", "-q", "old"]);
        repo.commit("added", "added\n", "three");
        repo.write("same", "edited\n");
        repo.write("old", "untracked\n");
        repo.write("notes", "mine\n");
        repo.write("x.log", "log");
        let compared = repo
            .repo
            .changed_files(&DiffSource::Restoring { id: first.clone() })
            .unwrap();
        assert!(compared.iter().any(|file| file.path == "added"));
        let change = Change::RestoreVersion {
            revision: first.clone(),
        };
        let head = repo.git(&["rev-parse", "HEAD"]);
        let impact = run(&repo, &change);
        assert_eq!(impact.target, "two");
        assert_eq!(
            effects(&impact),
            [
                ("old", FileEffect::Overwritten, true, true),
                ("same", FileEffect::Overwritten, true, false),
                ("added", FileEffect::Deleted, false, false),
            ]
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert_eq!(
            (repo.read("old"), repo.read("same")),
            ("old\n".into(), "same\n".into())
        );
        assert_eq!(
            (repo.read("notes"), repo.read("x.log")),
            ("mine\n".into(), "log".into())
        );
        assert!(!repo.path().join("added").exists());
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("old"), "untracked\n");
        assert_eq!(repo.read("same"), "edited\n");
        // An ignored file in the way is refused before anything is asked
        repo.write("sub.log", "mine");
        repo.git(&["add", "-f", "sub.log"]);
        repo.git(&["commit", "-q", "-m", "log"]);
        let with_log = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["rm", "-q", "--cached", "sub.log"]);
        repo.git(&["commit", "-q", "-m", "no log"]);
        let change = Change::RestoreVersion { revision: with_log };
        repo.write("sub.log", "other");
        let error = repo.repo.inspect(&change).unwrap_err();
        assert_eq!(error.code, ErrorCode::DirtyWorktree);
        assert_eq!(repo.read("sub.log"), "other");
        // Nothing is lost when it is the same as in the version
        repo.write("sub.log", "mine");
        run(&repo, &change);
        assert_eq!(repo.read("sub.log"), "mine");
    }

    #[test]
    fn files_and_folders_in_the_way_are_named_or_refused() {
        let repo = TestRepo::new();
        repo.write(".gitignore", "*.log\n");
        repo.write("a", "file\n");
        repo.commit("d/b", "b\n", "one");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-q", "-m", "two"]);
        let version = repo.git(&["rev-parse", "HEAD"]);
        repo.git(&["rm", "-q", "a", "d/b"]);
        repo.git(&["commit", "-q", "-m", "three"]);
        repo.write("a/draft", "draft\n");
        repo.write("d", "plain\n");
        let change = Change::RestoreVersion {
            revision: version.clone(),
        };
        let file = Change::RestoreFile {
            revision: version,
            path: "d/b".into(),
        };
        assert_eq!(
            repo.repo.inspect(&file).unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        repo.write("a/x.log", "log");
        // Ignored files are in no snapshot, so losing one is refused
        assert_eq!(
            repo.repo.inspect(&change).unwrap_err().code,
            ErrorCode::DirtyWorktree
        );
        assert!(repo.repo.restore_version("HEAD~").is_err());
        assert_eq!(repo.read("a/x.log"), "log");
        fs::remove_file(repo.path().join("a/x.log")).unwrap();
        let impact = run(&repo, &change);
        assert_eq!(
            effects(&impact),
            [
                ("a/draft", FileEffect::Deleted, true, true),
                ("d", FileEffect::Deleted, true, true),
                ("a", FileEffect::Added, false, false),
                ("d/b", FileEffect::Added, false, false),
            ]
        );
        repo.repo.undo().unwrap();
        assert_eq!(
            (repo.read("a/draft"), repo.read("d")),
            ("draft\n".into(), "plain\n".into())
        );
    }

    /// T07: an old file is found and brought back on its own.
    #[test]
    fn one_file_of_an_old_version_comes_back_alone() {
        let repo = TestRepo::new();
        let old = repo.commit("笔记.md", "old\n", "one");
        repo.git(&["mv", "笔记.md", "notes.md"]);
        repo.git(&["commit", "-q", "-m", "renamed"]);
        repo.commit("notes.md", "new\n", "two");
        repo.write("draft", "draft\n");
        let head = repo.git(&["rev-parse", "HEAD"]);
        let restore = |path: &str| Change::RestoreFile {
            revision: old.clone(),
            path: path.into(),
        };
        assert_eq!(
            repo.repo.inspect(&restore("notes.md")).unwrap_err().code,
            ErrorCode::NotFound
        );
        let impact = run(&repo, &restore("笔记.md"));
        assert_eq!(effects(&impact), [("笔记.md", FileEffect::Added, false, false)]);
        assert_eq!(repo.read("笔记.md"), "old\n");
        assert_eq!(repo.read("notes.md"), "new\n");
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert!(repo.repo.inspect(&restore("笔记.md")).unwrap().is_empty());
        // Later edits elsewhere survive the undo
        repo.write("draft", "more\n");
        repo.repo.undo().unwrap();
        assert!(!repo.path().join("笔记.md").exists());
        assert_eq!(repo.read("draft"), "more\n");

        // Overwriting a file that is in no version says so
        repo.write("笔记.md", "mine\n");
        let impact = run(&repo, &restore("笔记.md"));
        assert_eq!(
            effects(&impact),
            [("笔记.md", FileEffect::Overwritten, true, true)]
        );
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("笔记.md"), "mine\n");
    }

    #[test]
    fn several_files_of_a_version_come_back_as_one_step() {
        let repo = TestRepo::new();
        repo.write("a", "a old\n");
        repo.write("[b]", "b old\n");
        let old = repo.commit("c", "c\n", "one");
        assert_eq!(repo.git(&["status", "--porcelain"]), "?? [b]\n?? a");
        repo.git(&["add", "-A"]);
        repo.git(&["commit", "-qm", "all"]);
        let all = repo.git(&["rev-parse", "HEAD"]);
        repo.write("a", "a new\n");
        repo.git(&["rm", "-q", "[b]"]);
        repo.git(&["commit", "-qam", "two"]);
        repo.write("a", "draft\n");
        let restore = |revision: &String, paths: &[&str]| Change::RestoreFiles {
            revision: revision.clone(),
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
        };
        // One that is not there keeps all of them from being touched
        assert!(repo.repo.inspect(&restore(&old, &["c", "a"])).is_err());
        let steps = repo.repo.journal(100).unwrap().len();
        let impact = run(&repo, &restore(&all, &["a", "[b]", "c"]));
        assert_eq!(
            effects(&impact),
            [
                ("a", FileEffect::Overwritten, true, false),
                ("[b]", FileEffect::Added, false, false)
            ]
        );
        assert_eq!(
            (repo.read("a"), repo.read("[b]")),
            ("a old\n".into(), "b old\n".into())
        );
        assert_eq!(repo.repo.journal(100).unwrap().len(), steps + 1);
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("a"), "draft\n");
        assert!(!repo.path().join("[b]").exists());

        let stage = Change::StageFiles {
            revision: all,
            paths: vec!["a".into(), "[b]".into()],
        };
        assert_eq!(run(&repo, &stage).counts.staged, 2);
        assert_eq!(repo.git(&["show", ":a"]), "a old");
        assert_eq!(repo.git(&["show", ":[b]"]), "b old");
        assert_eq!(repo.read("a"), "draft\n");
        let none = restore(&old, &[]);
        let state = repo.repo.inspect(&none).unwrap().state;
        assert!(repo.repo.carry_out(&none, &state).is_err());
    }

    #[test]
    fn restoring_never_replaces_a_folder_a_link_or_a_file_in_the_way() {
        let repo = TestRepo::new();
        let old = repo.commit("docs/a.md", "old\n", "one");
        repo.git(&["rm", "-rq", "docs"]);
        repo.commit("other", "x\n", "two");
        let restore = Change::RestoreFile {
            revision: old.clone(),
            path: "docs/a.md".into(),
        };
        let stage = Change::StageFile {
            revision: old,
            path: "docs/a.md".into(),
        };
        let code = |change| repo.repo.inspect(change).unwrap_err().code;
        repo.write("docs", "a file now\n");
        assert_eq!(code(&restore), ErrorCode::AlreadyExists);
        // The index does not know the file yet
        assert_eq!(repo.repo.inspect(&stage).unwrap().counts.staged, 1);
        repo.git(&["add", "docs"]);
        assert_eq!(code(&stage), ErrorCode::AlreadyExists);
        assert_eq!(repo.read("docs"), "a file now\n");
        #[cfg(unix)]
        {
            repo.git(&["rm", "-qf", "docs"]);
            let outside = tempfile::tempdir().unwrap();
            std::os::unix::fs::symlink(outside.path(), repo.path().join("docs")).unwrap();
            assert_eq!(code(&restore), ErrorCode::AlreadyExists);
            assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
        }
    }

    /// On file systems that ignore case, the old name leads to a file that has another name now.
    #[test]
    fn a_name_that_differs_only_in_case_is_announced_and_undone() {
        let repo = TestRepo::new();
        let old = repo.commit("Readme", "old\n", "one");
        repo.git(&["mv", "Readme", "moving"]);
        repo.git(&["mv", "moving", "README"]);
        repo.commit("README", "new\n", "two");
        if !repo.path().join("Readme").exists() {
            return;
        }
        let impact = run(
            &repo,
            &Change::RestoreFile {
                revision: old,
                path: "Readme".into(),
            },
        );
        assert_eq!(
            effects(&impact),
            [("Readme", FileEffect::Overwritten, true, true)]
        );
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("README"), "new\n");
        assert_eq!(repo.git(&["status", "--porcelain"]), "");
    }

    #[test]
    fn staging_an_old_file_touches_only_its_index_entry() {
        let repo = TestRepo::new();
        repo.commit("[a]", "old\n", "zero");
        let old = repo.commit("a", "old\n", "one");
        repo.commit("a", "new\n", "two");
        repo.write("other", "staged\n");
        repo.git(&["add", "other"]);
        repo.write("a", "draft\n");
        let head = repo.git(&["rev-parse", "HEAD"]);
        let stage = |path: &str| Change::StageFile {
            revision: old.clone(),
            path: path.into(),
        };
        let impact = run(&repo, &stage("a"));
        assert_eq!((impact.counts.staged, impact.counts.uncommitted), (1, 0));
        assert_eq!(repo.git(&["show", ":a"]), "old");
        assert_eq!(repo.git(&["show", ":other"]), "staged");
        assert_eq!(repo.read("a"), "draft\n");
        assert_eq!(repo.git(&["rev-parse", "HEAD"]), head);
        assert!(repo.repo.inspect(&stage("a")).unwrap().is_empty());
        // Names are taken literally
        assert!(repo.repo.inspect(&stage("[a]")).unwrap().is_empty());

        // Staged work that is in no commit is announced, and a preview it was not part of refused
        repo.write("a", "mine\n");
        let impact = repo.repo.inspect(&stage("a")).unwrap();
        repo.git(&["add", "a"]);
        assert_eq!(
            repo.repo.carry_out(&stage("a"), &impact.state).unwrap_err().code,
            ErrorCode::StalePlan
        );
        assert_eq!(run(&repo, &stage("a")).counts.uncommitted, 1);
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["show", ":a"]), "mine");
        assert_eq!(repo.git(&["show", ":other"]), "staged");
    }

    #[test]
    fn a_reset_names_commits_files_and_what_the_remote_keeps() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "1\n", "one");
        repo.commit("a", "2\n", "two");
        repo.add_origin();
        repo.commit("b", "3\n", "three");
        repo.write("a", "draft\n");
        repo.write("free", "free\n");
        let reset = |mode| Change::Reset {
            revision: first.clone(),
            mode,
        };
        let soft = repo.repo.inspect(&reset(ResetMode::Soft)).unwrap();
        assert_eq!(soft.counts, FileCounts::default());
        let mixed = repo.repo.inspect(&reset(ResetMode::Mixed)).unwrap();
        assert_eq!((mixed.counts.total(), mixed.counts.staged), (0, 2));
        let hard = run(&repo, &reset(ResetMode::Hard));
        assert_eq!(
            effects(&hard),
            [
                ("a", FileEffect::Overwritten, true, false),
                ("b", FileEffect::Deleted, false, false),
            ]
        );
        let moved = &hard.refs[0];
        assert_eq!(
            (moved.name.as_str(), moved.leaving, moved.orphaned),
            ("refs/heads/main", 2, 1)
        );
        assert_eq!(moved.commits[0].subject, "three");
        assert_eq!(hard.remote.published, 1);
        assert_eq!(repo.read("free"), "free\n");
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("a"), "draft\n");
        // A commit made in the meantime voids the preview
        let impact = repo.repo.inspect(&reset(ResetMode::Soft)).unwrap();
        repo.commit("c", "c", "four");
        assert_eq!(
            code(repo.repo.carry_out(&reset(ResetMode::Soft), &impact.state)),
            ErrorCode::StalePlan
        );
    }

    #[test]
    fn undo_is_described_and_tied_to_the_step_that_was_shown() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.add_origin();
        let next = |repo: &TestRepo| {
            let entries = repo.repo.journal(100).unwrap();
            Change::Undo {
                id: crate::journal::next_undo(&entries).unwrap().id.clone(),
            }
        };
        repo.write("a", "2\n");
        repo.git(&["add", "a"]);
        repo.repo.commit("two", &CommitOptions::default()).unwrap();
        let undo = next(&repo);
        let impact = repo.repo.inspect(&undo).unwrap();
        assert_eq!(
            (impact.reverts.len(), impact.reverts[0].action.as_str()),
            (1, "commit")
        );
        assert_eq!(impact.refs[0].leaving, 1);
        assert!(!impact.remote.stays());
        // Sent with plain git: the journal does not know, the remote branch does
        repo.git(&["push", "-q"]);
        let impact = repo.repo.inspect(&undo).unwrap();
        assert_eq!((impact.remote.published, impact.remote.sent_since), (1, false));
        assert!(impact.remote.stays());
        // Editing the file afterwards is not in the way: the commit did not touch it
        repo.write("other", "x");
        let again = repo.repo.inspect(&undo).unwrap();
        assert_eq!(again.state, impact.state);
        repo.repo.create_branch("side", None, false).unwrap();
        assert_eq!(
            code(repo.repo.carry_out(&undo, &impact.state)),
            ErrorCode::StalePlan
        );
        repo.repo.undo().unwrap();
        run(&repo, &undo);
        assert_eq!(repo.git(&["log", "-1", "--format=%s"]), "one");
        assert_eq!(repo.git(&["log", "-1", "--format=%s", "origin/main"]), "two");
    }

    #[test]
    fn undoing_a_pull_leaves_nothing_behind_on_the_remote() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        let origin = repo.add_origin();
        let other = repo.sibling("other");
        repo.git(&["clone", "-q", &origin.to_string_lossy(), &other.to_string_lossy()]);
        let other = Repository::open(&other).unwrap();
        for args in [
            &[
                "-c",
                "user.name=x",
                "-c",
                "user.email=x@y",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "theirs",
            ][..],
            &["push", "-q"],
        ] {
            other.git().writes().args(args).run().unwrap();
        }
        repo.repo
            .pull(
                crate::remote::PullMode::FastForward,
                &crate::runner::Cancel::new(),
                &mut |_| {},
            )
            .unwrap();
        let id = repo.repo.journal(1).unwrap()[0].id.clone();
        let impact = run(&repo, &Change::Undo { id });
        assert_eq!(impact.refs[0].leaving, 1);
        assert!(!impact.remote.stays());
    }

    #[test]
    fn a_file_edited_again_stops_undo_but_not_the_snapshot() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.write("a", "2\n");
        repo.repo.discard(&["a".into()]).unwrap();
        repo.write("a", "newer\n");
        let id = repo.repo.journal(1).unwrap()[0].id.clone();
        let error = repo.repo.inspect(&Change::Undo { id: id.clone() }).unwrap_err();
        assert_eq!(error.code, ErrorCode::ConfirmationRequired);
        let snapshot = Change::RestoreSnapshot { id };
        let shown = repo.repo.inspect(&snapshot).unwrap();
        assert_eq!(effects(&shown), [("a", FileEffect::Overwritten, true, false)]);
        repo.write("a", "newest\n");
        assert_eq!(
            code(repo.repo.carry_out(&snapshot, &shown.state)),
            ErrorCode::StalePlan
        );
        assert_eq!(repo.read("a"), "newest\n");
        run(&repo, &snapshot);
        assert_eq!(repo.read("a"), "2\n");
    }

    #[test]
    fn a_snapshot_takes_back_everything_since_and_can_expire() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        for name in ["x", "y", "z"] {
            repo.repo.create_branch(name, None, false).unwrap();
        }
        let entries = repo.repo.journal(10).unwrap();
        let change = |entry: &JournalEntry| Change::RestoreSnapshot { id: entry.id.clone() };
        let impact = repo.repo.inspect(&change(&entries[1])).unwrap();
        let targets: Vec<&str> = impact.reverts.iter().map(|entry| entry.target.as_str()).collect();
        assert_eq!(targets, ["z", "y"]);
        assert_eq!(impact.refs.len(), 2);
        repo.repo.prune_journal(1).unwrap();
        let error = repo
            .repo
            .carry_out(&change(&entries[2]), &impact.state)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::NotFound);
        assert!(error.hint.is_some());
        assert_eq!(repo.repo.refs().unwrap().len(), 4);
    }

    #[test]
    fn a_branch_used_elsewhere_is_named_and_left_alone() {
        let repo = TestRepo::new();
        let first = repo.commit("a", "1\n", "one");
        repo.repo.create_branch("side", None, false).unwrap();
        let elsewhere = repo.sibling("elsewhere");
        repo.git(&["worktree", "add", "-q", &elsewhere.to_string_lossy(), "side"]);
        let delete = |name: &str| Change::DeleteBranch { name: name.into() };
        for name in ["side", "main"] {
            let impact = repo.repo.inspect(&delete(name)).unwrap();
            assert!(impact.blocked_by().is_some());
            assert_eq!(
                code(repo.repo.carry_out(&delete(name), &impact.state)),
                ErrorCode::ConfirmationRequired
            );
        }
        // A restore cannot move it either, and says which worktree is the reason
        let id = repo.repo.checkpoint("before").unwrap().id;
        let other = Repository::open(&elsewhere).unwrap();
        other
            .git()
            .writes()
            .args(["commit", "-q", "--allow-empty", "-m", "elsewhere"])
            .run()
            .unwrap();
        let impact = repo.repo.inspect(&Change::RestoreSnapshot { id }).unwrap();
        assert_eq!(impact.worktrees.len(), 1);
        assert_eq!(impact.worktrees[0].effect, WorktreeEffect::Keeps);
        assert!(impact.refs.is_empty());
        assert_ne!(repo.git(&["rev-parse", "side"]), first);
    }

    #[test]
    fn deleting_names_the_commits_only_this_ref_has() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        let origin = repo.add_origin();
        repo.git(&["checkout", "-q", "-b", "side"]);
        repo.commit("b", "b", "only here");
        repo.repo.create_tag("v1", "HEAD", Some("note")).unwrap();
        repo.git(&["push", "-q", "origin", "side"]);
        repo.git(&["checkout", "-q", "main"]);
        let branch = Change::DeleteBranch { name: "side".into() };
        let tag = Change::DeleteTag { name: "v1".into() };
        let remote = Change::DeleteRemoteBranch {
            remote: "origin".into(),
            branch: "side".into(),
        };
        assert_eq!(repo.repo.inspect(&branch).unwrap().refs[0].orphaned, 0);
        let impact = repo.repo.inspect(&remote).unwrap();
        assert_eq!(impact.remote.deletes.as_deref(), Some("origin/side"));
        assert!(!impact.undoable && impact.limits.is_empty());
        repo.repo.carry_out(&remote, &impact.state).unwrap();
        assert_eq!(
            crate::runner::Git::at(&origin)
                .args(["for-each-ref", "--format=%(refname:short)"])
                .run()
                .unwrap()
                .line(),
            "main"
        );
        run(&repo, &tag);
        let impact = run(&repo, &branch);
        assert_eq!((impact.refs[0].leaving, impact.refs[0].orphaned), (1, 1));
        assert_eq!(impact.refs[0].commits[0].subject, "only here");
        repo.repo.undo().unwrap();
        assert_eq!(repo.git(&["log", "-1", "--format=%s", "side"]), "only here");
    }

    #[test]
    fn deleting_tells_about_the_default_branch_and_a_lost_upstream() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        repo.add_origin();
        repo.git(&["remote", "set-head", "origin", "main"]);
        repo.git(&["switch", "-qc", "topic"]);
        repo.git(&["push", "-qu", "origin", "topic"]);
        let remote = |name: &str| {
            let change = Change::DeleteBranch { name: name.into() };
            repo.repo.inspect(&change).unwrap().remote
        };
        assert_eq!(remote("main").default_of, ["origin"]);
        assert_eq!(remote("topic"), RemoteImpact::default());
        repo.git(&["update-ref", "-d", "refs/remotes/origin/topic"]);
        assert!(remote("topic").upstream_gone && remote("topic").default_of.is_empty());
    }

    #[test]
    fn a_remote_branch_that_moved_is_not_deleted() {
        let repo = TestRepo::new();
        repo.commit("a", "1\n", "one");
        let origin = repo.add_origin();
        repo.git(&["push", "-q", "origin", "main:side"]);
        let remote = Change::DeleteRemoteBranch {
            remote: "origin".into(),
            branch: "side".into(),
        };
        let impact = repo.repo.inspect(&remote).unwrap();
        let newer = repo.commit("a", "2\n", "two");
        let url = origin.to_string_lossy().into_owned();
        repo.git(&["push", "-q", &url, "main:side"]);
        assert_eq!(
            code(repo.repo.carry_out(&remote, &impact.state)),
            ErrorCode::StalePlan
        );
        assert_eq!(
            crate::runner::Git::at(&origin)
                .args(["rev-parse", "side"])
                .run()
                .unwrap()
                .line(),
            newer
        );
    }

    #[test]
    fn a_file_in_place_of_a_folder_is_discarded_together_with_the_rest() {
        let repo = TestRepo::new();
        repo.commit("a/b", "tracked\n", "one");
        std::fs::remove_dir_all(repo.path().join("a")).unwrap();
        repo.write("a", "in the way\n");
        repo.write("z", "new\n");
        run(&repo, &discard(&[], false));
        assert_eq!(repo.read("a/b"), "tracked\n");
        assert!(!repo.path().join("z").exists());
        repo.repo.undo().unwrap();
        assert_eq!(
            (repo.read("a"), repo.read("z")),
            ("in the way\n".into(), "new\n".into())
        );
    }

    #[test]
    fn a_staged_file_that_a_rule_hides_is_discarded_as_announced() {
        let repo = TestRepo::new();
        repo.commit("kept", "1\n", "one");
        repo.write("x.log", "log\n");
        repo.git(&["add", "x.log"]);
        repo.write(".git/info/exclude", "*.log\n");
        let impact = run(&repo, &discard(&["x.log"], true));
        assert_eq!(effects(&impact)[0].1, FileEffect::Deleted);
        assert!(!repo.path().join("x.log").exists());
        repo.repo.undo().unwrap();
        assert_eq!(repo.read("x.log"), "log\n");
    }
}
