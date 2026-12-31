//! What a command acts on. Targets carry full names, commit IDs and paths, never row numbers, and are looked up
//! again when the command runs: the repository may have changed while a menu was open.

use std::{collections::HashSet, path::PathBuf, sync::Arc};

use gitxium_core::{
    model::{FileChange, Oid, RefInfo, Remote, Stash, Status, Worktree},
    submodule::Submodule,
};
use gitxium_i18n::t;
use gpui_kit::{Entity, WeakEntity};

use crate::{commands::folder_name, format, state::RepoState};

/// Where a file was picked, because the same path means different content in each place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileSource {
    Conflicts,
    Staged,
    Unstaged,
    /// Simple mode's list, which does not tell staged from unstaged.
    Worktree,
    /// Changed by a commit.
    Commit(Oid),
    /// As it was in a commit, whether changed by it or not.
    Tree(Oid),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Files {
    pub source: FileSource,
    pub files: Vec<FileChange>,
    /// A line of the file on disk that is meant in particular.
    pub line: Option<u32>,
}

impl FileSource {
    /// Where the files are from, for the head of a menu.
    fn name(&self) -> String {
        match self {
            Self::Conflicts => t!("app.source.conflicts"),
            Self::Staged => t!("app.source.staged"),
            Self::Unstaged => t!("app.source.unstaged"),
            Self::Worktree => t!("app.source.worktree"),
            Self::Commit(id) | Self::Tree(id) => format::short_id(id).to_owned(),
        }
    }
}

impl Files {
    pub fn new(source: FileSource, files: Vec<FileChange>) -> Self {
        Self {
            source,
            files,
            line: None,
        }
    }

    /// Says how many files a menu is about and where they are from.
    pub fn title(&self) -> String {
        let name = match self.single() {
            Some(file) => format::split_path(&file.path).1.to_owned(),
            None => t!("app.common.file_count", count = self.files.len()),
        };
        format!("{name} · {}", self.source.name())
    }

    /// Renames cover the old path as well: staging or discarding half of one would leave a stray deletion.
    pub fn paths(&self) -> Vec<String> {
        self.files
            .iter()
            .flat_map(|file| file.old_path.iter().chain([&file.path]).cloned())
            .collect()
    }

    pub fn single(&self) -> Option<&FileChange> {
        match &self.files[..] {
            [only] => Some(only),
            _ => None,
        }
    }

    fn is_current(&self, status: &Status) -> bool {
        let present = |lists: &[&[FileChange]]| {
            if self.files.len() < 8 {
                // Asked at every change of the selection; a table of all files would cost more than this
                return self.files.iter().all(|file| {
                    let same = |now: &FileChange| now.path == file.path && now.old_path == file.old_path;
                    lists.iter().any(|files| files.iter().any(same))
                });
            }
            // Both lists can hold thousands of files, so each is walked once
            let known: HashSet<_> = lists
                .iter()
                .flat_map(|files| files.iter())
                .map(|file| (&file.path, &file.old_path))
                .collect();
            self.files
                .iter()
                .all(|file| known.contains(&(&file.path, &file.old_path)))
        };
        match self.source {
            FileSource::Conflicts => present(&[&status.conflicts]),
            FileSource::Staged => present(&[&status.staged]),
            FileSource::Unstaged => present(&[&status.unstaged]),
            FileSource::Worktree => present(&[&status.conflicts, &status.staged, &status.unstaged]),
            FileSource::Commit(_) | FileSource::Tree(_) => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Commit,
    Ref,
    /// Several branches or tags.
    Refs,
    Remote,
    Files,
    Stash,
    Worktree,
    Submodule,
    /// An entry of the operation journal.
    Entry,
    /// A repository in the recent list or in a tab.
    Project,
}

impl Kind {
    pub const ALL: [Self; 10] = [
        Self::Commit,
        Self::Ref,
        Self::Refs,
        Self::Remote,
        Self::Files,
        Self::Stash,
        Self::Worktree,
        Self::Submodule,
        Self::Entry,
        Self::Project,
    ];

    /// Files and journal entries only make sense where they are listed.
    pub fn can_be_picked(self) -> bool {
        matches!(
            self,
            Self::Commit | Self::Ref | Self::Remote | Self::Stash | Self::Worktree | Self::Submodule
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Object {
    Commit(Oid),
    /// Several commits, for the commands that take more than one.
    Commits(Vec<Oid>),
    Ref {
        info: RefInfo,
        /// Where a tag is sent; `None` lets the command ask.
        remote: Option<String>,
    },
    /// Shared, as a folder may hold thousands and each entry of a menu keeps its target.
    Refs(Arc<[RefInfo]>),
    Remote(Remote),
    Files(Files),
    Stash(Stash),
    /// Several stashes, for the commands that take more than one.
    Stashes(Vec<Stash>),
    Worktree(Worktree),
    Submodule(Submodule),
    Entry(String),
    Project(PathBuf),
    /// Several repositories, for the commands that take more than one.
    Projects(Vec<PathBuf>),
}

impl Object {
    pub fn kind(&self) -> Kind {
        match self {
            Self::Commit(_) | Self::Commits(_) => Kind::Commit,
            Self::Ref { .. } => Kind::Ref,
            Self::Refs(_) => Kind::Refs,
            Self::Remote(_) => Kind::Remote,
            Self::Files(_) => Kind::Files,
            Self::Stash(_) | Self::Stashes(_) => Kind::Stash,
            Self::Worktree(_) => Kind::Worktree,
            Self::Submodule(_) => Kind::Submodule,
            Self::Entry(_) => Kind::Entry,
            Self::Project(_) | Self::Projects(_) => Kind::Project,
        }
    }

    pub fn of_ref(info: &RefInfo) -> Self {
        Self::Ref {
            info: info.clone(),
            remote: None,
        }
    }

    /// Short text for labels.
    pub fn name(&self) -> String {
        match self {
            Self::Commit(id) => format::short_id(id).to_owned(),
            Self::Commits(ids) => t!("app.history.selected", count = ids.len()),
            Self::Ref { info, .. } => info.name.clone(),
            Self::Refs(refs) if refs.len() == 1 => refs[0].name.clone(),
            Self::Refs(refs) => t!("repo.refs.selected", count = refs.len()),
            Self::Remote(remote) => remote.name.clone(),
            Self::Files(files) => match files.single() {
                Some(file) => format::split_path(&file.path).1.to_owned(),
                None => t!("app.common.file_count", count = files.files.len()),
            },
            Self::Stash(stash) => format::stash_title(&stash.message),
            Self::Stashes(stashes) => t!("repo.stash.selected", count = stashes.len()),
            Self::Worktree(worktree) => worktree
                .branch
                .clone()
                .unwrap_or_else(|| folder_name(&worktree.path)),
            Self::Submodule(module) => module.path.clone(),
            Self::Entry(id) => id.clone(),
            Self::Project(path) => folder_name(path),
            Self::Projects(paths) => t!("desktop.home.selected", count = paths.len()),
        }
    }

    pub fn count(&self) -> usize {
        match self {
            Self::Files(files) => files.files.len(),
            Self::Commits(ids) => ids.len(),
            Self::Refs(refs) => refs.len(),
            Self::Projects(paths) => paths.len(),
            Self::Stashes(stashes) => stashes.len(),
            _ => 1,
        }
    }

    /// The commits meant, one or several.
    pub fn commits(&self) -> &[Oid] {
        match self {
            Self::Commit(id) => std::slice::from_ref(id),
            Self::Commits(ids) => ids,
            _ => &[],
        }
    }

    /// `None` when there is nothing to act on.
    pub fn of_projects(mut paths: Vec<PathBuf>) -> Option<Self> {
        match paths.len() {
            0 => None,
            1 => paths.pop().map(Self::Project),
            _ => Some(Self::Projects(paths)),
        }
    }

    /// The stashes meant, one or several.
    pub fn stashes(&self) -> &[Stash] {
        match self {
            Self::Stash(stash) => std::slice::from_ref(stash),
            Self::Stashes(stashes) => stashes,
            _ => &[],
        }
    }

    /// The repositories meant, one or several.
    pub fn projects(&self) -> &[PathBuf] {
        match self {
            Self::Project(path) => std::slice::from_ref(path),
            Self::Projects(paths) => paths,
            _ => &[],
        }
    }

    /// Several things that only some commands take together.
    pub fn is_several(&self) -> bool {
        matches!(self, Self::Commits(_) | Self::Projects(_) | Self::Stashes(_))
    }

    /// Whether the object is still there, exactly as it was when the command was offered.
    pub fn is_current(&self, state: &RepoState) -> bool {
        match self {
            // Commits never change, and Git reports one that has been pruned
            Self::Commit(_) | Self::Commits(_) | Self::Project(_) | Self::Projects(_) => true,
            Self::Ref { info, remote } => {
                let refs = state.refs.value.as_ref();
                let found = refs.is_some_and(|refs| refs.contains(info));
                let known = |name: &String| {
                    let remotes = state.remotes.value.as_ref();
                    remotes.is_some_and(|remotes| remotes.iter().any(|remote| remote.name == *name))
                };
                found && remote.as_ref().is_none_or(known)
            }
            Self::Refs(all) => {
                let refs = state.refs.value.as_ref();
                refs.is_some_and(|refs| all.iter().all(|info| refs.contains(info)))
            }
            Self::Remote(remote) => {
                let remotes = state.remotes.value.as_ref();
                remotes.is_some_and(|remotes| remotes.contains(remote))
            }
            Self::Files(files) => state.status().is_some_and(|status| files.is_current(status)),
            Self::Stash(_) | Self::Stashes(_) => {
                let known = state.stashes.value.as_ref();
                let is_known =
                    |stash: &Stash| known.is_some_and(|known| known.iter().any(|now| now.id == stash.id));
                self.stashes().iter().all(is_known)
            }
            Self::Worktree(worktree) => {
                let worktrees = state.worktrees.value.as_ref();
                worktrees.is_some_and(|all| {
                    all.iter()
                        .any(|now| now.path == worktree.path && now.branch == worktree.branch)
                })
            }
            Self::Submodule(module) => {
                let modules = state.submodules.value.as_ref();
                modules.is_some_and(|all| all.iter().any(|now| now.path == module.path))
            }
            Self::Entry(id) => {
                let entries = state.journal.value.as_ref();
                entries.is_some_and(|entries| entries.iter().any(|entry| entry.id == *id))
            }
        }
    }
}

/// An object together with the repository it was picked in. Holding on to the repository itself keeps a menu
/// that is still open from acting on another tab.
#[derive(Clone)]
pub struct Target {
    pub repo: Option<WeakEntity<RepoState>>,
    pub object: Object,
}

impl Target {
    pub fn new(repo: &Entity<RepoState>, object: Object) -> Self {
        Self {
            repo: Some(repo.downgrade()),
            object,
        }
    }

    /// Projects do not belong to an open repository.
    pub fn outside(object: Object) -> Self {
        Self { repo: None, object }
    }
}
