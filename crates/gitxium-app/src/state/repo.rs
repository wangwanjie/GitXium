//! A repository as shown in the UI: loaded data, running work and change notifications.

use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gitxium_core::{
    GitError, Repository, Result,
    carry::waiting_on,
    custom::Shared,
    flow::{FlowConfig, PendingFinish},
    graph::GraphBuilder,
    history::HistoryQuery,
    local_files::LocalFile,
    model::{Actor, JournalEntry, RecentBranch, Remote, Stash, Status, Worktree},
    phantom::Phantoms,
    remote::Progress,
    runner::Cancel,
    sequence::SequenceProgress,
    submodule::Submodule,
    sync::SyncPlan,
    watch::{RepoChange, Watcher},
};
use gpui_kit::{App, AppContext as _, Context, Entity, EventEmitter, Priority, Task};
use serde::{Deserialize, Serialize};

use super::{
    CommitList, ConflictDraft, FileDraft, HistoryScope, Load, RefIndex, Retry, ScopeRefs, discard,
    history::{Ancestry, HistoryChunk, layout},
};
use crate::{
    settings::{RecentRepo, Settings, remember_repo, update_settings},
    terminal::Terminals,
};

/// Loads shorter than this show no placeholder, so fast repositories never flicker.
pub const SLOW_AFTER: Duration = Duration::from_millis(150);
/// Changes noticed during an operation are shown at the latest after this long.
const POSTPONED_FOR: Duration = Duration::from_secs(3);
const JOURNAL_LIMIT: usize = 500;
/// More batches of commits than a repository of millions has waiting at any time.
const BATCHES_AT_ONCE: usize = 256;

/// Widths of the parts of a tab, where the user has changed them. The settings hold those for new tabs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Widths {
    pub sidebar: Option<f32>,
    pub files: Option<f32>,
    pub detail: Option<f32>,
}

/// An operation started from the UI. `name` is a journal action, which is already translated.
#[derive(Debug, Clone)]
pub struct Op {
    pub name: &'static str,
    /// Staging and discarding: frequent, visible by themselves, and never move refs.
    pub quiet: bool,
    /// Offers "undo" after success.
    pub undoable: bool,
    /// Runs long enough to show progress and a cancel button.
    pub long: bool,
    /// What it is about, such as the branch to switch to. Shown while it runs.
    pub target: Option<String>,
}

impl Op {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            quiet: false,
            undoable: true,
            long: false,
            target: None,
        }
    }

    /// Names what the operation is about.
    pub fn on(self, target: impl Into<String>) -> Self {
        Self {
            target: Some(target.into()),
            ..self
        }
    }

    pub fn quiet(name: &'static str) -> Self {
        Self {
            quiet: true,
            ..Self::new(name)
        }
    }

    /// Reads or asks a remote for a preview, so nothing is lost when nobody waits for it any more.
    pub fn only_looks(&self) -> bool {
        // Anything unknown counts as work, which costs a question at most
        let looks = [".checking", ".planning", ".verifying"];
        self.quiet && looks.iter().any(|ending| self.name.ends_with(ending))
    }

    /// Whether another change has to wait for it. What the user asks for next is based on what is on screen, which is
    /// about to change. Staging is not held back by staging, and transfers have a condition of their own.
    fn holds_back(&self) -> bool {
        // Looking up a web page has nothing to do with the state of the repository
        let prepares = self.only_looks() && !self.name.starts_with("hosting.");
        !self.long && (!self.quiet || prepares)
    }

    /// Network work; local undo cannot take it back from the remote.
    pub fn network(name: &'static str) -> Self {
        Self {
            undoable: false,
            long: true,
            ..Self::new(name)
        }
    }
}

/// How an operation ended.
#[derive(Debug, Clone)]
pub struct Completion {
    pub op: Op,
    pub error: Option<GitError>,
    /// The journal entry this operation left, so a notice can lead to it.
    pub entry: Option<String>,
    /// Set for a failure that can be tried again as it was.
    pub retry: Option<Retry>,
    /// Local files had to make way, so some may need a look now.
    pub set_aside: bool,
}

/// The windows of a finished test are never closed, and Linux allows 128 watchers per user. Each test drops its own.
#[cfg(test)]
pub static TEST_WATCHERS: std::sync::Mutex<Vec<Watcher>> = std::sync::Mutex::new(Vec::new());

/// The name under which a failure to watch the repository is reported.
pub const WATCHING: &str = "app.watch.name";

pub enum RepoEvent {
    Status,
    Refs,
    History,
    Journal,
    Finished(Completion),
    /// An agent or the command line changed the repository.
    External(JournalEntry),
    /// A menu asks the workspace to show something.
    Navigate(crate::commands::Navigate),
}

/// Whether Git Flow is set up, and what it is in the middle of.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FlowState {
    pub config: Option<FlowConfig>,
    pub pending: Option<PendingFinish>,
}

/// How many recently used branches are offered.
const RECENT_BRANCHES: usize = 5;

/// Work in progress, shown in the status bar.
pub struct Running {
    pub op: Op,
    pub cancel: Cancel,
    pub progress: Option<Progress>,
    /// Long enough under way to be worth showing. Quick operations would only flicker.
    pub shown: bool,
    id: u64,
}

/// Answers from the current state of a view.
type Ask = Rc<dyn Fn(&App) -> bool>;

pub struct RepoState {
    pub repo: Repository,
    pub status: Load<Arc<Status>>,
    /// Files whose changes are kept on this computer only.
    pub local_files: Load<Arc<Vec<LocalFile>>>,
    /// Changes of `status` without a visible difference.
    pub phantoms: Load<Arc<Phantoms>>,
    pub refs: Load<Arc<RefIndex>>,
    pub remotes: Load<Arc<Vec<Remote>>>,
    pub stashes: Load<Arc<Vec<Stash>>>,
    pub worktrees: Load<Arc<Vec<Worktree>>>,
    pub submodules: Load<Arc<Vec<Submodule>>>,
    /// Branches used lately, latest first.
    pub recent: Load<Arc<Vec<RecentBranch>>>,
    pub flow: Load<Arc<FlowState>>,
    pub journal: Load<Arc<Vec<JournalEntry>>>,
    /// How far a stopped rebase, cherry-pick or revert got.
    pub sequence: Load<Option<Arc<SequenceProgress>>>,
    /// Where the branch stands towards its remote, as of the last check.
    pub sync: Load<Arc<SyncPlan>>,
    pub history: Load<CommitList>,
    /// Results in progress by path. Kept here so that neither another file nor the other mode loses them.
    pub conflict_drafts: HashMap<String, Entity<ConflictDraft>>,
    /// Whether to remember resolutions was asked or decided already.
    pub memory_offered: bool,
    /// Files that are being edited, by path, for the same reason.
    pub file_drafts: HashMap<String, Entity<FileDraft>>,
    /// Remarks on lines of diffs in this folder.
    pub annotations: Vec<gitxium_core::annotate::Annotation>,
    /// Texts written for a hosting platform and not sent yet, by what they are about.
    pub hosting_drafts: HashMap<String, String>,
    pub running: Vec<Running>,
    /// The operation before which local files make way, and which ones.
    pub(super) set_aside_for: Option<(&'static str, Vec<String>)>,
    pub widths: Widths,
    pub terminals: Entity<Terminals>,
    /// Custom actions that the repository brings along.
    pub shared_actions: Load<Option<Arc<Shared>>>,
    /// Whether an open dialog holds a rearrangement of commits that is not carried out.
    pub unsaved_plan: Option<Ask>,
    /// Rows the history view needs before a refreshed list may replace the shown one.
    pub history_needed: usize,
    /// The next rows belong to another part of the history, so nothing on screen has to be kept.
    history_replaced: bool,
    scope: HistoryScope,
    /// Changes with every completed status load, so open diffs know when to reload.
    pub status_revision: u64,
    /// The first side of a comparison, chosen from a menu.
    pub compare_base: Option<crate::commands::CompareEnd>,
    /// Somebody looks at the repository, not only at its terminals. Until then the history is not read.
    history_wanted: bool,
    history_cancel: Cancel,
    /// What the shown history starts from; see `tips`.
    history_tips: Option<u64>,
    next_op: u64,
    /// Changes noticed while an operation runs, whose end refreshes everything anyway.
    postponed: Option<RepoChange>,
    #[cfg(not(test))]
    _watcher: Option<Watcher>,
    /// Watching failed for good, so changes by others are only noticed on a refresh.
    unwatched: bool,
    _watch_task: Task<()>,
    _auto_fetch: Task<()>,
}

impl EventEmitter<RepoEvent> for RepoState {}

impl RepoState {
    pub fn new(repo: Repository, cx: &mut Context<Self>) -> Self {
        let terminals = cx.new(|cx| Terminals::new(repo.root().to_path_buf(), cx));
        let mut this = Self {
            repo,
            terminals,
            shared_actions: Load::default(),
            status: Load::default(),
            local_files: Load::default(),
            phantoms: Load::default(),
            refs: Load::default(),
            remotes: Load::default(),
            stashes: Load::default(),
            worktrees: Load::default(),
            submodules: Load::default(),
            recent: Load::default(),
            flow: Load::default(),
            journal: Load::default(),
            sequence: Load::default(),
            sync: Load::default(),
            history: Load::default(),
            conflict_drafts: HashMap::new(),
            memory_offered: false,
            file_drafts: HashMap::new(),
            annotations: Vec::new(),
            hosting_drafts: HashMap::new(),
            running: Vec::new(),
            set_aside_for: None,
            widths: Widths::default(),
            unsaved_plan: None,
            history_needed: 0,
            history_replaced: false,
            scope: HistoryScope::default(),
            status_revision: 0,
            compare_base: None,
            history_wanted: false,
            history_cancel: Cancel::new(),
            history_tips: None,
            next_op: 0,
            postponed: None,
            #[cfg(not(test))]
            _watcher: None,
            unwatched: false,
            _watch_task: Task::ready(()),
            _auto_fetch: super::auto_fetch::start(cx),
        };
        this.refresh_all(cx);
        this.watch(cx);
        this.load_annotations(cx);
        this
    }

    fn load_annotations(&mut self, cx: &mut Context<Self>) {
        let repo = self.repo.clone();
        let read = cx.background_spawn(async move { repo.annotations() });
        cx.spawn(async move |this, cx| {
            // A damaged file is reported when something is added to it
            if let Ok(all) = read.await {
                let _ = this.update(cx, |this, cx| {
                    this.annotations = all;
                    cx.notify();
                });
            }
        })
        .detach();
    }

    pub fn path(&self) -> PathBuf {
        self.repo.root().to_path_buf()
    }

    /// Lets go of what belongs to the window this repository was shown in. Unsaved results stay.
    pub fn leave_window(&mut self, cx: &mut Context<Self>) {
        for draft in self.conflict_drafts.values() {
            draft.update(cx, |draft, cx| draft.leave_window(cx));
        }
        for draft in self.file_drafts.values() {
            draft.update(cx, |draft, cx| draft.leave_window(cx));
        }
    }

    /// Remembers a width for this tab, and for tabs opened later.
    pub fn set_widths(
        &mut self,
        cx: &mut Context<Self>,
        tab: impl FnOnce(&mut Widths),
        new_tabs: impl FnOnce(&mut Settings),
    ) {
        let before = self.widths;
        tab(&mut self.widths);
        if self.widths != before {
            cx.notify();
            update_settings(cx, new_tabs);
        }
    }

    /// Whether the repository has uncommitted changes, once known.
    pub fn change_count(&self) -> usize {
        self.status.value.as_ref().map_or(0, |status| {
            status.staged.len() + status.unstaged.len() + status.conflicts.len()
        })
    }

    pub fn status(&self) -> Option<&Status> {
        self.status.value.as_deref()
    }

    /// The latest changes that were left on the current branch when switching away from it.
    pub fn waiting(&self) -> Option<&Stash> {
        let branch = self.status()?.branch.as_deref()?;
        waiting_on(self.stashes.value.as_ref()?, branch).next()
    }

    pub fn is_busy(&self) -> bool {
        self.running.iter().any(|running| running.op.long)
    }

    /// The operation that the next change has to wait for.
    pub fn changing(&self) -> Option<&Running> {
        self.running.iter().find(|running| running.op.holds_back())
    }

    /// The branch or commit that is being switched to, once that takes long enough to be shown.
    pub fn switching_to(&self) -> Option<&str> {
        let switches = |name: &str| {
            name == "switch" || name.starts_with("switch.") || name == "branch_sync.carry.checking"
        };
        let mut shown = self.running.iter().filter(|running| running.shown);
        shown
            .find(|running| switches(running.op.name))
            .and_then(|running| running.op.target.as_deref())
    }

    fn watch(&mut self, cx: &mut Context<Self>) {
        let (sender, mut receiver) = mpsc::unbounded::<RepoChange>();
        let repo = self.repo.clone();
        // Setting up file system watches walks the worktree, so it stays off the UI thread
        let start = cx.background_spawn(async move {
            gitxium_core::watch::watch(&repo, move |change| {
                let _ = sender.unbounded_send(change);
            })
        });
        self._watch_task = cx.spawn(async move |this, cx| {
            let started = start.await;
            let _ = this.update(cx, |this, cx| match started {
                #[cfg(not(test))]
                Ok(watcher) => this._watcher = Some(watcher),
                #[cfg(test)]
                Ok(watcher) => TEST_WATCHERS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(watcher),
                // The window would otherwise go out of date without a word
                Err(error) => {
                    this.unwatched = true;
                    cx.emit(RepoEvent::Finished(Completion {
                        op: Op::quiet(WATCHING),
                        error: Some(error),
                        entry: None,
                        retry: None,
                        set_aside: false,
                    }));
                }
            });
            // Something may have changed between the first look and the moment the watch was in place
            if this.update(cx, |this, cx| this.refresh_all(cx)).is_err() {
                return;
            }
            while let Some(change) = receiver.next().await {
                if this.update(cx, |this, cx| this.notice(change, cx)).is_err() {
                    return;
                }
            }
        });
    }

    /// Refreshes after a change that was noticed. In the middle of an operation that would read everything twice, and
    /// compete with the operation for a processor that may be busy enough.
    pub fn notice(&mut self, change: RepoChange, cx: &mut Context<Self>) {
        if self.changing().is_none() {
            self.refresh(change, cx);
            return;
        }
        let first = self.postponed.is_none();
        self.postponed = Some(change.and(self.postponed.unwrap_or_default()));
        if first {
            // A commit may wait for its hooks for minutes, while the user goes on editing
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(POSTPONED_FOR).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(change) = this.postponed.take() {
                        this.refresh(change, cx);
                    }
                });
            })
            .detach();
        }
    }

    /// Catches up when nothing reports changes, because the system refused to watch the repository.
    pub fn refresh_unwatched(&mut self, cx: &mut Context<Self>) {
        if self.unwatched {
            self.refresh_all(cx);
        }
    }

    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.refresh(
            RepoChange {
                files: true,
                refs: true,
                journal: true,
            },
            cx,
        );
    }

    /// Reloads only what a change can affect.
    pub fn refresh(&mut self, change: RepoChange, cx: &mut Context<Self>) {
        if change.files || change.refs {
            self.load_status(cx);
            self.load(
                |this| &mut this.local_files,
                |repo| repo.local_files().map(Arc::new),
                |_, _| {},
                cx,
            );
            self.load(
                |this| &mut this.submodules,
                |repo| repo.submodules().map(Arc::new),
                |_, _| {},
                cx,
            );
            self.load(
                |this| &mut this.flow,
                |repo| {
                    let config = repo.flow_config()?;
                    let pending = match &config {
                        Some(_) => repo.flow_pending()?,
                        None => None,
                    };
                    Ok(Arc::new(FlowState { config, pending }))
                },
                |_, _| {},
                cx,
            );
            self.load(
                |this| &mut this.shared_actions,
                |repo| Ok(repo.shared_actions()?.map(Arc::new)),
                |_, _| {},
                cx,
            );
        }
        if change.refs {
            self.load(
                |this| &mut this.recent,
                |repo| repo.recent_branches(RECENT_BRANCHES).map(Arc::new),
                |_, _| {},
                cx,
            );
            self.load(
                |this| &mut this.refs,
                |repo| repo.refs().map(|refs| Arc::new(RefIndex::new(refs))),
                |this, cx| {
                    cx.emit(RepoEvent::Refs);
                    this.reload_history_if_moved(cx);
                },
                cx,
            );
            self.load(
                |this| &mut this.remotes,
                |repo| repo.remotes().map(Arc::new),
                |_, _| {},
                cx,
            );
            self.load(
                |this| &mut this.sync,
                |repo| repo.sync_plan(None).map(Arc::new),
                |_, _| {},
                cx,
            );
            self.load(
                |this| &mut this.stashes,
                |repo| repo.stashes().map(Arc::new),
                |_, _| {},
                cx,
            );
            self.load(
                |this| &mut this.worktrees,
                |repo| repo.worktrees().map(Arc::new),
                |_, _| {},
                cx,
            );
        }
        if change.journal {
            self.load_journal(cx);
        }
    }

    /// Runs a read in the background and stores it in a slot, dropping stale results. A value that is equal to the one
    /// before is given up for it, so that views can tell by the pointer that nothing changed.
    fn load<T: Clone + PartialEq + Send + Sync + 'static>(
        &mut self,
        slot: fn(&mut Self) -> &mut Load<T>,
        read: fn(&Repository) -> Result<T>,
        done: fn(&mut Self, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) {
        let Some(generation) = slot(self).begin_or_queue() else {
            return;
        };
        let (repo, before) = (self.repo.clone(), slot(self).value.clone());
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move {
                let value = read(&repo)?;
                Ok(before.filter(|before| *before == value).unwrap_or(value))
            });
            let result = result.await;
            let _ = this.update(cx, |this, cx| {
                let before = slot(this).value.clone();
                if !slot(this).finish(generation, result) {
                    return;
                }
                discard(before, cx);
                done(this, cx);
                cx.notify();
                if slot(this).take_again() {
                    this.load(slot, read, done, cx);
                }
            });
        })
        .detach();
        Self::mark_slow_later(slot, generation, cx);
    }

    fn mark_slow_later<T: 'static>(
        slot: fn(&mut Self) -> &mut Load<T>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if slot(this).mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn load_status(&mut self, cx: &mut Context<Self>) {
        self.load(
            |this| &mut this.status,
            |repo| repo.status().map(Arc::new),
            |this, cx| {
                this.status_revision += 1;
                cx.emit(RepoEvent::Status);
                this.reload_history_if_moved(cx);
                this.load_sequence(cx);
                this.load_phantoms(cx);
                this.remember(cx);
            },
            cx,
        );
    }

    fn load_sequence(&mut self, cx: &mut Context<Self>) {
        if self.status().is_none_or(|status| status.ongoing.is_none()) {
            self.sequence.clear();
            return;
        }
        self.load(
            |this| &mut this.sequence,
            |repo| Ok(repo.sequence_progress()?.map(Arc::new)),
            |_, _| {},
            cx,
        );
    }

    fn load_journal(&mut self, cx: &mut Context<Self>) {
        // The previous newest entry tells which entries are new and made by someone else
        let before = self
            .journal
            .value
            .as_ref()
            .map(|entries| entries.first().map(|entry| entry.id.clone()).unwrap_or_default());
        let Some(generation) = self.journal.begin_or_queue() else {
            return;
        };
        let repo = self.repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { repo.journal(JOURNAL_LIMIT).map(Arc::new) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.journal.finish(generation, result) {
                    return;
                }
                if let (Some(before), Some(entries)) = (before, &this.journal.value) {
                    let newest = entries
                        .iter()
                        .take_while(|entry| entry.id > before)
                        .find(|entry| entry.actor != Actor::User);
                    if let Some(entry) = newest {
                        cx.emit(RepoEvent::External(entry.clone()));
                    }
                }
                cx.emit(RepoEvent::Journal);
                cx.notify();
                if this.journal.take_again() {
                    this.load_journal(cx);
                }
            });
        })
        .detach();
    }

    /// The command behind "refresh": also reloads history when no ref has moved.
    pub fn refresh_everything(&mut self, cx: &mut Context<Self>) {
        self.load_history(cx);
        self.refresh_all(cx);
    }

    /// Identifies the commits the listed history starts from, and HEAD, whose commits are marked. Names do not matter:
    /// a branch that goes away changes nothing while another one leads to the same commits.
    fn tips(&self, cx: &App) -> Option<u64> {
        let (Some(refs), Some(status)) = (&self.refs.value, &self.status.value) else {
            return None;
        };
        let mut hasher = DefaultHasher::new();
        status.head.hash(&mut hasher);
        match self.listed_scope(cx).refs {
            ScopeRefs::All => refs.commits().hash(&mut hasher),
            ScopeRefs::Current => {}
            ScopeRefs::Chosen(names) => {
                let chosen: Vec<_> = names.iter().filter_map(|name| refs.find(name)).collect();
                for info in &chosen {
                    info.target.hash(&mut hasher);
                }
                if chosen.is_empty() {
                    // Everything is listed then
                    refs.commits().hash(&mut hasher);
                }
            }
        }
        Some(hasher.finish())
    }

    /// Loading history is the most expensive read, so it runs only when it would list something else.
    fn reload_history_if_moved(&mut self, cx: &mut Context<Self>) {
        let Some(tips) = self.tips(cx) else {
            return;
        };
        if *self.history_tips.get_or_insert(tips) != tips {
            self.load_history(cx);
        }
    }

    pub fn scope(&self) -> &HistoryScope {
        &self.scope
    }

    /// Ends the reading of the history that is going on.
    #[cfg(test)]
    pub fn history_cancel(&self) -> Cancel {
        self.history_cancel.clone()
    }

    /// What is really listed: simple mode has no choice.
    fn listed_scope(&self, cx: &App) -> HistoryScope {
        if crate::settings::settings(cx).simple {
            HistoryScope::default()
        } else {
            self.scope.clone()
        }
    }

    /// Lists another part of the history, or sorts it differently.
    pub fn set_scope(&mut self, scope: HistoryScope, cx: &mut Context<Self>) {
        if self.scope != scope {
            self.scope = scope;
            self.reload_scope(cx);
        }
    }

    /// Also needed when the mode changes, because simple mode always lists everything.
    pub fn reload_scope(&mut self, cx: &mut Context<Self>) {
        self.history_replaced = true;
        self.load_history(cx);
        cx.notify();
    }

    /// Reads the history from now on. Called as soon as the repository is shown instead of waiting for refs, so the
    /// first screen appears sooner.
    pub fn want_history(&mut self, cx: &mut Context<Self>) {
        if !self.history_wanted {
            self.history_wanted = true;
            self.load_history(cx);
        }
    }

    /// Streams history. The first load shows rows as they arrive; a refresh replaces the shown list
    /// only once it covers what is on screen, so scrolling and selection stay put.
    fn load_history(&mut self, cx: &mut Context<Self>) {
        if !self.history_wanted {
            return;
        }
        // A newer load makes the running one pointless: refs have moved since it started
        self.history_cancel.cancel();
        self.history_cancel = Cancel::new();
        let generation = self.history.begin();
        self.history_tips = self.tips(cx);
        let (sender, receiver) = mpsc::unbounded::<Arc<HistoryChunk>>();
        let (repo, cancel) = (self.repo.clone(), self.history_cancel.clone());
        let scope = self.listed_scope(cx);
        let read = cx.background_spawn(async move {
            let query = HistoryQuery {
                revisions: scope.revisions(&repo)?,
                order: scope.order,
                ..HistoryQuery::default()
            };
            let mut builder = GraphBuilder::new();
            // At the same time as the history, so that the first screen does not wait for another process.
            // Fails before the first commit, when there is nothing to mark either
            let mut head = Some(std::thread::spawn({
                let repo = repo.clone();
                move || repo.resolve("HEAD").ok()
            }));
            let mut ancestry = Ancestry::default();
            repo.history(&query, &cancel, &mut |commits| {
                if let Some(head) = head.take() {
                    ancestry = Ancestry::of(head.join().ok().flatten());
                }
                sender
                    .unbounded_send(layout(&mut builder, Some(&mut ancestry), commits))
                    .is_ok()
            })
        });
        cx.spawn(async move |this, cx| {
            let mut fresh = CommitList::default();
            // Whatever has arrived is shown at once. One at a time, batches that arrive faster than views follow would
            // keep this going without a pause, and the window could not react until all of them are through
            let mut receiver = receiver.ready_chunks(BATCHES_AT_ONCE);
            while let Some(batches) = receiver.next().await {
                batches.into_iter().for_each(|rows| fresh.push(rows));
                let current = this.update(cx, |this, cx| {
                    if !this.history.is_current(generation) {
                        return false;
                    }
                    let replaced = std::mem::take(&mut this.history_replaced);
                    if replaced || this.history.value.is_none() || fresh.len() > this.history_needed {
                        discard(this.history.value.replace(fresh.clone()), cx);
                        cx.emit(RepoEvent::History);
                        cx.notify();
                    }
                    true
                });
                if !matches!(current, Ok(true)) {
                    cx.update(|cx| discard(fresh, cx));
                    return;
                }
            }
            let result = read.await.map(|()| fresh);
            let _ = this.update(cx, |this, cx| {
                if this.history.finish(generation, result) {
                    this.history_replaced = false;
                    cx.emit(RepoEvent::History);
                    cx.notify();
                }
            });
        })
        .detach();
        Self::mark_slow_later(|this| &mut this.history, generation, cx);
    }

    /// Keeps the recent list's branch and "unsaved changes" mark current.
    fn remember(&self, cx: &mut App) {
        let Some(status) = self.status() else {
            return;
        };
        let entry = RecentRepo {
            path: self.path(),
            branch: status.branch.clone(),
            dirty: !status.is_clean(),
        };
        let known = crate::settings::settings(cx).recent.contains(&entry);
        if !known {
            remember_repo(cx, entry);
        }
    }

    /// Lists work as running until `release`, for views that prepare a change themselves.
    pub fn hold(&mut self, op: Op, cancel: Cancel, cx: &mut Context<Self>) -> u64 {
        let id = self.next_op;
        self.next_op += 1;
        let shown = op.long;
        self.running.push(Running {
            op,
            cancel,
            progress: None,
            shown,
            id,
        });
        cx.notify();
        if !shown {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SLOW_AFTER).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(running) = this.running.iter_mut().find(|running| running.id == id) {
                        running.shown = true;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        id
    }

    pub fn release(&mut self, id: u64, cx: &mut Context<Self>) {
        self.running.retain(|running| running.id != id);
        if self.changing().is_none()
            && let Some(change) = self.postponed.take()
        {
            self.refresh(change, cx);
        }
        cx.notify();
    }

    /// Runs an operation in the background, then refreshes and reports the outcome.
    /// Resolves to `None` when it failed; the error has already been reported.
    pub fn run<T: Send + 'static>(
        &mut self,
        op: Op,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Repository, &Cancel, &mut (dyn FnMut(Progress) + Send)) -> Result<T> + Send + 'static,
    ) -> Task<Option<T>> {
        self.run_or_retry(op, None, cx, work)
    }

    /// Like `run`; a report of a failure then offers `retry` where that helps.
    pub fn run_or_retry<T: Send + 'static>(
        &mut self,
        op: Op,
        retry: Option<Retry>,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Repository, &Cancel, &mut (dyn FnMut(Progress) + Send)) -> Result<T> + Send + 'static,
    ) -> Task<Option<T>> {
        let cancel = Cancel::new();
        let id = self.hold(op.clone(), cancel.clone(), cx);
        let progress: Arc<Mutex<Option<Progress>>> = Arc::default();
        if op.long {
            Self::follow_progress(id, progress.clone(), cx);
        }
        let quiet = op.quiet;
        let repo = self.repo_for(&op);
        let set_aside = repo.sets_local_files_aside();
        // Ahead of the reads that wait for a thread: this is what the user is waiting for
        let work = cx
            .background_executor()
            .spawn_with_priority(Priority::High, async move {
                let newest = || repo.journal(1).ok()?.pop().map(|entry| entry.id);
                let before = if quiet { None } else { newest() };
                let result = work(&repo, &cancel, &mut |update| {
                    if let Ok(mut latest) = progress.lock() {
                        *latest = Some(update);
                    }
                });
                // An agent may have written after us, so its entry must not be taken for ours
                let entry = (!quiet)
                    .then(|| repo.journal(20).ok())
                    .flatten()
                    .and_then(|entries| {
                        entries
                            .into_iter()
                            .take_while(|entry| Some(&entry.id) != before.as_ref())
                            .find(|entry| entry.actor == repo.actor() && entry.changed)
                    })
                    .map(|entry| entry.id);
                (result, entry)
            });
        // Detached from the caller through a channel: closing the view must not cancel a repository change
        let (sender, receiver) = futures::channel::oneshot::channel();
        cx.spawn(async move |this, cx| {
            let (result, entry) = work.await;
            let error = result.as_ref().err().cloned();
            let _ = this.update(cx, |this, cx| {
                this.running.retain(|running| running.id != id);
                // The watcher would notice too, but only after its debounce delay
                let change = RepoChange {
                    files: true,
                    // Asking a remote moves its branches here, even when it reports nothing
                    refs: !op.quiet || op.long,
                    journal: true,
                };
                let postponed = this.postponed.take().unwrap_or_default();
                this.refresh(change.and(postponed), cx);
                let retry = retry.filter(|_| error.is_some());
                cx.emit(RepoEvent::Finished(Completion {
                    op,
                    error,
                    entry,
                    retry,
                    set_aside,
                }));
                cx.notify();
            });
            let _ = sender.send(result.ok());
        })
        .detach();
        cx.spawn(async move |_, _| receiver.await.ok().flatten())
    }

    /// Copies progress to the UI at a steady pace; git may report thousands of updates per second.
    fn follow_progress(id: u64, progress: Arc<Mutex<Option<Progress>>>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(100)).await;
                let latest = progress.lock().ok().and_then(|mut latest| latest.take());
                let running = this.update(cx, |this, cx| {
                    let Some(running) = this.running.iter_mut().find(|running| running.id == id) else {
                        return false;
                    };
                    if latest.is_some() && running.progress != latest {
                        running.progress = latest;
                        cx.notify();
                    }
                    true
                });
                if !matches!(running, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    pub fn cancel_running(&self) {
        for running in self.running.iter().filter(|running| running.op.long) {
            running.cancel.cancel();
        }
    }
}
