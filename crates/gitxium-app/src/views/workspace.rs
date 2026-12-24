//! One open repository: chooses the views for the current mode and carries out repository commands.

mod places;

use std::{path::PathBuf, rc::Rc};

use gitxium_core::{Repository, remote::PullMode};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, MouseButton, NavigationDirection, ParentElement as _, Render,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        resizable::{h_resizable, resizable_panel},
        tab::{Tab, TabBar},
        v_flex,
    },
    div, px,
};

use places::Places;

use super::{
    blame::{BlameEvent, BlameView},
    changes::{ChangesEvent, ChangesView},
    common,
    compare::{self, CompareEvent, CompareView},
    history::{HistoryEvent, HistoryView},
    journal::JournalView,
    preview::{PreviewEvent, PreviewList, QuickPreview as PreviewView},
    sidebar::{Page, Sidebar, SidebarEvent},
    simple::{SimpleChanges, TimelineView},
    toolbar,
};
use crate::{
    actions::*,
    commands::{self, CompareEnd, Navigate},
    format,
    icons::IconName,
    settings::{AppSettings, settings, update_settings},
    state::{RepoEvent, RepoState},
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
#[derive(Clone)]
struct OpenFile {
    path: String,
    view: FilePage,
    _subscriptions: Rc<Vec<Subscription>>,
}

#[derive(Clone)]
enum FilePage {
    Blame(Entity<BlameView>),
    History(Entity<HistoryView>),
    Compare(Entity<CompareView>),
}

impl FilePage {
    fn id(&self) -> EntityId {
        match self {
            Self::Blame(view) => view.entity_id(),
            Self::History(view) => view.entity_id(),
            Self::Compare(view) => view.entity_id(),
        }
    }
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
    file: Option<OpenFile>,
    places: Places,
    preview: Option<Overlay>,
    /// The mode on screen; the preview belongs to a list of that mode.
    simple_shown: bool,
}

impl EventEmitter<WorkspaceEvent> for Workspace {}

impl Workspace {
    pub fn new(repo: Repository, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = cx.new(|cx| RepoState::new(repo, cx));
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
                this.forget_places();
            }
            this.ensure_mode(window, cx);
            cx.notify();
        })
        .detach();
        let journal = cx.new(|cx| JournalView::new(state.clone(), cx));
        let mut this = Self {
            state,
            page: Page::Changes,
            professional: None,
            simple: None,
            journal,
            file: None,
            places: Places::default(),
            preview: None,
            simple_shown: settings(cx).simple,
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
                self.follow_steps(&history, cx),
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

    fn follow_steps(&self, history: &Entity<HistoryView>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(history, |this, view, event: &HistoryEvent, cx| match event {
            HistoryEvent::Moved(place) => this.left(view, place.clone(), cx),
        })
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
        self.page = page;
        self.file = None;
        self.preview = None;
        if let Some(professional) = &self.professional {
            professional
                .sidebar
                .update(cx, |sidebar, cx| sidebar.set_page(page, cx));
        }
    }

    /// Gives the current page the keyboard.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if let Some(preview) = &self.preview {
            preview.view.update(cx, |preview, cx| preview.focus(window, cx));
        } else if let (Some(file), false) = (&self.file, settings(cx).simple) {
            match &file.view {
                FilePage::Blame(view) => view.update(cx, |view, cx| view.focus(window, cx)),
                FilePage::History(view) => view.update(cx, |view, cx| view.focus(window, cx)),
                FilePage::Compare(view) => view.update(cx, |view, cx| view.focus(window, cx)),
            }
        } else if self.page == Page::Journal {
            self.journal.update(cx, |journal, cx| journal.focus(window, cx));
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
        self.leave(cx);
        self.set_page(Page::History, cx);
        self.focus(window, cx);
        if let Some(professional) = &self.professional {
            professional
                .history
                .update(cx, |history, cx| history.reveal(id, window, cx));
        }
    }

    fn open_file(
        &mut self,
        path: String,
        view: FilePage,
        subscriptions: Vec<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave(cx);
        self.preview = None;
        self.file = Some(OpenFile {
            path,
            view,
            _subscriptions: Rc::new(subscriptions),
        });
        self.focus(window, cx);
        cx.notify();
    }

    fn show_blame(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.show_blame_at(path, None, window, cx);
    }

    /// `at` is a commit and the line to start at; without it, the file on disk is shown.
    fn show_blame_at(
        &mut self,
        path: String,
        at: Option<(String, u32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let blame = cx.new(|cx| BlameView::new(self.state.clone(), path.clone(), at, cx));
        let subscription =
            cx.subscribe_in(
                &blame,
                window,
                |this, _, event: &BlameEvent, window, cx| match event {
                    BlameEvent::SelectCommit(id) => this.reveal(id, window, cx),
                    BlameEvent::Before { commit, path, line } => {
                        this.show_blame_at(path.clone(), Some((commit.clone(), *line)), window, cx);
                    }
                },
            );
        self.open_file(path, FilePage::Blame(blame), vec![subscription], window, cx);
    }

    fn show_file_history(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let history = cx.new(|cx| HistoryView::new(self.state.clone(), Some(path.clone()), window, cx));
        let subscriptions = vec![
            self.follow_diff(&history, window, cx),
            self.follow_steps(&history, cx),
        ];
        self.open_file(path, FilePage::History(history), subscriptions, window, cx);
    }

    fn navigate(&mut self, target: Navigate, window: &mut Window, cx: &mut Context<Self>) {
        match target {
            Navigate::Preview(list) => self.open_preview(list, window, cx),
            Navigate::Compare(from, to) => self.show_comparison(from, to, window, cx),
        }
    }

    fn show_comparison(
        &mut self,
        from: CompareEnd,
        to: CompareEnd,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| CompareView::new(self.state.clone(), from, to, window, cx));
        let subscription =
            cx.subscribe_in(
                &view,
                window,
                |this, _, event: &CompareEvent, window, cx| match event {
                    CompareEvent::Close => this.dismiss(window, cx),
                },
            );
        self.open_file(
            String::new(),
            FilePage::Compare(view),
            vec![subscription],
            window,
            cx,
        );
    }

    /// Opens the preview of what is selected, or closes it.
    fn toggle_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.preview.is_some() {
            self.close_preview(window, cx);
            return;
        }
        match self.selected_for_preview(cx) {
            Some(list) => self.open_preview(list, window, cx),
            None => window.push_notification(t!("app.preview.nothing"), cx),
        }
    }

    fn selected_for_preview(&self, cx: &App) -> Option<PreviewList> {
        if self.page == Page::Journal && self.file.is_none() {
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
            (Some(FilePage::Blame(_)), _) => None,
            (Some(FilePage::Compare(view)), _) => view.read(cx).preview(),
            (None, Page::Changes) => self.professional.as_ref()?.changes.read(cx).preview(),
            (None, _) => self.professional.as_ref()?.history.read(cx).preview(cx),
        }
    }

    fn open_preview(&mut self, list: PreviewList, window: &mut Window, cx: &mut Context<Self>) {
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
        if self.file.is_some() && !self.go(true, window, cx) {
            self.file = None;
            self.focus(window, cx);
            cx.notify();
        }
    }

    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Simple mode has no search field; the palette covers what can be looked up there
        if settings(cx).simple {
            return;
        }
        if self.page != Page::History || self.preview.is_some() {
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
        // Nobody should commit while looking at something else
        self.close_preview(window, cx);
        if self.page != Page::Changes || self.file.is_some() {
            self.show(Page::Changes, window, cx);
        }
        let commit_box = if settings(cx).simple {
            self.simple
                .as_ref()
                .map(|simple| simple.changes.read(cx).commit_box.clone())
        } else {
            self.professional
                .as_ref()
                .map(|views| views.changes.read(cx).commit_box.clone())
        };
        if let Some(commit_box) = commit_box {
            commit_box.update(cx, |commit_box, cx| commit_box.commit(window, cx));
        }
    }

    /// Texts copied into input fields must follow a language or mode change.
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
        let element = on!(element, UndoOperation, |repo, _window, cx| commands::undo(
            repo, cx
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
        let element = view!(element, QuickPreview, |this, window, cx| this
            .toggle_preview(window, cx));
        let element = view!(element, NavigateBack, |this, window, cx| {
            this.go(true, window, cx);
        });
        let element = view!(element, NavigateForward, |this, window, cx| {
            this.go(false, window, cx);
        });
        let element = view!(element, Search, |this, window, cx| this.search(window, cx));
        let element = view!(element, Commit, |this, window, cx| this.commit(window, cx));
        view!(element, Dismiss, |this, window, cx| this.dismiss(window, cx))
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
            FilePage::Compare(view) => (t!("app.compare.title"), view.clone().into_any_element()),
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
        }
    }

    fn render_professional(&self, views: &Professional, cx: &mut Context<Self>) -> AnyElement {
        let main = match (&self.file, self.page) {
            (Some(file), _) => self.render_file_page(&file.path, &file.view, cx),
            (None, Page::Changes) => views.changes.clone().into_any_element(),
            (None, Page::History) => views.history.clone().into_any_element(),
            (None, Page::Journal) => self.journal.clone().into_any_element(),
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

    fn render_steps(&self, cx: &mut Context<Self>) -> AnyElement {
        let step = |id: &'static str, icon: IconName, label: String, back: bool| {
            common::icon_button(id, icon, label)
                .disabled(!self.can_go(back))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.go(back, window, cx);
                }))
        };
        h_flex()
            .flex_none()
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
        let pages = [Page::Changes, Page::History, Page::Journal];
        TabBar::new("simple-pages")
            .segmented()
            .small()
            .selected_index(pages.iter().position(|page| *page == self.page).unwrap_or(0))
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
        let steps = (!simple).then(|| self.render_steps(cx));
        let body = match (&self.simple, &self.professional) {
            (Some(views), _) if simple => self.render_simple(views),
            (_, Some(views)) if !simple => self.render_professional(views, cx),
            _ => div().into_any_element(),
        };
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
                cx.listener(|this, _, window, cx| {
                    this.go(true, window, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Navigate(NavigationDirection::Forward),
                cx.listener(|this, _, window, cx| {
                    this.go(false, window, cx);
                }),
            )
            .child(toolbar::toolbar(&self.state, steps, nav, cx))
            .children(toolbar::ongoing_banner(&self.state, cx))
            .children(compare_bar.flatten())
            .child(div().flex_1().min_h_0().child(body))
            .child(toolbar::status_bar(&self.state, cx))
            .children(self.preview.as_ref().map(|preview| preview.view.clone()))
    }
}
