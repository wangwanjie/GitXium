//! One open repository: chooses the views for the current mode and carries out repository commands.

use std::path::PathBuf;

use gitxium_core::{Repository, remote::PullMode};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        resizable::{h_resizable, resizable_panel},
        tab::{Tab, TabBar},
        v_flex,
    },
    div, px,
};

use super::{
    blame::{BlameEvent, BlameView},
    changes::{ChangesEvent, ChangesView},
    history::HistoryView,
    journal::JournalView,
    rescue::{RescueEvent, RescueView, Section},
    sidebar::{Page, Sidebar, SidebarEvent},
    simple::{SimpleChanges, TimelineView},
    sync_status, toolbar,
};
use crate::{
    actions::*,
    commands, format,
    icons::IconName,
    settings::{AppSettings, settings, update_settings},
    state::RepoState,
};

pub enum WorkspaceEvent {
    OpenPath(PathBuf),
}

struct Professional {
    sidebar: Entity<Sidebar>,
    changes: Entity<ChangesView>,
    history: Entity<HistoryView>,
    _subscriptions: Vec<Subscription>,
}

struct Simple {
    changes: Entity<SimpleChanges>,
    timeline: Entity<TimelineView>,
}

/// A page about one file, shown over the current page until it is closed.
enum FilePage {
    Blame(Entity<BlameView>),
    History(Entity<HistoryView>),
}

pub struct Workspace {
    pub state: Entity<RepoState>,
    pub page: Page,
    // Each mode's views are created on first use: most people only ever use one of them
    professional: Option<Professional>,
    simple: Option<Simple>,
    journal: Entity<JournalView>,
    rescue: Entity<RescueView>,
    file_page: Option<(String, FilePage)>,
    _file_subscriptions: Vec<Subscription>,
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

impl Workspace {
    pub fn new(repo: Repository, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|cx| RepoState::new(repo, cx));
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        cx.observe_global_in::<AppSettings>(window, |this, window, cx| {
            this.ensure_mode(window, cx);
            cx.notify();
        })
        .detach();
        let journal = cx.new(|cx| JournalView::new(state.clone(), cx));
        let rescue = cx.new(|cx| RescueView::new(state.clone(), cx));
        cx.subscribe_in(
            &rescue,
            window,
            |this, _, event: &RescueEvent, window, cx| match event {
                RescueEvent::OpenPath(path) => cx.emit(WorkspaceEvent::OpenPath(path.clone())),
                RescueEvent::Reveal(id) => this.reveal(id, window, cx),
            },
        )
        .detach();
        let mut this = Self {
            state,
            page: Page::Changes,
            professional: None,
            simple: None,
            journal,
            rescue,
            file_page: None,
            _file_subscriptions: Vec::new(),
        };
        this.ensure_mode(window, cx);
        this
    }

    fn ensure_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if settings(cx).simple {
            if self.simple.is_none() {
                self.simple = Some(Simple {
                    changes: cx.new(|cx| SimpleChanges::new(self.state.clone(), window, cx)),
                    timeline: cx.new(|cx| TimelineView::new(self.state.clone(), cx)),
                });
            }
        } else if self.professional.is_none() {
            let sidebar = cx.new(|cx| Sidebar::new(self.state.clone(), cx));
            sidebar.update(cx, |sidebar, cx| sidebar.set_page(self.page, cx));
            let changes = cx.new(|cx| ChangesView::new(self.state.clone(), window, cx));
            let history = cx.new(|cx| HistoryView::new(self.state.clone(), None, window, cx));
            let subscriptions = vec![
                cx.subscribe_in(
                    &sidebar,
                    window,
                    |this, _, event: &SidebarEvent, window, cx| match event {
                        SidebarEvent::Open(page) => this.show(*page, window, cx),
                        SidebarEvent::Reveal(id) => this.reveal(id, window, cx),
                        SidebarEvent::OpenPath(path) => cx.emit(WorkspaceEvent::OpenPath(path.clone())),
                    },
                ),
                cx.subscribe_in(
                    &changes,
                    window,
                    |this, _, event: &ChangesEvent, window, cx| match event {
                        ChangesEvent::Blame(path) => this.show_blame(path.clone(), window, cx),
                        ChangesEvent::FileHistory(path) => this.show_file_history(path.clone(), window, cx),
                    },
                ),
                self.follow_diff(&history, window, cx),
            ];
            self.professional = Some(Professional {
                sidebar,
                changes,
                history,
                _subscriptions: subscriptions,
            });
        }
    }

    fn follow_diff(
        &self,
        history: &Entity<HistoryView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        use super::diff_pane::DiffPaneEvent;
        let diff = history.read(cx).diff().clone();
        cx.subscribe_in(
            &diff,
            window,
            |this, _, event: &DiffPaneEvent, window, cx| match event {
                DiffPaneEvent::Blame(path) => this.show_blame(path.clone(), window, cx),
                DiffPaneEvent::FileHistory(path) => this.show_file_history(path.clone(), window, cx),
            },
        )
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.close_file_page();
        self.rescue
            .update(cx, |rescue, cx| rescue.set_active(page == Page::Rescue, cx));
        if let Some(professional) = &self.professional {
            professional
                .sidebar
                .update(cx, |sidebar, cx| sidebar.set_page(page, cx));
        }
        self.focus(window, cx);
        cx.notify();
    }

    fn show_rescue(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.rescue
            .update(cx, |rescue, cx| rescue.set_section(section, cx));
        self.show(Page::Rescue, window, cx);
    }

    /// Gives the current page the keyboard.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.page == Page::Journal {
            self.journal.update(cx, |journal, cx| journal.focus(window, cx));
        } else if self.page == Page::Rescue {
            self.rescue.update(cx, |rescue, cx| rescue.focus(window, cx));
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

    fn reveal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::History, window, cx);
        if let Some(professional) = &self.professional {
            professional
                .history
                .update(cx, |history, cx| history.reveal(id, cx));
        }
    }

    /// Opens the journal at one entry.
    pub fn reveal_entry(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::Journal, window, cx);
        self.journal.update(cx, |journal, cx| journal.reveal(id, cx));
    }

    fn show_blame(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let blame = cx.new(|cx| BlameView::new(self.state.clone(), path.clone(), cx));
        self._file_subscriptions = vec![cx.subscribe_in(
            &blame,
            window,
            |this, _, event: &BlameEvent, window, cx| match event {
                BlameEvent::SelectCommit(id) => this.reveal(id, window, cx),
            },
        )];
        blame.update(cx, |blame, cx| blame.focus(window, cx));
        self.file_page = Some((path, FilePage::Blame(blame)));
        cx.notify();
    }

    fn show_file_history(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let history = cx.new(|cx| HistoryView::new(self.state.clone(), Some(path.clone()), window, cx));
        self._file_subscriptions = vec![self.follow_diff(&history, window, cx)];
        history.update(cx, |history, cx| history.focus(window, cx));
        self.file_page = Some((path, FilePage::History(history)));
        cx.notify();
    }

    fn close_file_page(&mut self) -> bool {
        self._file_subscriptions.clear();
        self.file_page.take().is_some()
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_file_page() {
            self.focus(window, cx);
            cx.notify();
        } else if self.page == Page::Rescue {
            self.show(Page::Journal, window, cx);
        }
    }

    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Simple mode has no search field; the palette covers what can be looked up there
        if settings(cx).simple {
            return;
        }
        if self.page != Page::History {
            self.show(Page::History, window, cx);
        }
        if let Some(professional) = &self.professional {
            professional.history.update(cx, |history, cx| {
                history.close_diff(cx);
                history.focus_search(window, cx);
            });
        }
    }

    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.page != Page::Changes || self.file_page.is_some() {
            self.show(Page::Changes, window, cx);
        }
        let commit_box = self.commit_box(cx);
        if let Some(commit_box) = commit_box {
            commit_box.update(cx, |commit_box, cx| commit_box.commit(window, cx));
        }
    }

    /// Texts copied into input fields must follow a language or mode change.
    /// The commit box of the current mode, once its page was opened.
    fn commit_box(&self, cx: &App) -> Option<Entity<crate::views::commit_box::CommitBox>> {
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
    pub fn commit_message(&self, cx: &App) -> String {
        self.commit_box(cx)
            .map(|commit_box| commit_box.read(cx).message(cx))
            .unwrap_or_default()
    }

    pub fn relabel(&self, window: &mut Window, cx: &mut Context<Self>) {
        let mut boxes = Vec::new();
        if let Some(simple) = &self.simple {
            boxes.push(simple.changes.read(cx).commit_box.clone());
        }
        if let Some(professional) = &self.professional {
            boxes.push(professional.changes.read(cx).commit_box.clone());
            professional
                .history
                .update(cx, |history, cx| history.relabel(window, cx));
        }
        for commit_box in boxes {
            commit_box.update(cx, |commit_box, cx| commit_box.relabel(window, cx));
        }
    }

    /// Repository commands. Attached by the shell, so they work wherever the focus is.
    pub fn attach<E: gpui_kit::InteractiveElement>(this: &Entity<Self>, element: E) -> E {
        let state = |this: &Entity<Self>, cx: &App| this.read(cx).state.clone();
        macro_rules! on {
            ($element:expr, $action:ty, |$state:ident, $window:ident, $cx:ident| $body:expr) => {{
                let workspace = this.clone();
                $element.on_action(move |_: &$action, $window, $cx| {
                    let $state = &state(&workspace, $cx);
                    $body;
                })
            }};
        }
        let element = on!(element, Sync, |repo, window, cx| commands::sync(repo, window, cx));
        let element = on!(element, Fetch, |repo, window, cx| commands::fetch(
            repo, None, window, cx
        ));
        let element = on!(element, Pull, |repo, _window, cx| commands::pull(
            repo,
            PullMode::Merge,
            cx
        ));
        let element = on!(element, Push, |repo, window, cx| commands::push(repo, window, cx));
        let element = on!(element, StashChanges, |repo, window, cx| commands::stash(
            repo, window, cx
        ));
        let element = on!(element, CreateBranch, |repo, window, cx| commands::create_branch(
            repo, None, window, cx
        ));
        let element = on!(element, CreateTag, |repo, window, cx| commands::create_tag(
            repo, None, window, cx
        ));
        let element = on!(element, CreateCheckpoint, |repo, window, cx| {
            commands::create_checkpoint(repo, window, cx)
        });
        let element = on!(element, AddRemote, |repo, window, cx| commands::add_remote(
            repo, false, window, cx
        ));
        let element = on!(element, AddWorktree, |repo, window, cx| commands::add_worktree(
            repo, window, cx
        ));
        let element = on!(element, UndoOperation, |repo, window, cx| commands::undo(
            repo, window, cx
        ));
        let element = on!(element, RedoOperation, |repo, _window, cx| commands::redo(
            repo, cx
        ));
        let element = on!(element, Refresh, |repo, _window, cx| repo
            .update(cx, |repo, cx| repo.refresh_everything(cx)));
        macro_rules! view {
            ($element:expr, $action:ty, |$view:ident, $window:ident, $cx:ident| $body:expr) => {{
                let workspace = this.clone();
                $element.on_action(move |_: &$action, $window, cx| {
                    workspace.update(cx, |$view, $cx| $body);
                })
            }};
        }
        let element = view!(element, ShowChanges, |this, window, cx| this.show(
            Page::Changes,
            window,
            cx
        ));
        let element = view!(element, ShowHistory, |this, window, cx| this.show(
            Page::History,
            window,
            cx
        ));
        let element = view!(element, ShowJournal, |this, window, cx| this.show(
            Page::Journal,
            window,
            cx
        ));
        let element = view!(element, ShowRescue, |this, window, cx| this.show_rescue(
            Section::Commits,
            window,
            cx
        ));
        let element = view!(element, ShowBisect, |this, window, cx| this.show_rescue(
            Section::Bisect,
            window,
            cx
        ));
        let element = view!(element, ShowWorktrees, |this, window, cx| this.show_rescue(
            Section::Worktrees,
            window,
            cx
        ));
        let element = view!(element, ShowStorage, |this, window, cx| this.show_rescue(
            Section::Storage,
            window,
            cx
        ));
        let element = view!(element, Search, |this, window, cx| this.search(window, cx));
        let element = view!(element, Commit, |this, window, cx| this.commit(window, cx));
        view!(element, Dismiss, |this, window, cx| this.dismiss(window, cx))
    }

    fn render_file_page(&self, path: &str, page: &FilePage, cx: &mut Context<Self>) -> AnyElement {
        let (title, body) = match page {
            FilePage::Blame(view) => (
                t!("app.blame.title", name = format::split_path(path).1),
                view.clone().into_any_element(),
            ),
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
                    .child(div().min_w_0().truncate().text_sm().child(title)),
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
        }
    }

    fn render_professional(&self, views: &Professional, cx: &mut Context<Self>) -> AnyElement {
        let main = match (&self.file_page, self.page) {
            (Some((path, page)), _) => self.render_file_page(path, page, cx),
            (None, Page::Changes) => views.changes.clone().into_any_element(),
            (None, Page::History) => views.history.clone().into_any_element(),
            (None, Page::Journal) => self.journal.clone().into_any_element(),
            (None, Page::Rescue) => self.rescue.clone().into_any_element(),
        };
        h_resizable("workspace-split")
            .on_resize(|state, _, cx| {
                if let Some(width) = state.read(cx).sizes().first().copied() {
                    update_settings(cx, |settings| settings.sidebar_width = width.into());
                }
            })
            .child(
                resizable_panel()
                    .size(px(settings(cx).sidebar_width))
                    .size_range(px(170.)..px(420.))
                    .child(views.sidebar.clone()),
            )
            .child(resizable_panel().size_range(px(500.)..px(10_000.)).child(main))
            .into_any_element()
    }

    fn render_simple_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let pages = [Page::Changes, Page::History, Page::Journal];
        let shown = match self.page {
            Page::Rescue => Page::Journal,
            page => page,
        };
        TabBar::new("simple-pages")
            .segmented()
            .small()
            .selected_index(pages.iter().position(|page| *page == shown).unwrap_or(0))
            .child(Tab::new().label(t!("app.simple.changes")))
            .child(Tab::new().label(t!("app.simple.timeline")))
            .child(Tab::new().label(t!("app.nav.journal")))
            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                if let Some(page) = pages.get(*ix) {
                    this.show(*page, window, cx);
                }
            }))
            .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let simple = settings(cx).simple;
        let nav = simple.then(|| self.render_simple_nav(cx));
        let body = match (&self.simple, &self.professional) {
            (Some(views), _) if simple => self.render_simple(views),
            (_, Some(views)) if !simple => self.render_professional(views, cx),
            _ => div().into_any_element(),
        };
        v_flex()
            .id("workspace")
            .test_support()
            .size_full()
            .child(toolbar::toolbar(&self.state, nav, cx))
            .children(toolbar::ongoing_banner(&self.state, cx))
            .children(sync_status::banner(&self.state, cx))
            .child(div().flex_1().min_h_0().child(body))
            .child(toolbar::status_bar(&self.state, cx))
    }
}
