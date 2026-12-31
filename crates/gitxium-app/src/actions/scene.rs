//! The situation a command would run in, and why it cannot run right now.

use std::path::Path;

use gitxium_core::{
    hosting::Accounts,
    journal::{next_redo, next_undo, sent_since},
    model::{ChangeKind, FileChange, JournalEntry, Ongoing, RefInfo, RefKind, Status},
};
use gitxium_i18n::t;
use gpui_kit::{App, WindowId};

use super::target::{FileSource, Files, Kind, Object};
use crate::{
    commands::{self, CompareEnd},
    format::operation_in,
    hosting::{self, Site},
    impact::entry_name_in,
    session,
    settings::{Settings, settings},
    state::{FlowState, RepoState, Running},
    windows::{self, OpenWindow, ShownTab},
};

pub struct Scene<'a> {
    pub repo: Option<&'a RepoState>,
    pub settings: &'a Settings,
    pub tabs: usize,
    pub windows: &'a [OpenWindow],
    /// The window asked for, where there is one.
    pub window: Option<WindowId>,
    /// Tabs and windows that can be opened again.
    pub closed_tabs: usize,
    /// What is known about servers, for the names of web pages.
    pub accounts: Option<&'a Accounts>,
    /// The program that opens files.
    pub editor: Option<String>,
}

/// What the current position is called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Head {
    Branch(String),
    Detached,
}

/// A condition of a command. The first one that does not hold is the reason shown to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// No synchronization or other long operation is running.
    Idle,
    NoConflicts,
    /// The repository has files; a bare one, such as a copy from a server, has none.
    Worktree,
    /// Files to work on, and neither conflicts nor an unfinished merge, rebase and so on.
    Settled,
    Commits,
    OnBranch,
    Upstream,
    Changes,
    Staged,
    Unstaged,
    CanUndo,
    CanRedo,
    CanContinue,
    CanSkip,
    CanAbort,
    /// The commit or ref is not what is checked out.
    NotHead,
    /// The current branch has commits after this one.
    HasLater,
    /// No other worktree has the branch checked out.
    FreeBranch,
    /// The branch is checked out here or in another worktree.
    CheckedOut,
    Branch,
    LocalBranch,
    Tag,
    OneFile,
    /// The file exists on disk in the version the row stands for.
    OnDisk,
    /// Git has recorded the file before.
    Recorded,
    /// The file belongs to the changes that are not committed yet.
    Uncommitted,
    /// Git does not know the file yet.
    Untracked,
    FromUnstaged,
    FromStaged,
    /// Picked in a commit, which has the file.
    InVersion,
    /// Picked as a change of a commit that replaced or deleted an earlier version.
    BeforeVersion,
    /// Simple mode's list of changes.
    FromWorktree,
    /// None of the files is in conflict.
    Unconflicted,
    KnownLine,
    OtherWorktree,
    LinkedWorktree,
    UndoableEntry,
    /// The entry is the step that undo takes back next.
    NextEntry,
    OtherTabs,
    /// The repository is open in a tab.
    Tab,
    /// The tab is not the first or last of the pinned or of the other ones.
    RoomBefore,
    RoomAfter,
    /// The tab can be closed.
    Unpinned,
    /// Closing the other tabs would close at least one.
    UnpinnedOthers,
    OtherWindows,
    /// The first side of a comparison has been chosen, and it is not this object.
    CompareBase,
    ClosedTab,
    /// The recent list is not empty.
    Recent,
    /// All of the refs are branches and tags here, or all are branches on remotes.
    OneSide,
    /// The refs have something on a remote: branches there, or branches that track one.
    OnRemotes,
    /// Changes were left on the current branch when switching away from it.
    Waiting,
    /// The branch on the remote was replaced, as far as is known here.
    Rewritten,
    /// The refs are branches and tags here.
    Local,
    /// Just one branch or tag is chosen.
    OneRef,
    /// Git Flow is set up.
    Flow,
    /// The branch belongs to Git Flow.
    FlowBranch,
    /// Finishing a Git Flow branch has stopped on the way.
    FlowPending,
    Submodules,
    /// The submodule has been downloaded.
    Downloaded,
    /// It has not been downloaded.
    NotDownloaded,
    LockedWorktree,
    UnlockedWorktree,
    /// The file is a submodule.
    SubmoduleFile,
    /// There is a remote with an address that can have web pages.
    Site,
}

impl<'a> Scene<'a> {
    /// A repository without its window, for menus of objects inside it.
    pub fn of(repo: Option<&'a RepoState>, cx: &'a App) -> Self {
        Self {
            repo,
            settings: settings(cx),
            tabs: 0,
            windows: windows::all(cx),
            window: None,
            closed_tabs: session::closed_count(cx),
            accounts: hosting::known(cx),
            editor: commands::editor_name(cx),
        }
    }

    fn status(&self) -> Result<&'a Status, String> {
        let repo = self.repo.ok_or_else(|| t!("app.reason.no_repository"))?;
        repo.status().ok_or_else(|| t!("app.reason.loading"))
    }

    /// Where the repository is, for labels such as "Merge topic into main". `None` while that is being read.
    pub fn head(&self) -> Option<Head> {
        let status = self.status().ok()?;
        Some(status.branch.clone().map_or(Head::Detached, Head::Branch))
    }

    /// The remote and host whose page would open.
    pub fn site(&self, object: Option<&Object>) -> Option<Site> {
        hosting::site(self.repo?, self.accounts, object)
    }

    fn check_site(&self, object: Option<&Object>) -> Result<(), String> {
        let repo = self.repo.ok_or_else(|| t!("app.reason.no_repository"))?;
        if self.site(object).is_some() {
            Ok(())
        } else if repo.remotes.value.is_none() {
            Err(t!("app.reason.loading"))
        } else {
            Err(t!("hosting.reason.no_site"))
        }
    }

    pub fn check(&self, need: Need, object: Option<&Object>) -> Result<(), String> {
        if let Some(object) = object
            && let Some(result) = self.check_object(need, object)
        {
            return result;
        }
        let require = |holds: bool, reason: fn() -> String| if holds { Ok(()) } else { Err(reason()) };
        match need {
            Need::Idle => require(!self.repo.is_some_and(RepoState::is_busy), || {
                t!("app.reason.busy")
            }),
            Need::NoConflicts => self.no_conflicts(),
            Need::Worktree => self.worktree(),
            Need::Settled => {
                self.worktree()?;
                self.no_conflicts()?;
                require(self.status()?.ongoing.is_none(), || t!("app.reason.ongoing"))
            }
            Need::Commits => require(self.status()?.head.is_some(), || t!("app.reason.no_commits")),
            Need::OnBranch => require(self.status()?.branch.is_some(), || t!("app.reason.detached")),
            Need::Upstream => require(self.status()?.upstream.is_some(), || t!("app.reason.no_upstream")),
            Need::Changes => {
                self.status()?;
                let count = self.repo.map_or(0, RepoState::change_count);
                require(count > 0, || t!("app.reason.no_changes"))
            }
            Need::Staged => require(!self.status()?.staged.is_empty(), || {
                t!("app.reason.nothing_staged")
            }),
            Need::Unstaged => require(!self.status()?.unstaged.is_empty(), || {
                t!("app.reason.nothing_unstaged")
            }),
            Need::CanUndo => match self.next_undo() {
                Some(entry) if entry.undoable => Ok(()),
                Some(_) => Err(t!("app.reason.no_snapshot")),
                None => Err(t!("app.reason.nothing_to_undo")),
            },
            Need::CanRedo => require(
                self.entries().is_some_and(|entries| next_redo(entries).is_some()),
                || t!("app.reason.nothing_to_redo"),
            ),
            Need::CanAbort => require(self.status()?.ongoing.is_some(), || {
                t!("app.reason.nothing_ongoing")
            }),
            Need::CanContinue => {
                let ongoing = self.status()?.ongoing;
                require(ongoing.is_some_and(|ongoing| ongoing != Ongoing::Bisect), || {
                    t!("app.reason.nothing_ongoing")
                })?;
                self.no_conflicts()
            }
            Need::CanSkip => {
                let ongoing = self.status()?.ongoing;
                let skips = matches!(
                    ongoing,
                    Some(Ongoing::Rebase | Ongoing::CherryPick | Ongoing::Revert)
                );
                require(skips, || t!("app.reason.nothing_to_skip"))
            }
            Need::Site => self.check_site(object),
            Need::CompareBase => require(self.compare_base().is_some(), || t!("app.reason.no_compare_base")),
            Need::Recent => require(!self.settings.recent.is_empty(), || t!("app.home.recent_empty")),
            Need::Flow => require(self.flow().is_some_and(|flow| flow.config.is_some()), || {
                t!("repo.reason.no_flow")
            }),
            Need::FlowPending => require(self.flow().is_some_and(|flow| flow.pending.is_some()), || {
                t!("app.reason.nothing_ongoing")
            }),
            Need::Submodules => {
                let modules = self.repo.and_then(|repo| repo.submodules.value.as_ref());
                require(modules.is_some_and(|modules| !modules.is_empty()), || {
                    t!("repo.reason.no_submodules")
                })
            }
            Need::Waiting => require(self.repo.is_some_and(|repo| repo.waiting().is_some()), || {
                t!("branch_sync.reason.nothing_waits")
            }),
            Need::Rewritten => {
                let plan = self.repo.and_then(|repo| repo.sync.value.as_ref());
                require(plan.is_some_and(|plan| plan.rewritten.is_some()), || {
                    t!("branch_sync.reason.not_rewritten")
                })
            }
            Need::ClosedTab => require(self.closed_tabs > 0, || t!("app.reason.no_closed_tab")),
            Need::OtherTabs => require(self.tabs > 1, || t!("app.reason.only_tab")),
            Need::OtherWindows => require(self.windows.len() > 1, || t!("app.reason.only_window")),
            // Without an object the missing object itself is the reason, which the command reports
            _ => Ok(()),
        }
    }

    /// The reason a command gives while another operation is not through.
    pub fn wait_for(&self, running: &Running) -> String {
        let name = operation_in(&running.op, self.settings.simple);
        t!("app.reason.changing", name = name)
    }

    fn flow(&self) -> Option<&'a FlowState> {
        self.repo?.flow.value.as_deref()
    }

    pub fn compare_base(&self) -> Option<&'a CompareEnd> {
        self.repo?.compare_base.as_ref()
    }

    /// The operation "undo" would take back.
    pub fn next_undo(&self) -> Option<&'a JournalEntry> {
        next_undo(self.entries()?)
    }

    /// Names the operation, and says when what was sent since then stays on the remote.
    pub fn undo_label(&self) -> Option<String> {
        let entry = self.next_undo()?;
        let name = entry_name_in(entry, self.settings.simple);
        Some(if !entry.undoable {
            t!("app.undo.unavailable", name = name)
        } else if sent_since(self.entries()?, &entry.id) {
            t!("app.undo.named_local", name = name)
        } else {
            t!("app.undo.named", name = name)
        })
    }

    fn entries(&self) -> Option<&'a [JournalEntry]> {
        self.repo?
            .journal
            .value
            .as_ref()
            .map(|entries| entries.as_slice())
    }

    fn worktree(&self) -> Result<(), String> {
        if self.repo.is_some_and(|repo| repo.repo.is_bare()) {
            return Err(t!("app.reason.bare"));
        }
        Ok(())
    }

    fn no_conflicts(&self) -> Result<(), String> {
        match self.status()?.conflicts.len() {
            0 => Ok(()),
            count => Err(t!("app.reason.conflicts", count = count)),
        }
    }

    /// `None` when the condition is not about this kind of object.
    fn check_object(&self, need: Need, object: &Object) -> Option<Result<(), String>> {
        let require = |holds: bool, reason: String| Some(if holds { Ok(()) } else { Err(reason) });
        match (need, object) {
            (Need::Site, object) => Some(self.check_site(Some(object))),
            (Need::NotHead, Object::Commit(id)) => {
                let head = self.status().ok().and_then(|status| status.head.as_ref());
                require(head != Some(id), t!("app.reason.is_head"))
            }
            (Need::HasLater, Object::Commit(id)) => {
                // Whether it belongs to this branch at all is told by the preview
                let head = self.status().ok().and_then(|status| status.head.as_ref());
                require(head != Some(id), t!("app.reason.nothing_later"))
            }
            (Need::NotHead, Object::Ref { info, .. }) => {
                require(!info.is_head, t!("app.reason.current_branch"))
            }
            (Need::CompareBase, object) if self.compare_base().is_some() => {
                let end = CompareEnd::of(object).map(|end| end.side);
                require(
                    self.compare_base().map(|base| &base.side) != end.as_ref(),
                    t!("app.reason.is_compare_base"),
                )
            }
            (Need::FreeBranch, Object::Ref { info, .. }) => match &info.worktree {
                Some(path) => Some(Err(t!("app.reason.other_worktree", path = path.display()))),
                None => Some(Ok(())),
            },
            (Need::CheckedOut, Object::Ref { info, .. }) => require(
                info.is_head || info.worktree.is_some(),
                t!("desktop.reason.not_checked_out"),
            ),
            (Need::Branch, Object::Ref { info, .. }) => {
                require(info.kind != RefKind::Tag, t!("app.reason.branches_only"))
            }
            (Need::LocalBranch, Object::Ref { info, .. }) => require(
                info.kind == RefKind::LocalBranch,
                t!("app.reason.local_branches_only"),
            ),
            (Need::LocalBranch, Object::Refs(refs)) => require(
                refs.iter().all(|info| info.kind == RefKind::LocalBranch),
                t!("app.reason.local_branches_only"),
            ),
            (Need::Tag, Object::Ref { info, .. }) => {
                require(info.kind == RefKind::Tag, t!("app.reason.tags_only"))
            }
            (Need::FlowBranch, Object::Ref { info, .. }) => {
                let config = self.flow().and_then(|flow| flow.config.as_ref());
                let known = config.is_some_and(|config| config.parse(&info.name).is_some());
                require(
                    info.kind == RefKind::LocalBranch && known,
                    t!("repo.reason.not_flow_branch"),
                )
            }
            (Need::OneRef, Object::Refs(refs)) => require(refs.len() == 1, t!("repo.reason.one_ref")),
            (Need::NotHead, Object::Refs(refs)) => require(
                refs.iter().all(|info| !info.is_head),
                t!("app.reason.current_branch"),
            ),
            (Need::OneSide, Object::Refs(refs)) => {
                let remote = refs
                    .iter()
                    .filter(|info| info.kind == RefKind::RemoteBranch)
                    .count();
                require(remote == 0 || remote == refs.len(), t!("repo.reason.both_sides"))
            }
            (Need::Local, Object::Refs(refs)) => require(
                refs.iter().all(|info| info.kind != RefKind::RemoteBranch),
                t!("repo.reason.local_only"),
            ),
            (Need::OnRemotes, Object::Refs(refs)) => {
                let there = |info: &RefInfo| {
                    info.kind == RefKind::RemoteBranch || (info.upstream.is_some() && !info.upstream_gone)
                };
                require(refs.iter().any(there), t!("repo.reason.nothing_remote"))
            }
            (Need::Downloaded, Object::Submodule(module)) => {
                require(module.is_downloaded(), t!("repo.reason.not_downloaded"))
            }
            (Need::NotDownloaded, Object::Submodule(module)) => {
                require(!module.is_downloaded(), t!("repo.reason.downloaded"))
            }
            (_, Object::Files(files)) => self.check_files(need, files),
            (Need::OtherWorktree, Object::Worktree(worktree)) => {
                let here = self.repo.is_some_and(|repo| repo.path() == worktree.path);
                require(!here, t!("app.reason.this_worktree"))
            }
            (Need::LinkedWorktree, Object::Worktree(worktree)) => {
                require(!worktree.is_main, t!("app.reason.main_worktree"))
            }
            (Need::LockedWorktree, Object::Worktree(worktree)) => {
                require(worktree.locked, t!("repo.reason.not_locked"))
            }
            (Need::UnlockedWorktree, Object::Worktree(worktree)) => {
                require(!worktree.locked, t!("repo.reason.locked"))
            }
            (Need::UndoableEntry, Object::Entry(id)) => {
                let entry = self
                    .entries()
                    .and_then(|entries| entries.iter().find(|entry| entry.id == *id));
                require(
                    entry.is_some_and(|entry| entry.undoable || entry.action == "checkpoint"),
                    t!("app.reason.no_snapshot"),
                )
            }
            (Need::NextEntry, Object::Entry(id)) => {
                let next = self.next_undo();
                require(
                    next.is_some_and(|entry| entry.undoable && entry.id == *id),
                    t!("app.reason.not_latest"),
                )
            }
            (Need::RoomBefore | Need::RoomAfter, Object::Project(path)) => {
                let tabs = self.tabs_with(path)?;
                let ix = tabs.iter().position(|tab| tab.path == *path)?;
                let next = if need == Need::RoomAfter {
                    tabs.get(ix + 1)
                } else {
                    ix.checked_sub(1).and_then(|ix| tabs.get(ix))
                };
                require(
                    next.is_some_and(|next| next.pinned == tabs[ix].pinned),
                    t!("app.reason.tab_at_end"),
                )
            }
            (Need::Tab, Object::Project(path)) => {
                require(self.tabs_with(path).is_some(), t!("desktop.reason.no_tab"))
            }
            (Need::Unpinned, Object::Project(path)) => {
                require(!self.is_pinned(path), t!("app.reason.pinned"))
            }
            (Need::UnpinnedOthers, Object::Project(path)) => {
                let tabs = self.tabs_with(path)?;
                let any = tabs.iter().any(|tab| tab.path != *path && !tab.pinned);
                require(any, t!("app.reason.others_pinned"))
            }
            _ => None,
        }
    }

    /// The tabs of the window that shows a repository.
    fn tabs_with(&self, path: &Path) -> Option<&'a [ShownTab]> {
        let shows = |window: &&OpenWindow| window.tabs.iter().any(|tab| tab.path == path);
        Some(&self.windows.iter().find(shows)?.tabs)
    }

    pub fn is_pinned(&self, path: &Path) -> bool {
        let tabs = self.tabs_with(path).unwrap_or_default();
        tabs.iter().any(|tab| tab.path == path && tab.pinned)
    }

    fn check_files(&self, need: Need, files: &Files) -> Option<Result<(), String>> {
        let require = |holds: bool, reason: String| Some(if holds { Ok(()) } else { Err(reason) });
        let any = |kind: ChangeKind| files.files.iter().any(|file| file.kind == kind);
        match need {
            Need::OneFile => require(files.files.len() == 1, t!("app.reason.one_file")),
            Need::OnDisk => {
                let gone = any(ChangeKind::Deleted)
                    || matches!(files.source, FileSource::Commit(_) | FileSource::Tree(_))
                        && !self.all_still_exist(files);
                require(!gone, t!("app.reason.deleted"))
            }
            Need::Recorded => {
                let recorded = match files.source {
                    FileSource::Commit(_) | FileSource::Tree(_) => true,
                    _ => !any(ChangeKind::Untracked) && !any(ChangeKind::Added),
                };
                require(recorded, t!("app.reason.not_recorded"))
            }
            Need::Uncommitted => match files.source {
                FileSource::Conflicts => Some(Err(t!("app.reason.conflicted_files"))),
                FileSource::Commit(_) => Some(Err(t!("app.reason.already_committed"))),
                _ => Some(Ok(())),
            },
            Need::Untracked => {
                let new = !files.files.is_empty()
                    && files.files.iter().all(|file| file.kind == ChangeKind::Untracked);
                require(new, t!("app.reason.already_recorded"))
            }
            Need::FromUnstaged => match files.source {
                FileSource::Unstaged => Some(Ok(())),
                FileSource::Conflicts => Some(Err(t!("app.reason.conflicted_files"))),
                _ => Some(Err(t!("app.reason.already_staged"))),
            },
            Need::FromStaged => match files.source {
                FileSource::Staged => Some(Ok(())),
                FileSource::Conflicts => Some(Err(t!("app.reason.conflicted_files"))),
                _ => Some(Err(t!("app.reason.not_staged"))),
            },
            Need::InVersion => match files.source {
                FileSource::Commit(_) | FileSource::Tree(_) => {
                    if files.files.iter().any(|file| file.is_submodule) {
                        return Some(Err(t!("app.reason.submodule")));
                    }
                    require(!any(ChangeKind::Deleted), t!("app.reason.deleted_there"))
                }
                _ => Some(Err(t!("app.reason.pick_version_file"))),
            },
            Need::BeforeVersion => match files.source {
                FileSource::Commit(_) => {
                    if files.files.iter().any(|file| file.is_submodule) {
                        return Some(Err(t!("app.reason.submodule")));
                    }
                    require(
                        !any(ChangeKind::Added) && !any(ChangeKind::Copied),
                        t!("app.reason.nothing_before"),
                    )
                }
                _ => Some(Err(t!("app.reason.pick_changed_file"))),
            },
            Need::FromWorktree => require(files.source == FileSource::Worktree, t!("app.reason.simple_only")),
            Need::Unconflicted => require(!any(ChangeKind::Conflicted), t!("app.reason.conflicted_files")),
            Need::SubmoduleFile => require(
                files.files.iter().all(|file| file.is_submodule),
                t!("repo.reason.not_submodule"),
            ),
            Need::KnownLine => require(files.line.is_some(), t!("app.reason.line_unknown")),
            _ => None,
        }
    }

    /// Whether the files of an old commit are still there. A new file that merely reuses the name does not count.
    fn all_still_exist(&self, files: &Files) -> bool {
        let (Some(repo), Ok(status)) = (self.repo, self.status()) else {
            return false;
        };
        let root = repo.path();
        files.files.iter().all(|file| {
            let replaced =
                |change: &FileChange| change.kind == ChangeKind::Untracked && change.path == file.path;
            !status.unstaged.iter().any(replaced) && root.join(&file.path).exists()
        })
    }
}

/// Asks for the missing object, for commands that need one.
pub fn missing(kind: Kind) -> String {
    match kind {
        Kind::Commit => t!("app.reason.pick_commit"),
        Kind::Ref => t!("app.reason.pick_ref"),
        Kind::Refs => t!("repo.reason.pick_refs"),
        Kind::Remote => t!("app.reason.pick_remote"),
        Kind::Files => t!("app.reason.pick_file"),
        Kind::Stash => t!("app.reason.pick_stash"),
        Kind::Worktree => t!("app.reason.pick_worktree"),
        Kind::Submodule => t!("repo.reason.pick_submodule"),
        Kind::Entry => t!("app.reason.pick_entry"),
        Kind::Project => t!("app.reason.pick_repository"),
    }
}
