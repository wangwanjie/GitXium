//! One open repository: chooses the views for the current mode and carries out repository commands.

mod places;
mod terminals;

use std::rc::Rc;

use gitxium_core::{line_history::LineHistoryQuery, merge::Choice, model::DiffSource};
use gitxium_i18n::t;
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, MouseButton, NavigationDirection, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    base::motion::{Transition, TransitionState},
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        resizable::{h_resizable, resizable_panel},
        tab::{Tab, TabBar},
        v_flex,
    },
    div, px, rems,
};
use serde::{Deserialize, Serialize};

use places::Places;
pub use places::Trail;

use super::{
    blame::{BlameEvent, BlameView},
    browser::BrowserView,
    changes::ChangesView,
    commit_box::CommitBox,
    common,
    compare::{self, CompareEvent, CompareView},
    conflict::ConflictView,
    diff_pane::DiffPane,
    flow_banner,
    history::{HistoryEvent, HistoryView},
    hosting::{HostingView, Kind as HostingKind},
    journal::{JournalEvent, JournalView},
    line_history::{LineHistoryEvent, LineHistoryView},
    luggage::{Luggage, TabView},
    preview::{PreviewEvent, PreviewList, QuickPreview as PreviewView},
    reflog::{ReflogEvent, ReflogView},
    rescue::{RescueEvent, RescueView, Section},
    sequence,
    sidebar::{Page, Sidebar, SidebarEvent},
    simple::{Include, SimpleChanges, TimelineView},
    sync_status,
    terminal::TerminalPanel,
    toolbar, waiting,
};
use crate::{
    actions::{
        Dismiss, perform, registry,
        target::{FileSource, Files, Kind, Object, Target},
    },
    closing::{Stop, Work},
    commands::{CompareEnd, Navigate},
    format,
    icons::IconName,
    motion::{self, Swap},
    settings::{AppSettings, settings, update_settings},
    state::{HistoryScope, RepoEvent, RepoState, filter::SavedFilter},
    surface, windows,
};

/// The files or the commit that commands act on by default are no longer the same.
pub struct SelectionChanged;

struct Professional {
    sidebar: Entity<Sidebar>,
    changes: Entity<ChangesView>,
    history: Entity<HistoryView>,
    _subscriptions: Vec<Subscription>,
}

struct Simple {
    changes: Entity<SimpleChanges>,
    timeline: Entity<TimelineView>,
    _subscriptions: [Subscription; 2],
}

/// A page about one file, shown over the current page until it is closed.
#[derive(Clone)]
struct OpenFile {
    spec: Rc<FileSpec>,
    view: FilePage,
    _subscriptions: Rc<Vec<Subscription>>,
}

/// What a page about a file is made from, in any window or session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileSpec {
    path: String,
    subject: Subject,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Subject {
    /// Without a commit, the file on disk is shown.
    Blame {
        commit: Option<String>,
        line: Option<u32>,
    },
    History,
    Compare(CompareEnd, CompareEnd),
    Browser {
        commit: String,
        name: String,
    },
    Lines(LineHistoryQuery),
    Reflog(String),
}

#[derive(Clone)]
enum FilePage {
    Blame(Entity<BlameView>),
    History(Entity<HistoryView>),
    Compare(Entity<CompareView>),
    Browser(Entity<BrowserView>),
    Lines(Entity<LineHistoryView>),
    Reflog(Entity<ReflogView>),
}

/// The quick preview over the current page.
struct Overlay {
    view: Entity<PreviewView>,
    /// Gets the keyboard back, so the list goes on where it was.
    previous: Option<FocusHandle>,
    _subscription: Subscription,
}

pub struct Workspace {
    pub state: Entity<RepoState>,
    pub page: Page,
    // Each mode's views are created on first use: most people only ever use one of them
    professional: Option<Professional>,
    simple: Option<Simple>,
    journal: Entity<JournalView>,
    rescue: Entity<RescueView>,
    hosting: Entity<HostingView>,
    file: Option<OpenFile>,
    places: Places,
    preview: Option<Overlay>,
    /// A diff that fills the window instead of the page it is on.
    full: Option<Entity<DiffPane>>,
    /// Made when the terminals are first shown in this window.
    terminal: Option<Entity<TerminalPanel>>,
    /// They were shown instead of the repository when last looked at.
    terminal_full: bool,
    /// The mode on screen; the preview belongs to a list of that mode.
    simple_shown: bool,
    /// What this tab brought from another window and what the views of a mode have not taken yet.
    luggage: Luggage,
    /// How far the sidebar has come out, from 0 to 1.
    sidebar_shown: TransitionState<f32>,
    /// Fades a page in: the mode, the page, and the page about a file over it.
    swap: Swap<(bool, Page, Option<*const FileSpec>)>,
}

impl EventEmitter<SelectionChanged> for Workspace {}

fn nothing_to_find(window: &mut Window, cx: &mut App) {
    struct NothingToFind;
    let notice = Notification::info(t!("app.find.unavailable"));
    window.push_notification(notice.id::<NothingToFind>(), cx);
}

impl Workspace {
    pub fn new(
        state: Entity<RepoState>,
        luggage: Luggage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        state.update(cx, |state, cx| {
            state.widths = luggage.view.widths;
            state.set_scope(luggage.view.scope.clone(), cx);
        });
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        cx.subscribe_in(&state, window, |_, _, event: &RepoEvent, window, cx| {
            if let RepoEvent::Navigate(target) = event {
                let target = target.clone();
                // The menu that asked for it still has to close and return the focus
                cx.defer_in(window, move |this, window, cx| this.navigate(target, window, cx));
            }
        })
        .detach();
        cx.observe_global_in::<AppSettings>(window, |this, window, cx| {
            if this.simple_shown != settings(cx).simple {
                this.simple_shown = settings(cx).simple;
                this.preview = None;
                this.leave_full(cx);
                this.forget_places();
                this.state.update(cx, |state, cx| {
                    if *state.scope() != HistoryScope::default() {
                        state.reload_scope(cx);
                    }
                });
            }
            this.ensure_mode(window, cx);
            cx.notify();
        })
        .detach();
        let journal = cx.new(|cx| JournalView::new(state.clone(), cx));
        journal.update(cx, |journal, cx| journal.unpack(&luggage.view.journal, cx));
        cx.observe(&journal, |_, _, cx| cx.emit(SelectionChanged))
            .detach();
        cx.subscribe(&journal, |this, _, event: &JournalEvent, cx| match event {
            JournalEvent::Moved(place) => this.left_journal(place.clone(), cx),
        })
        .detach();
        let rescue = cx.new(|cx| RescueView::new(state.clone(), cx));
        rescue.update(cx, |rescue, cx| rescue.unpack(&luggage.view.rescue, cx));
        cx.observe(&rescue, |_, _, cx| cx.emit(SelectionChanged)).detach();
        cx.subscribe_in(
            &rescue,
            window,
            |this, _, event: &RescueEvent, window, cx| match event {
                RescueEvent::OpenPath(path) => {
                    let target = Target::outside(Object::Project(path.clone()));
                    perform(&registry::OPEN_PROJECT, Some(target), window, cx);
                }
                RescueEvent::Reveal(id) => this.reveal(id, window, cx),
            },
        )
        .detach();
        let hosting = cx.new(|cx| HostingView::new(state.clone(), &luggage.view.hosting, window, cx));
        cx.observe(&hosting, |_, _, cx| cx.emit(SelectionChanged))
            .detach();
        let mut this = Self {
            state,
            page: luggage.view.page,
            professional: None,
            simple: None,
            journal,
            rescue,
            hosting,
            file: None,
            places: Places::default(),
            preview: None,
            full: None,
            terminal: None,
            terminal_full: false,
            simple_shown: settings(cx).simple,
            luggage,
            sidebar_shown: TransitionState::default(),
            swap: Swap::default(),
        };
        this.ensure_mode(window, cx);
        let trail = std::mem::take(&mut this.luggage.trail);
        let over = this.luggage.view.over.take();
        if !this.simple_shown {
            this.unpack_trail(trail, over, window, cx);
        }
        this.follow_terminals(window, cx);
        this.journal.update(cx, |journal, cx| {
            journal.set_active(this.page == Page::Journal, cx)
        });
        this.rescue
            .update(cx, |rescue, cx| rescue.set_active(this.page == Page::Rescue, cx));
        this.hosting.update(cx, |hosting, cx| {
            hosting.set_active(this.page == Page::Hosting, cx)
        });
        this
    }

    #[cfg(test)]
    pub fn sidebar(&self) -> Option<&Entity<Sidebar>> {
        self.professional.as_ref().map(|views| &views.sidebar)
    }

    /// Where the user is, in terms that survive the views.
    pub fn view(&self, cx: &App) -> TabView {
        let mut view = self.luggage.view.clone();
        view.page = self.page;
        view.terminal = self.is_terminal(cx);
        view.terminal_panel = self.state.read(cx).terminals.read(cx).has_panel();
        view.over = self
            .file
            .as_ref()
            .map(|file| FileSpec::clone(&file.current_spec(cx)));
        view.journal = self.journal.read(cx).look(cx);
        view.rescue = self.rescue.read(cx).look(cx);
        view.hosting = self.hosting.read(cx).look(cx);
        view.widths = self.state.read(cx).widths;
        view.scope = self.state.read(cx).scope().clone();
        if let Some(views) = &self.professional {
            view.sidebar = views.sidebar.read(cx).look().clone();
        }
        // Both modes list the changes, and the one in use knows which file is meant
        if settings(cx).simple {
            if let Some(simple) = &self.simple {
                simple.changes.read(cx).describe(&mut view, cx);
                simple.timeline.read(cx).describe(&mut view, cx);
            }
        } else if let Some(views) = &self.professional {
            views.changes.read(cx).describe(&mut view, cx);
            views.history.read(cx).describe(&mut view, cx);
        }
        view
    }

    /// Everything the user would miss in another window. What was never unpacked travels on.
    pub fn pack(&mut self, cx: &mut App) -> Luggage {
        let state = self.state.clone();
        state.update(cx, |state, cx| state.leave_window(cx));
        let simple = self.simple.as_ref();
        let professional = self.professional.as_ref();
        Luggage {
            view: self.view(cx),
            trail: self.pack_trail(cx),
            simple: simple
                .map(|views| views.changes.read(cx).pack(cx))
                .or_else(|| self.luggage.simple.take()),
            professional: professional
                .map(|views| views.changes.read(cx).pack(cx))
                .or_else(|| self.luggage.professional.take()),
        }
    }

    /// Saving a version, writing a message or saving the result of a conflict is still going on in one of the views.
    pub fn is_working(&self, cx: &App) -> bool {
        let simple = self.simple.as_ref();
        let professional = self.professional.as_ref();
        simple.is_some_and(|views| views.changes.read(cx).is_working(cx))
            || professional.is_some_and(|views| views.changes.read(cx).is_working(cx))
    }

    /// What would be interrupted or lost if this tab went away now.
    pub fn at_stake(&self, cx: &App) -> Vec<Work> {
        let state = self.state.read(cx);
        let mut all: Vec<Work> = state
            .running
            .iter()
            .filter(|running| !running.op.only_looks())
            .map(|running| {
                let cancel = running.cancel.clone();
                // Only long operations listen to it; the others are over before anyone could stop them
                let stop = running
                    .op
                    .long
                    .then(|| -> Stop { Rc::new(move |_| cancel.cancel()) });
                Work::running(format::operation(&running.op, cx), stop)
            })
            .collect();
        for commit_box in self.commit_boxes(cx) {
            all.extend(CommitBox::at_stake(commit_box, cx));
        }
        // What a mode that is not in use has not unpacked is written work all the same
        let packed = [
            self.luggage.simple.as_ref().map(|work| &work.message),
            self.luggage.professional.as_ref().map(|work| &work.message),
        ];
        if packed.into_iter().flatten().any(|draft| draft.is_written()) {
            all.push(Work::unsaved(t!("app.closing.message")));
        }
        let open = state.status().map(|status| status.conflicts.as_slice());
        all.extend(open.unwrap_or_default().iter().filter_map(|file| {
            let draft = state.conflict_drafts.get(&file.path)?;
            let written = draft.read(cx).is_written();
            written.then(|| Work::unsaved(t!("app.closing.conflict", name = file.path)))
        }));
        let mut edited: Vec<_> = state
            .file_drafts
            .iter()
            .filter(|(_, draft)| draft.read(cx).touched)
            .map(|(path, _)| path)
            .collect();
        edited.sort();
        all.extend(
            edited
                .into_iter()
                .map(|path| Work::unsaved(t!("diff.edit.closing", name = path))),
        );
        if !state.hosting_drafts.is_empty() {
            all.push(Work::unsaved(t!("hosting.unsent")));
        }
        if state.unsaved_plan.as_ref().is_some_and(|unsaved| unsaved(cx)) {
            all.push(Work::unsaved(t!("app.closing.plan")));
        }
        all.extend(state.terminals.read(cx).at_stake());
        all
    }

    fn commit_boxes<'a>(&'a self, cx: &'a App) -> impl Iterator<Item = &'a Entity<CommitBox>> {
        let simple = self.simple.iter().map(|views| &views.changes.read(cx).commit_box);
        let professional = self
            .professional
            .iter()
            .map(|views| &views.changes.read(cx).commit_box);
        simple.chain(professional)
    }

    fn ensure_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if settings(cx).simple {
            if self.simple.is_none() {
                let changes = cx.new(|cx| SimpleChanges::new(self.state.clone(), window, cx));
                let (view, work) = (self.luggage.view.clone(), self.luggage.simple.take());
                changes.update(cx, |changes, cx| changes.unpack(&view, work, window, cx));
                let timeline = cx.new(|cx| TimelineView::new(self.state.clone(), cx));
                timeline.update(cx, |timeline, cx| timeline.unpack(&view, cx));
                let subscriptions = [
                    cx.observe(&changes, |_, _, cx| cx.emit(SelectionChanged)),
                    cx.observe(&timeline, |_, _, cx| cx.emit(SelectionChanged)),
                ];
                self.simple = Some(Simple {
                    changes,
                    timeline,
                    _subscriptions: subscriptions,
                });
            }
        } else if self.professional.is_none() {
            let look = self.luggage.view.sidebar.clone();
            let sidebar = cx.new(|cx| Sidebar::new(self.state.clone(), look, cx));
            sidebar.update(cx, |sidebar, cx| sidebar.set_page(self.page, cx));
            let changes = cx.new(|cx| ChangesView::new(self.state.clone(), window, cx));
            let history = cx.new(|cx| HistoryView::new(self.state.clone(), None, window, cx));
            let (view, work) = (self.luggage.view.clone(), self.luggage.professional.take());
            changes.update(cx, |changes, cx| changes.unpack(&view, work, window, cx));
            history.update(cx, |history, cx| history.unpack(&view, window, cx));
            let subscriptions = vec![
                cx.subscribe_in(
                    &sidebar,
                    window,
                    |this, _, event: &SidebarEvent, window, cx| match event {
                        SidebarEvent::Open(page) => this.show(*page, window, cx),
                        SidebarEvent::Reveal(id) => this.reveal(id, window, cx),
                    },
                ),
                cx.observe(&sidebar, |_, _, cx| cx.emit(SelectionChanged)),
                cx.observe(&changes, |_, _, cx| cx.emit(SelectionChanged)),
                cx.observe(&history, |_, _, cx| cx.emit(SelectionChanged)),
                self.follow_steps(&history, window, cx),
            ];
            self.professional = Some(Professional {
                sidebar,
                changes,
                history,
                _subscriptions: subscriptions,
            });
        }
    }

    fn follow_steps(
        &self,
        history: &Entity<HistoryView>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(
            history,
            window,
            |this, view, event: &HistoryEvent, window, cx| match event {
                HistoryEvent::Moved(place) => this.left(view.clone(), (**place).clone(), cx),
                HistoryEvent::OpenChanges => this.show(Page::Changes, window, cx),
            },
        )
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != page || self.file.is_some() {
            self.leave(cx);
        }
        self.set_page(page, cx);
        self.focus(window, cx);
        cx.notify();
    }

    fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.show_repository(cx);
        self.page = page;
        self.file = None;
        self.preview = None;
        self.leave_full(cx);
        self.rescue
            .update(cx, |rescue, cx| rescue.set_active(page == Page::Rescue, cx));
        self.journal
            .update(cx, |journal, cx| journal.set_active(page == Page::Journal, cx));
        self.hosting
            .update(cx, |hosting, cx| hosting.set_active(page == Page::Hosting, cx));
        if let Some(professional) = &self.professional {
            professional
                .sidebar
                .update(cx, |sidebar, cx| sidebar.set_page(page, cx));
        }
    }

    pub fn show_rescue(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.rescue
            .update(cx, |rescue, cx| rescue.set_section(section, cx));
        self.show(Page::Rescue, window, cx);
    }

    pub fn show_hosting(&mut self, kind: HostingKind, window: &mut Window, cx: &mut Context<Self>) {
        self.hosting.update(cx, |hosting, cx| hosting.show(kind, cx));
        self.show(Page::Hosting, window, cx);
    }

    #[cfg(test)]
    pub fn pointed_file(&self, cx: &App) -> Option<gpui_kit::ElementId> {
        self.shown_history()?.read(cx).pointed_file(cx)
    }

    #[cfg(test)]
    pub fn hosting(&self) -> Entity<HostingView> {
        self.hosting.clone()
    }

    /// Gives the current page the keyboard.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(terminal) = self.full_terminal(cx) {
            terminal.update(cx, |terminal, cx| terminal.focus(window, cx));
        } else if let Some(preview) = &self.preview {
            preview.view.update(cx, |preview, cx| preview.focus(window, cx));
        } else if let Some(full) = &self.full {
            full.update(cx, |diff, cx| diff.focus(window, cx));
        } else if let (Some(file), false) = (&self.file, settings(cx).simple) {
            match &file.view {
                FilePage::Blame(view) => view.update(cx, |view, cx| view.focus(window, cx)),
                FilePage::History(view) => view.update(cx, |view, cx| view.focus(window, cx)),
                FilePage::Compare(view) => view.update(cx, |view, cx| view.focus(window, cx)),
                FilePage::Browser(view) => view.update(cx, |view, cx| view.focus(window, cx)),
                FilePage::Lines(view) => view.update(cx, |view, cx| view.focus(window, cx)),
                FilePage::Reflog(view) => view.update(cx, |view, cx| view.focus(window, cx)),
            }
        } else if self.page == Page::Journal {
            self.journal.update(cx, |journal, cx| journal.focus(window, cx));
        } else if self.page == Page::Rescue {
            self.rescue.update(cx, |rescue, cx| rescue.focus(window, cx));
        } else if self.page == Page::Hosting {
            self.hosting.update(cx, |hosting, cx| hosting.focus(window, cx));
        } else if settings(cx).simple {
            if let Some(simple) = &self.simple {
                match self.page {
                    Page::Changes => simple.changes.update(cx, |view, cx| view.focus(window, cx)),
                    _ => simple.timeline.update(cx, |view, cx| view.focus(window, cx)),
                }
            }
        } else if let Some(professional) = &self.professional {
            match self.page {
                Page::Changes => professional.changes.update(cx, |view, cx| view.focus(window, cx)),
                _ => professional.history.update(cx, |view, cx| view.focus(window, cx)),
            }
        }
    }

    pub fn reveal_head(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let head = self
            .state
            .read(cx)
            .status()
            .and_then(|status| status.head.clone());
        if let Some(head) = head {
            self.reveal(&head, window, cx);
        }
    }

    /// Shows the branch that is checked out in the sidebar.
    pub fn locate_branch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.in_sidebar(cx, |sidebar, cx| sidebar.locate_head(window, cx));
    }

    pub fn fold_branches(&mut self, folded: bool, cx: &mut Context<Self>) {
        self.in_sidebar(cx, |sidebar, cx| sidebar.fold_all(folded, cx));
    }

    /// Folds the sidebar away or brings it back, in all windows.
    pub fn toggle_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sidebar = self.professional.as_ref().map(|views| &views.sidebar);
        // Nobody could see where the keyboard is
        if sidebar.is_some_and(|sidebar| sidebar.read(cx).has_focus(window, cx)) {
            self.focus(window, cx);
        }
        update_settings(cx, |settings| settings.sidebar_hidden ^= true);
        cx.notify();
    }

    /// Whether the page on screen has its own button for the sidebar.
    fn has_sidebar_button(&self, cx: &App) -> bool {
        let history = self.professional.as_ref().map(|views| &views.history);
        self.page == Page::History
            && self.file.is_none()
            && history.is_some_and(|history| !history.read(cx).covers())
    }

    /// A terminal or a diff that fills the window would hide what happens there, and so would a sidebar that is folded
    /// away.
    fn in_sidebar(&mut self, cx: &mut Context<Self>, act: impl FnOnce(&mut Sidebar, &mut Context<Sidebar>)) {
        update_settings(cx, |settings| settings.sidebar_hidden = false);
        self.show_repository(cx);
        self.leave_full(cx);
        if let Some(professional) = &self.professional {
            professional.sidebar.update(cx, act);
        }
        cx.notify();
    }

    pub fn reveal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.leave(cx);
        self.set_page(Page::History, cx);
        self.focus(window, cx);
        if let Some(professional) = &self.professional {
            professional
                .history
                .update(cx, |history, cx| history.reveal(id, window, cx));
        }
    }

    /// Opens the journal at one entry.
    pub fn reveal_entry(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_journal(false, window, cx);
        self.journal.update(cx, |journal, cx| journal.reveal(id, cx));
    }

    /// Opens the tasks next to the journal.
    pub fn show_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_journal(true, window, cx);
    }

    fn open_journal(&mut self, tasks: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Remembered before the tab changes, or going back would lead to the new one
        self.leave(cx);
        self.journal
            .update(cx, |journal, cx| journal.show_tasks(tasks, cx));
        self.set_page(Page::Journal, cx);
        self.focus(window, cx);
        cx.notify();
    }

    /// Ticks files in simple mode's list.
    pub fn include(&mut self, files: &Files, include: Include, cx: &mut Context<Self>) {
        if let Some(simple) = &self.simple {
            simple
                .changes
                .update(cx, |changes, cx| changes.include(files, include, cx));
        }
    }

    fn open_file(&mut self, path: String, subject: Subject, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.build_file(Rc::new(FileSpec { path, subject }), window, cx);
        self.leave(cx);
        self.show_repository(cx);
        self.preview = None;
        self.leave_full(cx);
        self.file = Some(file);
        self.focus(window, cx);
        cx.notify();
    }

    fn build_file(&self, spec: Rc<FileSpec>, window: &mut Window, cx: &mut Context<Self>) -> OpenFile {
        let (repo, path) = (self.state.clone(), spec.path.clone());
        let (view, subscriptions) =
            match &spec.subject {
                Subject::Blame { commit, line } => {
                    let blame = cx.new(|cx| BlameView::new(repo, path, commit.clone(), *line, cx));
                    let subscription = cx.subscribe_in(
                        &blame,
                        window,
                        |this, _, event: &BlameEvent, window, cx| match event {
                            BlameEvent::SelectCommit(id) => this.reveal(id, window, cx),
                            BlameEvent::Before { commit, path, line } => {
                                let (commit, line) = (Some(commit.clone()), Some(*line));
                                this.open_file(path.clone(), Subject::Blame { commit, line }, window, cx);
                            }
                        },
                    );
                    (FilePage::Blame(blame), vec![subscription])
                }
                Subject::History => {
                    let history = cx.new(|cx| HistoryView::new(repo, Some(path), window, cx));
                    let subscriptions = vec![
                        self.follow_steps(&history, window, cx),
                        cx.observe(&history, |_, _, cx| cx.emit(SelectionChanged)),
                    ];
                    (FilePage::History(history), subscriptions)
                }
                Subject::Compare(from, to) => {
                    let view = cx.new(|cx| CompareView::new(repo, from.clone(), to.clone(), window, cx));
                    let subscription = cx.subscribe_in(
                        &view,
                        window,
                        |this, _, event: &CompareEvent, window, cx| match event {
                            CompareEvent::Close => this.dismiss(window, cx),
                        },
                    );
                    let changed = cx.observe(&view, |_, _, cx| cx.emit(SelectionChanged));
                    (FilePage::Compare(view), vec![subscription, changed])
                }
                Subject::Browser { commit, name } => {
                    let view = cx.new(|cx| BrowserView::new(repo, commit.clone(), name.clone(), window, cx));
                    let subscription = cx.observe(&view, |_, _, cx| cx.emit(SelectionChanged));
                    (FilePage::Browser(view), vec![subscription])
                }
                Subject::Lines(query) => {
                    let view = cx.new(|cx| LineHistoryView::new(repo, query.clone(), cx));
                    let subscriptions = vec![
                        cx.observe(&view, |_, _, cx| cx.emit(SelectionChanged)),
                        cx.subscribe_in(&view, window, |this, _, event: &LineHistoryEvent, window, cx| {
                            match event {
                                LineHistoryEvent::Reveal(id) => this.reveal(id, window, cx),
                            }
                        }),
                    ];
                    (FilePage::Lines(view), subscriptions)
                }
                Subject::Reflog(name) => {
                    let view = cx.new(|cx| ReflogView::new(repo, name.clone(), cx));
                    let subscriptions =
                        vec![
                            cx.observe(&view, |_, _, cx| cx.emit(SelectionChanged)),
                            cx.subscribe_in(&view, window, |this, _, event: &ReflogEvent, window, cx| {
                                match event {
                                    ReflogEvent::Reveal(id) => this.reveal(id, window, cx),
                                }
                            }),
                        ];
                    (FilePage::Reflog(view), subscriptions)
                }
            };
        OpenFile {
            spec,
            view,
            _subscriptions: Rc::new(subscriptions),
        }
    }

    pub fn show_blame(&mut self, files: &Files, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(file) = files.single() {
            let (commit, line) = (None, files.line);
            self.open_file(file.path.clone(), Subject::Blame { commit, line }, window, cx);
        }
    }

    pub fn show_file_history(&mut self, files: &Files, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = files.single().map(|file| file.path.clone()) else {
            return;
        };
        self.open_file(path, Subject::History, window, cx);
    }

    /// Opens all files of a commit, branch or tag.
    pub fn browse(&mut self, object: &Object, window: &mut Window, cx: &mut Context<Self>) {
        let (commit, name) = match object {
            Object::Commit(id) => (id.clone(), format::short_id(id).to_owned()),
            Object::Ref { info, .. } => (info.target.clone(), info.name.clone()),
            _ => return,
        };
        self.open_file(String::new(), Subject::Browser { commit, name }, window, cx);
    }

    fn navigate(&mut self, target: Navigate, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Navigate::Preview(list) => self.open_preview(list, window, cx),
            Navigate::Compare(from, to) => {
                self.open_file(String::new(), Subject::Compare(from, to), window, cx);
            }
            Navigate::Search(saved) => self.open_search(&saved, window, cx),
            Navigate::Reflog(name) => self.show_reflog(name, window, cx),
            Navigate::Lines(query) => {
                self.open_file(query.path.clone(), Subject::Lines(query), window, cx);
            }
        }
    }

    fn open_search(&mut self, saved: &SavedFilter, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::History, window, cx);
        if let Some(professional) = &self.professional {
            professional
                .history
                .update(cx, |history, cx| history.open_saved(saved, window, cx));
        }
    }

    /// Copies the search of the commit list on screen as a command for the terminal.
    pub fn copy_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let main = self.professional.as_ref().map(|views| views.history.clone());
        if let Some(history) = self.shown_history().or(main) {
            history.update(cx, |history, cx| history.copy_command(window, cx));
        }
    }

    pub fn show_reflog(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open_file(String::new(), Subject::Reflog(name), window, cx);
    }

    /// Opens a repository inside this one, such as a submodule, in a tab of its own.
    pub fn open_folder(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let target = Target::outside(Object::Project(self.state.read(cx).path().join(path)));
        perform(&registry::OPEN_PROJECT, Some(target), window, cx);
    }

    /// Opens the preview of what is selected, or closes it.
    pub fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            self.close_preview(window, cx);
            return;
        }
        match self.selected_for_preview(cx) {
            Some(list) => self.open_preview(list, window, cx),
            None => window.push_notification(t!("app.preview.nothing"), cx),
        }
    }

    /// Previews files chosen from a menu. Those of the list on screen can be walked through from there.
    pub fn preview_files(&mut self, files: &Files, window: &mut Window, cx: &mut Context<Self>) {
        let Some(first) = files.files.first() else {
            return;
        };
        let listed = match &files.source {
            FileSource::Commit(id) => self
                .shown_history()
                .and_then(|history| history.read(cx).preview_file(id, &first.path, cx))
                .or_else(|| {
                    self.selected_for_preview(cx)
                        .filter(|list| list.starts_at(&first.path))
                }),
            _ => self
                .selected_for_preview(cx)
                .filter(|list| list.starts_at(&first.path)),
        };
        let source = match &files.source {
            FileSource::Commit(id) | FileSource::Tree(id) => DiffSource::Commit { id: id.clone() },
            FileSource::Staged => DiffSource::Staged,
            FileSource::Unstaged | FileSource::Conflicts => DiffSource::Unstaged,
            FileSource::Worktree => DiffSource::Worktree,
        };
        let list = listed.unwrap_or_else(|| PreviewList::of_files(source, files.files.clone()));
        self.open_preview(list, window, cx);
    }

    pub fn step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.go(back, window, cx) {
            window.push_notification(t!("app.nav.no_place"), cx);
        }
    }

    pub fn filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::History || self.preview.is_some() || self.file.is_some() {
            self.show(Page::History, window, cx);
        }
        if let Some(professional) = &self.professional {
            HistoryView::edit_filter(&professional.history, window, cx);
        }
    }

    fn selected_for_preview(&self, cx: &App) -> Option<PreviewList> {
        if matches!(self.page, Page::Journal | Page::Rescue | Page::Hosting) && self.file.is_none() {
            return None;
        }
        if settings(cx).simple {
            let simple = self.simple.as_ref()?;
            return match self.page {
                Page::Changes => simple.changes.read(cx).preview(),
                _ => simple.timeline.read(cx).preview(cx),
            };
        }
        match (self.file.as_ref().map(|file| &file.view), self.page) {
            (Some(FilePage::History(history)), _) => history.read(cx).preview(cx),
            // The browser already shows the whole content
            (
                Some(FilePage::Blame(_) | FilePage::Browser(_) | FilePage::Lines(_) | FilePage::Reflog(_)),
                _,
            ) => None,
            (Some(FilePage::Compare(view)), _) => view.read(cx).preview(),
            (None, Page::Changes) => self.professional.as_ref()?.changes.read(cx).preview(),
            (None, _) => self.professional.as_ref()?.history.read(cx).preview(cx),
        }
    }

    fn open_preview(&mut self, list: PreviewList, window: &mut Window, cx: &mut Context<Self>) {
        self.show_repository(cx);
        let previous = match self.preview.take() {
            Some(open) => open.previous,
            None => window.focused(cx),
        };
        let view = cx.new(|cx| PreviewView::new(self.state.clone(), list, cx));
        let subscription =
            cx.subscribe_in(
                &view,
                window,
                |this, _, event: &PreviewEvent, window, cx| match event {
                    PreviewEvent::Close => this.close_preview(window, cx),
                },
            );
        view.update(cx, |view, cx| view.focus(window, cx));
        self.preview = Some(Overlay {
            view,
            previous,
            _subscription: subscription,
        });
        cx.notify();
    }

    fn close_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(overlay) = self.preview.take() else {
            return;
        };
        match overlay.previous {
            Some(previous) => previous.focus(window, cx),
            None => self.focus(window, cx),
        }
        cx.notify();
    }

    /// Closes the page of a file by returning to where it was opened.
    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_terminal(cx) {
            // The page below it is not what the user means
            return;
        }
        if self.full.is_some() {
            self.toggle_full_diff(window, cx);
        } else if self.file.is_some() {
            if !self.go(true, window, cx) {
                self.file = None;
                self.focus(window, cx);
                cx.notify();
            }
        } else if self.page == Page::Rescue {
            self.show(Page::Journal, window, cx);
        }
    }

    /// Finds within the page on show; it never leads to another one.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.search_terminal(window, cx) {
            return;
        }
        let simple = self.simple.as_ref().filter(|_| settings(cx).simple);
        let professional = self.professional.as_ref().filter(|_| !settings(cx).simple);
        if let Some(preview) = &self.preview {
            preview.view.update(cx, |preview, cx| preview.search(window, cx));
            return;
        }
        if let Some(full) = &self.full {
            full.update(cx, |diff, cx| diff.search(window, cx));
            return;
        }
        match (self.file.as_ref().map(|file| &file.view), self.page) {
            (Some(FilePage::Compare(view)), _) => view.update(cx, |view, cx| view.search(window, cx)),
            (Some(FilePage::Browser(view)), _) => view.update(cx, |view, cx| view.search(window, cx)),
            (Some(FilePage::History(history)), _) => {
                history.update(cx, |history, cx| history.search(window, cx));
            }
            (None, Page::Changes) => {
                if let Some(views) = simple {
                    views.changes.update(cx, |changes, cx| changes.search(window, cx));
                } else if let Some(views) = professional {
                    views.changes.update(cx, |changes, cx| changes.search(window, cx));
                }
            }
            (None, Page::History) => {
                if let Some(views) = simple {
                    views
                        .timeline
                        .update(cx, |timeline, cx| timeline.search(window, cx));
                } else if let Some(views) = professional {
                    views.history.update(cx, |history, cx| history.search(window, cx));
                }
            }
            (None, Page::Journal) => {
                if !self.journal.update(cx, |journal, cx| journal.search(window, cx)) {
                    nothing_to_find(window, cx);
                }
            }
            (None, Page::Hosting) => self.hosting.update(cx, |hosting, cx| hosting.search(window, cx)),
            (Some(FilePage::Blame(_) | FilePage::Lines(_) | FilePage::Reflog(_)), _)
            | (None, Page::Rescue) => {
                nothing_to_find(window, cx);
            }
        }
    }

    /// The diff on screen, whatever page it belongs to.
    pub fn shown_diff(&self, cx: &App) -> Option<Entity<DiffPane>> {
        if self.preview.is_some() || self.is_terminal(cx) {
            return None;
        }
        if let Some(full) = &self.full {
            return Some(full.clone());
        }
        let diff = if settings(cx).simple {
            let simple = self.simple.as_ref()?;
            match self.page {
                Page::Changes => simple.changes.read(cx).diff().clone(),
                Page::History => simple.timeline.read(cx).diff().clone(),
                _ => return None,
            }
        } else {
            match (self.file.as_ref().map(|file| &file.view), self.page) {
                (Some(FilePage::Compare(view)), _) => view.read(cx).diff().clone(),
                (Some(FilePage::Browser(view)), _) => view.read(cx).diff().clone(),
                (Some(FilePage::History(view)), _) => view.read(cx).diff().clone(),
                (None, Page::Changes) => self.professional.as_ref()?.changes.read(cx).diff().clone(),
                (None, Page::History) => self.professional.as_ref()?.history.read(cx).diff().clone(),
                _ => return None,
            }
        };
        diff.read(cx).is_open().then_some(diff)
    }

    /// Runs something on the diff on screen, or says that there is none.
    fn with_diff(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut DiffPane, &mut Window, &mut Context<DiffPane>),
    ) {
        match self.shown_diff(cx) {
            Some(diff) => diff.update(cx, |diff, cx| run(diff, window, cx)),
            None => windows::refuse(t!("diff.none_open"), window, cx),
        }
    }

    /// The conflict page of the mode in use, while it can be seen.
    fn conflict_view(&self, cx: &App) -> Option<Entity<ConflictView>> {
        let is_covered =
            self.is_terminal(cx) || self.preview.is_some() || self.full.is_some() || self.file.is_some();
        if is_covered || self.page != Page::Changes {
            return None;
        }
        Some(if settings(cx).simple {
            self.simple.as_ref()?.changes.read(cx).conflict().clone()
        } else {
            self.professional.as_ref()?.changes.read(cx).conflict().clone()
        })
    }

    fn with_conflict(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        run: impl FnOnce(&mut ConflictView, &mut Window, &mut Context<ConflictView>) -> bool,
    ) {
        let view = self.conflict_view(cx);
        let done = view.is_some_and(|view| view.update(cx, |view, cx| run(view, window, cx)));
        if !done {
            windows::refuse(t!("merging.no_conflict"), window, cx);
        }
    }

    pub fn decide_conflict(&mut self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        self.with_conflict(window, cx, |view, window, cx| {
            view.decide_current(choice, window, cx)
        });
    }

    pub fn open_merge_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_conflict(window, cx, |view, _, cx| view.open_window(cx));
    }

    pub fn step_change(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.with_diff(window, cx, |diff, _, cx| diff.step_change(forward, cx));
    }

    pub fn edit_shown_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_diff(window, cx, |diff, window, cx| match diff.may_edit() {
            Ok(()) => diff.start_editing(window, cx),
            Err(reason) => windows::refuse(reason, window, cx),
        });
    }

    pub fn save_shown_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.with_diff(window, cx, |diff, window, cx| {
            if !diff.save_edit(cx) {
                windows::refuse(t!("diff.edit.nothing_open"), window, cx);
            }
        });
    }

    /// Puts a diff that fills the window back into its page, and tells whether there was one. The diff has to know,
    /// as its button says what a click does.
    fn leave_full(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(full) = self.full.take() else {
            return false;
        };
        full.update(cx, |diff, cx| diff.set_full(false, cx));
        cx.notify();
        true
    }

    /// Lets the diff on screen fill the window, or puts it back into its page.
    pub fn toggle_full_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.leave_full(cx) {
            // Only the place of the diff changed
        } else if let Some(diff) = self.shown_diff(cx) {
            diff.update(cx, |diff, cx| diff.set_full(true, cx));
            self.full = Some(diff.clone());
            diff.update(cx, |diff, cx| diff.focus(window, cx));
        } else {
            windows::refuse(t!("diff.none_open"), window, cx);
        }
        cx.notify();
    }

    /// Commits from the changes page. Elsewhere it only leads there: a draft from earlier is not on screen,
    /// so nobody could have agreed to it.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_with(CommitBox::commit, window, cx);
    }

    pub fn commit_and_push(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.commit_with(CommitBox::commit_and_push, window, cx);
    }

    fn commit_with(
        &mut self,
        commit: fn(&mut CommitBox, &mut Window, &mut Context<CommitBox>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let covered = self.preview.is_some() || self.full.is_some() || self.is_terminal(cx);
        let elsewhere = self.page != Page::Changes || self.file.is_some() || covered;
        if elsewhere {
            self.show(Page::Changes, window, cx);
        }
        if let Some(commit_box) = self.commit_box(cx) {
            commit_box.update(cx, |commit_box, cx| {
                if elsewhere {
                    commit_box.focus(window, cx);
                } else if !commit_box.is_composing(window, cx) {
                    commit(commit_box, window, cx);
                }
            });
        }
    }

    /// The commit box of the current mode, once its page was opened.
    pub fn commit_box(&self, cx: &App) -> Option<Entity<CommitBox>> {
        if settings(cx).simple {
            self.simple
                .as_ref()
                .map(|simple| simple.changes.read(cx).commit_box.clone())
        } else {
            self.professional
                .as_ref()
                .map(|views| views.changes.read(cx).commit_box.clone())
        }
    }

    #[cfg(test)]
    pub fn show_operations_of(&self, actor: gitxium_core::model::Actor, cx: &mut App) {
        self.journal
            .update(cx, |journal, cx| journal.show_only(actor, cx));
    }

    #[cfg(test)]
    pub fn compared_ends(&self, cx: &App) -> Option<(CompareEnd, CompareEnd)> {
        match self.file.as_ref().map(|file| &file.view) {
            Some(FilePage::Compare(view)) => Some(view.read(cx).ends()),
            _ => None,
        }
    }

    #[cfg(test)]
    pub fn compared_lines(&self, cx: &App) -> Vec<String> {
        match self.file.as_ref().map(|file| &file.view) {
            Some(FilePage::Compare(view)) => view.read(cx).changed_lines(cx),
            _ => Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn commit_message(&self, cx: &App) -> String {
        self.commit_box(cx)
            .map(|commit_box| commit_box.read(cx).message(cx))
            .unwrap_or_default()
    }

    /// Texts copied into input fields must follow a language or mode change.
    pub fn relabel(&self, window: &mut Window, cx: &mut Context<Self>) {
        let boxes: Vec<_> = self.commit_boxes(cx).cloned().collect();
        if let Some(professional) = &self.professional {
            professional
                .history
                .update(cx, |history, cx| history.relabel(window, cx));
        }
        for commit_box in boxes {
            commit_box.update(cx, |commit_box, cx| commit_box.relabel(window, cx));
        }
    }

    /// The object a command acts on when it is not started from a menu. `None` when nothing is selected.
    pub fn selection(&self, kind: Kind, _: &Window, cx: &App) -> Option<Object> {
        // What the terminal covers is still selected, but nobody sees that a key would act on it
        if self.is_terminal(cx) {
            return None;
        }
        if kind == Kind::Refs && !settings(cx).simple {
            if settings(cx).sidebar_hidden {
                return None;
            }
            return self.professional.as_ref()?.sidebar.read(cx).selection(cx);
        }
        let object = if settings(cx).simple {
            let simple = self.simple.as_ref()?;
            match self.page {
                Page::Changes => simple.changes.read(cx).selection(),
                Page::History => simple.timeline.read(cx).selection(),
                _ => None,
            }
        } else if let Some(history) = self.shown_history() {
            history.read(cx).selection(kind, cx)
        } else {
            match self.file.as_ref().map(|file| &file.view) {
                Some(FilePage::Browser(view)) => view.read(cx).selection(),
                Some(FilePage::Lines(view)) => view.read(cx).selection(),
                Some(FilePage::Reflog(view)) => view.read(cx).selection(),
                None if self.page == Page::Changes => {
                    self.professional.as_ref()?.changes.read(cx).selection()
                }
                _ => None,
            }
        };
        object.filter(|object| object.kind() == kind)
    }

    /// "Back" is the only command of the workspace that depends on the focus. All others are in the registry.
    pub fn attach<E: gpui_kit::InteractiveElement>(this: &Entity<Self>, element: E) -> E {
        let workspace = this.clone();
        element.on_action(move |_: &Dismiss, window, cx| {
            workspace.update(cx, |this, cx| this.dismiss(window, cx));
        })
    }

    fn render_file_page(&self, path: &str, page: &FilePage, cx: &mut Context<Self>) -> AnyElement {
        let (title, body) = match page {
            FilePage::Blame(view) => (
                match view.read(cx).revision() {
                    Some(id) => t!(
                        "app.blame.at",
                        name = format::split_path(path).1,
                        id = format::short_id(id)
                    ),
                    None => t!("app.blame.title", name = format::split_path(path).1),
                },
                view.clone().into_any_element(),
            ),
            FilePage::Compare(view) => (t!("app.compare.page_title"), view.clone().into_any_element()),
            FilePage::Browser(view) => (view.read(cx).title(), view.clone().into_any_element()),
            FilePage::Lines(view) => (view.read(cx).title(), view.clone().into_any_element()),
            FilePage::Reflog(view) => (view.read(cx).title(), view.clone().into_any_element()),
            FilePage::History(view) => (
                t!("app.file.history_of", name = format::split_path(path).1),
                view.clone().into_any_element(),
            ),
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .px_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("close-file-page")
                            .small()
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label(t!("app.common.back"))
                            .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
                    )
                    .child(
                        div()
                            .id("file-page-title")
                            .test_support()
                            .aria_label(title.clone())
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(title),
                    ),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_simple(&self, simple: &Simple) -> AnyElement {
        match self.page {
            Page::Changes => simple.changes.clone().into_any_element(),
            Page::History => simple.timeline.clone().into_any_element(),
            Page::Journal => self.journal.clone().into_any_element(),
            Page::Rescue => self.rescue.clone().into_any_element(),
            Page::Hosting => self.hosting.clone().into_any_element(),
        }
    }

    fn render_professional(
        &self,
        views: &Professional,
        opacity: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let main = match (&self.file, self.page) {
            (Some(file), _) => self.render_file_page(&file.spec.path, &file.view, cx),
            (None, Page::Changes) => views.changes.clone().into_any_element(),
            (None, Page::History) => views.history.clone().into_any_element(),
            (None, Page::Journal) => self.journal.clone().into_any_element(),
            (None, Page::Rescue) => self.rescue.clone().into_any_element(),
            (None, Page::Hosting) => self.hosting.clone().into_any_element(),
        };
        let repo = self.state.clone();
        let sidebar_width = repo.read(cx).widths.sidebar.unwrap_or(settings(cx).sidebar_width);
        let is_hidden = settings(cx).sidebar_hidden;
        let shown = self.sidebar_shown.sample(
            if is_hidden { 0. } else { 1. },
            Transition::new(motion::PANEL),
            window,
            cx,
        );
        let shown = shown.value.clamp(0., 1.);
        if shown < 1. {
            // It keeps its width and slides out of sight, instead of being laid out anew for every width in between
            let width = sidebar_width.clamp(170., 420.);
            // From the first frame on, or it could not take the keyboard
            let sidebar = (shown > 0. || !is_hidden).then(|| {
                div()
                    .relative()
                    .flex_none()
                    .h_full()
                    .w(px(width * shown))
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .right_0()
                            .h_full()
                            .w(px(width))
                            .child(views.sidebar.clone()),
                    )
            });
            return h_flex()
                .size_full()
                .items_stretch()
                .children(sidebar)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .pl(rems(0.5 * (1. - shown)))
                        .pr_2()
                        .child(surface::sheet(cx).child(faded(main, opacity))),
                )
                .into_any_element();
        }
        h_resizable("workspace-split")
            .with_handle_appearance(surface::seam())
            .on_resize(move |state, _, cx| {
                if let Some(width) = state.read(cx).sizes().first().copied() {
                    let width = f32::from(width);
                    repo.update(cx, |repo, cx| {
                        repo.set_widths(
                            cx,
                            |widths| widths.sidebar = Some(width),
                            |settings| settings.sidebar_width = width,
                        );
                    });
                }
            })
            .child(
                resizable_panel()
                    .size(px(sidebar_width))
                    .size_range(px(170.)..px(420.))
                    .child(views.sidebar.clone()),
            )
            .child(
                resizable_panel().size_range(px(500.)..px(10_000.)).child(
                    div()
                        .size_full()
                        .pr_2()
                        .child(surface::sheet(cx).child(faded(main, opacity))),
                ),
            )
            .into_any_element()
    }

    fn render_steps(&self, cx: &mut Context<Self>) -> AnyElement {
        let step = |id: &'static str, icon: IconName, label: String, back: bool| {
            common::icon_button(id, icon, label)
                .disabled(!self.can_go(back))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.go(back, window, cx);
                }))
        };
        let is_hidden = settings(cx).sidebar_hidden;
        let sidebar = (is_hidden && !self.has_sidebar_button(cx)).then(sidebar_button);
        h_flex()
            .flex_none()
            .children(sidebar)
            .child(step("go-back", IconName::ArrowLeft, t!("app.nav.back"), true))
            .child(step(
                "go-forward",
                IconName::ArrowRight,
                t!("app.nav.forward"),
                false,
            ))
            .into_any_element()
    }

    fn render_simple_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let pages = [Page::Changes, Page::History, Page::Journal, Page::Hosting];
        let shown = match self.page {
            Page::Rescue => Page::Journal,
            page => page,
        };
        TabBar::new("simple-pages")
            .segmented()
            .min_w_0()
            .small()
            .selected_index(pages.iter().position(|page| *page == shown).unwrap_or(0))
            .child(Tab::new().label(t!("app.simple.changes")))
            .child(Tab::new().label(t!("app.simple.timeline")))
            .child(Tab::new().label(t!("app.nav.journal")))
            .child(Tab::new().label(t!("hosting.title")))
            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                if let Some(page) = pages.get(*ix) {
                    this.show(*page, window, cx);
                }
            }))
            .into_any_element()
    }
}

/// Folds the sidebar away and brings it back.
pub fn sidebar_button() -> Button {
    let command = &registry::TOGGLE_SIDEBAR;
    common::icon_button(
        "toggle-sidebar",
        IconName::PanelLeft,
        t!("history_bar.sidebar.toggle"),
    )
    .tooltip_with_action(t!("history_bar.sidebar.toggle"), &*command.action(), None)
    .on_click(move |_, window, cx| perform(command, None, window, cx))
}

/// A page that has just taken the place of another one.
fn faded(page: AnyElement, opacity: f32) -> impl IntoElement {
    div().size_full().opacity(opacity).child(page)
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A file that left the list takes its page along
        if let Some(full) = self.full.take_if(|full| !full.read(cx).is_open()) {
            cx.defer(move |cx| full.update(cx, |diff, cx| diff.set_full(false, cx)));
        }
        if let Some(terminal) = self.full_terminal(cx).cloned() {
            return self.render_full_terminal(terminal, cx);
        }
        let simple = settings(cx).simple;
        let nav = simple.then(|| self.render_simple_nav(cx));
        let steps = (!simple).then(|| self.render_steps(cx));
        let shown = (
            simple,
            self.page,
            self.file.as_ref().map(|file| Rc::as_ptr(&file.spec)),
        );
        let opacity = self.swap.sample(shown, window, cx);
        let body = match (&self.simple, &self.professional) {
            (Some(views), _) if simple => div()
                .size_full()
                .px_2()
                .child(surface::sheet(cx).child(faded(self.render_simple(views), opacity)))
                .into_any_element(),
            (_, Some(views)) if !simple => self.render_professional(views, opacity, window, cx),
            _ => div().into_any_element(),
        };
        if let Some(full) = &self.full {
            return v_flex()
                .id("full-diff")
                .test_support()
                .size_full()
                .relative()
                .child(
                    div()
                        .size_full()
                        .px_2()
                        .pb_2()
                        .child(surface::sheet(cx).child(full.clone())),
                )
                .children(self.preview.as_ref().map(|preview| preview.view.clone()))
                .into_any_element();
        }
        let comparing = self
            .file
            .as_ref()
            .is_some_and(|file| matches!(file.view, FilePage::Compare(_)));
        let compare_bar = (!simple && !comparing).then(|| compare::base_bar(&self.state, cx));
        v_flex()
            .id("workspace")
            .test_support()
            .size_full()
            .relative()
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Back),
                |_, window, cx| perform(&registry::GO_BACK, None, window, cx),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                |_, window, cx| perform(&registry::GO_FORWARD, None, window, cx),
            )
            .child(toolbar::toolbar(&self.state, steps, nav, window, cx))
            .children(toolbar::ongoing_banner(&self.state, cx))
            .children(sequence::panel(&self.state, cx))
            .children(flow_banner::panel(&self.state, cx))
            .children(sync_status::banner(&self.state, cx))
            .children(waiting::banner(&self.state, cx))
            .children(compare_bar.flatten())
            .child(self.render_with_terminal(body, cx))
            .child(toolbar::status_bar(&self.state, cx))
            .children(self.preview.as_ref().map(|preview| preview.view.clone()))
            .into_any_element()
    }
}
