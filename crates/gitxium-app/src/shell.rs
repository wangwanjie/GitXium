//! The window: repository tabs, the home page, global commands and notifications.

mod arranging;
mod dragging;
mod moving;
mod notices;
mod widths;

use std::path::{Path, PathBuf};

use gitxium_core::{GitError, Repository};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, ExternalPaths, FocusHandle, InteractiveElement as _,
    IntoElement, KeyContext, MouseButton, ParentElement as _, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, WeakEntity, Window,
    WindowId,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _, Theme, TitleBar, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenuItem},
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use dragging::DraggedTab;
use widths::Widths;

use crate::{
    actions::{
        self, APP_CONTEXT, FRONT_CONTEXT, TERMINAL_CONTEXT, menus,
        registry::{self, Command},
        scene::Scene,
        target::{Kind, Object, Target},
    },
    closing::{self, What},
    commands, dialogs,
    icons::IconName,
    links, motion,
    session::{self, Place, TabSession, WindowSession},
    settings::{AppSettings, Appearance, settings},
    state::{RepoEvent, RepoState},
    surface, themes,
    views::{
        common,
        home::{Home, HomeEvent, choose_folder, open_failure},
        luggage::{Luggage, TabView},
        mark::{Look, Mark},
        menu_bar::MenuBar,
        palette::{self, Palette},
        shortcuts,
        wash::{Wash, soft},
        workspace::{SelectionChanged, Workspace},
    },
    windows::{self, Show, Windows},
};

/// From here on the title bar offers a list of all tabs.
const MANY_TABS: usize = 6;

enum Content {
    /// Restored from the last session and not opened yet, so starting stays fast with many tabs.
    Idle,
    Opening,
    Ready(Entity<Workspace>),
    Failed(GitError),
}

/// What a repository that is opened begins with.
#[derive(Clone)]
enum Start {
    /// As the user arranged it the last time, on its first page or in a terminal.
    Fresh { terminal: bool },
    /// Exactly where it was left.
    Again(Box<TabView>),
}

impl Start {
    fn terminal(&self) -> bool {
        match self {
            Self::Fresh { terminal } => *terminal,
            Self::Again(view) => view.terminal,
        }
    }

    fn view(self, path: &Path, cx: &App) -> TabView {
        match self {
            Self::Fresh { terminal } => TabView {
                terminal,
                ..session::last_view(path, cx).unwrap_or_default().arrangement()
            },
            Self::Again(view) => *view,
        }
    }
}

struct Tab {
    path: PathBuf,
    /// Tells worktrees apart whatever path they were opened by. The path itself until the repository is open.
    key: PathBuf,
    /// Comes first, stays small and is not closed by accident.
    pinned: bool,
    content: Content,
    /// Where the user was, for a tab that is not open yet.
    view: TabView,
    /// A question that came up while another tab was in front.
    waiting: Option<Show>,
    _subscriptions: Vec<Subscription>,
}

impl Tab {
    fn new(path: PathBuf) -> Self {
        Self {
            key: path.clone(),
            path,
            pinned: false,
            content: Content::Idle,
            view: TabView::default(),
            waiting: None,
            _subscriptions: Vec::new(),
        }
    }

    fn session(&self, cx: &App) -> TabSession {
        TabSession {
            path: self.path.clone(),
            pinned: self.pinned,
            view: match &self.content {
                Content::Ready(workspace) => workspace.read(cx).view(cx),
                _ => self.view.clone(),
            },
        }
    }

    fn name(&self) -> String {
        self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }
}

pub struct Shell {
    window: WindowId,
    place: Place,
    tabs: Vec<Tab>,
    tab_scroll: ScrollHandle,
    /// The fill of the tab in front.
    tab_mark: Mark,
    /// Tabs that are getting their width or have just left it.
    widths: Widths,
    /// Fades the content in when another tab comes to the front.
    swap: motion::Swap<Option<PathBuf>>,
    /// `None` shows the home page.
    active: Option<usize>,
    home: Entity<Home>,
    /// Drawn in the window only where the system has no global menu bar.
    menu_bar: Option<Entity<MenuBar>>,
    /// What the system menu shows now; setting it again rebuilds every native item.
    menus: Vec<(String, Vec<menus::Entry>)>,
    focus: FocusHandle,
    /// Texts were last set for this language and mode.
    labels: (gitxium_i18n::Language, bool),
    /// Which bindings the system menu shows; see `keymap::revision`.
    keymap: u64,
}

impl Shell {
    /// Tabs are opened when they are first shown, so starting stays fast with many of them.
    pub fn restored(session: WindowSession, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tabs: Vec<Tab> = session
            .tabs
            .into_iter()
            .map(|saved| Tab {
                view: saved.view,
                pinned: saved.pinned,
                ..Tab::new(saved.path)
            })
            .collect();
        let (tabs, active) = arranging::pinned_first(tabs, session.active);
        let mut this = Self::with_tabs(tabs, session.home_filter, window, cx);
        if let Some(active) = active {
            this.activate(active, window, cx);
        }
        this
    }

    fn with_tabs(tabs: Vec<Tab>, home_filter: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        windows::register(cx.weak_entity(), window, cx);
        window.on_window_should_close(cx, |window, cx| {
            closing::may_close(window.window_handle().window_id(), cx)
        });
        let home = cx.new(|cx| Home::new(home_filter, window, cx));
        cx.observe_in(&home, window, |this, _, window, cx| this.record(window, cx))
            .detach();
        cx.subscribe_in(
            &home,
            window,
            |this, _, event: &HomeEvent, window, cx| match event {
                HomeEvent::Open(path) => this.open(path.clone(), window, cx),
                HomeEvent::OpenCommit(path, id) => links::open_commit(path.clone(), id.clone(), window, cx),
                HomeEvent::Selected => this.refresh_menus(window, cx),
            },
        )
        .detach();
        cx.observe_global_in::<AppSettings>(window, |this, window, cx| this.on_settings(window, cx))
            .detach();
        cx.observe_global_in::<Theme>(window, |_, window, cx| surface::dress(window, cx))
            .detach();
        // The window has no root before this view is made
        window.defer(cx, surface::dress);
        cx.observe_window_appearance(window, |_, _, cx| {
            if settings(cx).appearance == Appearance::System {
                themes::apply(cx);
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                windows::note_active(this.window, cx);
            }
            // Another window may have put its own menus there
            this.menus.clear();
            this.refresh_menus(window, cx);
            if window.is_window_active() {
                // The user may come back from the settings of the system
                motion::apply(cx);
                surface::follow_system(cx);
            }
            if window.is_window_active()
                && let Some(workspace) = this.workspace()
            {
                let state = workspace.read(cx).state.clone();
                state.update(cx, |state, cx| state.refresh_unwatched(cx));
            } else if window.is_window_active() && this.active.is_none() {
                this.home.update(cx, |home, cx| home.look(cx));
            }
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, cx| {
            this.place = session::place_of(window, cx);
            this.record(window, cx);
        })
        .detach();
        // Removing the focused element would otherwise leave every shortcut without a receiver
        cx.on_focus_lost(window, |this, window, cx| {
            let workspace = this.active_workspace();
            let stays = workspace.is_some_and(|workspace| {
                workspace.update(cx, |workspace, cx| workspace.stay_in_terminal(window, cx))
            });
            if !stays {
                this.focus_content(window, cx);
            }
        })
        .detach();
        // Other windows appear, disappear and change their titles, which this window lists
        cx.observe_global_in::<Windows>(window, |this, window, cx| {
            this.refresh_menus(window, cx);
            cx.notify();
        })
        .detach();
        cx.observe_global::<dragging::TabDrag>(|_, cx| cx.notify())
            .detach();
        let mut this = Self {
            window: window.window_handle().window_id(),
            place: session::place_of(window, cx),
            tabs,
            tab_scroll: ScrollHandle::new(),
            tab_mark: Mark::default(),
            widths: Widths::default(),
            swap: motion::Swap::default(),
            active: None,
            home,
            menu_bar: (!cfg!(target_os = "macos")).then(|| Self::own_menu_bar(cx)),
            menus: Vec::new(),
            focus: cx.focus_handle(),
            labels: (gitxium_i18n::current_language(), settings(cx).simple),
            keymap: actions::keymap::revision(cx),
        };
        this.focus_content(window, cx);
        this.home.update(cx, |home, cx| home.look(cx));
        this.refresh_menus(window, cx);
        this
    }

    /// A missing or old Git otherwise shows up later as a confusing failure of something else.
    pub fn check_git(&self, window: &mut Window, cx: &mut Context<Self>) {
        let checked = cx.background_spawn(async { gitxium_core::runner::check_git() });
        cx.spawn_in(window, async move |_, cx| {
            if let Err(error) = checked.await {
                let _ = cx.update(|window, cx| dialogs::show_error(error, window, cx));
            }
        })
        .detach();
    }

    pub fn home(&self) -> Entity<Home> {
        self.home.clone()
    }

    /// Where the fill of the tab in front was painted last.
    #[cfg(test)]
    pub fn tab_mark(&self) -> Option<gpui_kit::Bounds<gpui_kit::Pixels>> {
        self.tab_mark.shown()
    }

    #[cfg(test)]
    pub fn tab_paths(&self) -> Vec<PathBuf> {
        self.tabs.iter().map(|tab| tab.path.clone()).collect()
    }

    pub fn workspace(&self) -> Option<Entity<Workspace>> {
        self.active_workspace().cloned()
    }

    /// The repositories of all tabs that are open.
    pub fn states(&self, cx: &App) -> Vec<Entity<RepoState>> {
        let open = self.tabs.iter().filter_map(|tab| match &tab.content {
            Content::Ready(workspace) => Some(workspace.read(cx).state.clone()),
            _ => None,
        });
        open.collect()
    }

    /// The tab that shows a repository, whether or not it is in front.
    pub fn workspace_of(&self, repo: &WeakEntity<RepoState>, cx: &App) -> Option<Entity<Workspace>> {
        self.tabs.iter().find_map(|tab| match &tab.content {
            Content::Ready(workspace) if workspace.read(cx).state.entity_id() == repo.entity_id() => {
                Some(workspace.clone())
            }
            _ => None,
        })
    }

    fn own_menu_bar(cx: &mut Context<Self>) -> Entity<MenuBar> {
        let shell = cx.weak_entity();
        cx.new(|_| MenuBar::new(shell))
    }

    /// Shows the menu bar of the other systems, so that it is tested on every one.
    #[cfg(test)]
    pub fn use_own_menu_bar(&mut self, cx: &mut Context<Self>) {
        self.menu_bar = Some(Self::own_menu_bar(cx));
        cx.notify();
    }

    #[cfg(test)]
    pub fn system_menus(&self) -> &[(String, Vec<menus::Entry>)] {
        &self.menus
    }

    /// Keeps the system menu in step with the repository, the selection, the mode and the language.
    fn refresh_menus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.publish(window, cx);
        self.record(window, cx);
        let other_window = cx
            .active_window()
            .is_some_and(|active| active != window.window_handle());
        if self.menu_bar.is_some() || other_window && !self.menus.is_empty() {
            return;
        }
        let menus = menus::resolve(&self.scene(cx), true, &|kind| self.selection(kind, window, cx));
        if self.menus != menus {
            self.menus = menus.clone();
            menus::install(menus, cx);
        }
    }

    pub fn open_menu_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu_bar) = self.menu_bar.clone() else {
            // The system owns the menu bar; the palette offers the same commands
            self.open_palette(window, cx);
            return;
        };
        window.defer(cx, move |window, cx| {
            menu_bar.update(cx, |menu_bar, cx| menu_bar.open(0, window, cx));
        });
    }

    fn active_state<'a>(&self, cx: &'a App) -> Option<&'a RepoState> {
        match &self.tabs.get(self.active?)?.content {
            Content::Ready(workspace) => Some(workspace.read(cx).state.read(cx)),
            _ => None,
        }
    }

    pub fn scene<'a>(&self, cx: &'a App) -> Scene<'a> {
        Scene {
            tabs: self.tabs.len(),
            window: Some(self.window),
            ..Scene::of(self.active_state(cx), cx)
        }
    }

    fn active_workspace(&self) -> Option<&Entity<Workspace>> {
        match &self.tabs.get(self.active?)?.content {
            Content::Ready(workspace) => Some(workspace),
            _ => None,
        }
    }

    fn focus_content(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_workspace() {
            Some(workspace) => workspace.update(cx, |workspace, cx| workspace.focus(window, cx)),
            None if self.active.is_none() => {
                self.home.update(cx, |home, cx| home.focus_list(window, cx));
            }
            // The tab is still opening, or could not be opened
            None => self.focus.focus(window, cx),
        }
    }

    fn on_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let labels = (gitxium_i18n::current_language(), settings(cx).simple);
        if self.labels != labels {
            self.labels = labels;
            for tab in &self.tabs {
                if let Content::Ready(workspace) = &tab.content {
                    workspace.update(cx, |workspace, cx| workspace.relabel(window, cx));
                }
            }
            if let Some(menu_bar) = &self.menu_bar {
                menu_bar.update(cx, |_, cx| cx.notify());
            }
            window.refresh();
            // The views of the other mode are gone from the screen, and the focus with them
            self.focus_content(window, cx);
        }
        let keymap = actions::keymap::revision(cx);
        if self.keymap != keymap {
            self.keymap = keymap;
            // Shortcuts are copied into the native items
            self.menus.clear();
            shortcuts::keys_changed(window, cx);
        }
        self.refresh_menus(window, cx);
        cx.notify();
    }

    // ---- Tabs ----

    /// Opens the repository containing a path, or offers to start one there. The command line, dropped folders, the
    /// recent list and other worktrees all come through here, so a worktree that is open anywhere is shown there.
    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.open_at(path, Start::Fresh { terminal: false }, window, cx);
    }

    /// Opens projects as terminals: each gets a tab that is filled by a shell, and its history is only read once
    /// somebody looks at it. A project that is open already keeps its tab and its shells.
    pub fn open_terminals(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = paths
            .into_iter()
            .map(|path| (path, Start::Fresh { terminal: true }));
        self.open_in_order(tabs.collect(), window, cx);
    }

    fn open_at(&mut self, path: PathBuf, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        self.open_in_order(vec![(path, start)], window, cx);
    }

    /// Opens several repositories as tabs in this order, so that the last one is in front however long each takes.
    pub fn open_all(&mut self, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = paths
            .into_iter()
            .map(|path| (path, Start::Fresh { terminal: false }));
        self.open_in_order(tabs.collect(), window, cx);
    }

    fn open_dropped(&mut self, dropped: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        self.open_all(dropped.paths().to_vec(), window, cx);
    }

    fn open_in_order(&mut self, tabs: Vec<(PathBuf, Start)>, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            for (path, start) in tabs {
                let opening = path.clone();
                let result = cx.background_spawn(async move { open_worktree(&opening) }).await;
                let _ = this.update_in(cx, |this, window, cx| match result {
                    Ok((repo, key)) => this.add(repo, key, start, window, cx),
                    Err(error) => match open_failure(error) {
                        Some(error) => dialogs::show_error(error, window, cx),
                        None => this.offer_init(path, window, cx),
                    },
                });
            }
        })
        .detach();
    }

    fn add(
        &mut self,
        repo: Repository,
        key: PathBuf,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let path = repo.root().to_path_buf();
        if let Some((id, tab)) = windows::elsewhere(&key, &path, self.window, cx) {
            windows::later(id, cx, move |shell, window, cx| {
                windows::activate(window, cx);
                shell.ask_for_terminal(&tab, start.terminal(), window, cx);
                shell.show_key(&tab, window, cx);
            });
            return;
        }
        let known = self
            .tabs
            .iter()
            .position(|tab| tab.key == key || tab.path == path);
        if let Some(ix) = known {
            let key = self.tabs[ix].key.clone();
            self.ask_for_terminal(&key, start.terminal(), window, cx);
        }
        let ix = known.unwrap_or_else(|| {
            self.tabs.push(Tab {
                view: start.view(&path, cx),
                ..Tab::new(path)
            });
            self.widths.open(&self.tabs[self.tabs.len() - 1].path);
            self.tabs.len() - 1
        });
        if !matches!(self.tabs[ix].content, Content::Ready(_)) {
            self.tabs[ix].key = key;
            self.install(ix, repo, window, cx);
        }
        if self.may_switch(ix, window, cx) {
            self.activate(ix, window, cx);
        } else {
            // A question about the repository in front came up in the meantime
            self.refresh_menus(window, cx);
            cx.notify();
        }
    }

    /// Lets a tab that is there already show its terminals, now or once it is opened.
    fn ask_for_terminal(&mut self, key: &Path, wanted: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tabs.iter_mut().find(|tab| tab.key == key);
        if let Some(tab) = tab.filter(|_| wanted) {
            match &tab.content {
                Content::Ready(workspace) => {
                    workspace.update(cx, |workspace, cx| workspace.fill_with_terminal(window, cx));
                }
                _ => tab.view.terminal = true,
            }
        }
    }

    fn install(&mut self, ix: usize, repo: Repository, window: &mut Window, cx: &mut Context<Self>) {
        let state = cx.new(|cx| RepoState::new(repo, cx));
        let luggage = Luggage {
            view: self.tabs[ix].view.clone(),
            ..Luggage::default()
        };
        let workspace = cx.new(|cx| Workspace::new(state, luggage, window, cx));
        self.settle(ix, workspace, window, cx);
    }

    /// Puts a workspace into its tab and follows what happens in it.
    fn settle(
        &mut self,
        ix: usize,
        workspace: Entity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = workspace.read(cx).state.clone();
        let target = workspace.downgrade();
        let subscriptions = vec![
            cx.subscribe_in(
                &state,
                window,
                move |this, state, event: &RepoEvent, window, cx| {
                    let source = || notices::Source {
                        state: state.clone(),
                        workspace: target.clone(),
                        shell: cx.weak_entity(),
                        background: this.background_name(&state.downgrade(), cx),
                    };
                    match event {
                        RepoEvent::Finished(completion) => {
                            notices::notify_finished(source(), completion, window, cx)
                        }
                        RepoEvent::External(entry) => notices::notify_external(source(), entry, window, cx),
                        _ => {}
                    }
                },
            ),
            cx.observe_in(&state, window, |this, _, window, cx| {
                this.refresh_menus(window, cx)
            }),
            cx.subscribe_in(&workspace, window, |this, _, _: &SelectionChanged, window, cx| {
                this.refresh_menus(window, cx)
            }),
            // The page in front decides what is selected
            cx.observe_in(&workspace, window, |this, _, window, cx| {
                this.refresh_menus(window, cx);
            }),
        ];
        let tab = &mut self.tabs[ix];
        tab.content = Content::Ready(workspace);
        tab._subscriptions = subscriptions;
    }

    fn activate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.get_mut(ix) else {
            return;
        };
        self.active = Some(ix);
        self.tab_scroll.scroll_to_item(ix);
        if let Content::Ready(workspace) = &tab.content {
            let state = workspace.read(cx).state.clone();
            state.update(cx, |state, cx| state.refresh_unwatched(cx));
        }
        if matches!(tab.content, Content::Idle | Content::Failed(_)) {
            tab.content = Content::Opening;
            let path = tab.path.clone();
            cx.spawn_in(window, async move |this, cx| {
                let opening = path.clone();
                let result = cx.background_spawn(async move { open_worktree(&opening) }).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    // Tabs may have been closed or moved while Git was running
                    let Some(ix) = this.tabs.iter().position(|tab| tab.path == path) else {
                        return;
                    };
                    // Opened by its path in the meantime; a second view would take the place of what was written there
                    if matches!(this.tabs[ix].content, Content::Ready(_)) {
                        return;
                    }
                    match result {
                        Ok((repo, key)) => {
                            if this.gave_way(ix, &key, window, cx) {
                                return;
                            }
                            this.tabs[ix].key = key;
                            this.install(ix, repo, window, cx);
                        }
                        Err(error) => this.tabs[ix].content = Content::Failed(error),
                    }
                    if this.active == Some(ix) {
                        this.focus_content(window, cx);
                    }
                    this.refresh_menus(window, cx);
                    cx.notify();
                });
            })
            .detach();
        }
        self.focus_content(window, cx);
        self.refresh_menus(window, cx);
        self.ask_waiting(ix, window, cx);
        cx.notify();
    }

    /// A restored tab may turn out to be another path to a worktree that is open already.
    fn gave_way(&mut self, ix: usize, key: &Path, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let twin = self
            .tabs
            .iter()
            .position(|tab| tab.key == key)
            .filter(|twin| *twin != ix);
        let other = windows::elsewhere(key, &self.tabs[ix].path, self.window, cx);
        if twin.is_none() && other.is_none() {
            return false;
        }
        let was_active = self.active == Some(ix);
        self.remove(ix, window, cx);
        match other {
            _ if !was_active => {}
            Some((window, tab)) => windows::bring_forward(window, Some(tab), cx),
            None => self.show_key(key, window, cx),
        }
        true
    }

    pub fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active {
            Some(ix) => self.close_tab(ix, window, cx),
            None => closing::request(What::Window(self.window), cx),
        }
    }

    pub fn close_window(&mut self, cx: &mut Context<Self>) {
        closing::request(What::Window(self.window), cx);
    }

    pub fn close_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|tab| tab.path == path) {
            self.close_tab(ix, window, cx);
        }
    }

    pub fn close_others(&mut self, path: &Path, _: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.iter().any(|tab| tab.path == path) {
            let others = self.tabs.iter().filter(|tab| tab.path != path && !tab.pinned);
            let keys = others.map(|tab| tab.key.clone()).collect();
            closing::request(What::Tabs(self.window, keys), cx);
        }
    }

    /// What a command acts on when it is not started from a menu. `None` when nothing is selected.
    pub fn selection(&self, kind: Kind, window: &Window, cx: &App) -> Option<Object> {
        if kind == Kind::Project {
            return match self.active {
                Some(ix) => Some(Object::Project(self.tabs.get(ix)?.path.clone())),
                None => self.home.read(cx).selection(),
            };
        }
        self.active_workspace()?.read(cx).selection(kind, window, cx)
    }

    /// The tab of a worktree, once it is open.
    pub fn workspace_at(&self, key: &Path) -> Option<Entity<Workspace>> {
        self.tabs.iter().find_map(|tab| match &tab.content {
            Content::Ready(workspace) if tab.key == key => Some(workspace.clone()),
            _ => None,
        })
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(ix) {
            if tab.pinned {
                windows::refuse(t!("app.window.tab_pinned", name = tab.name()), window, cx);
                return;
            }
            closing::request(What::Tabs(self.window, vec![tab.key.clone()]), cx);
        }
    }

    /// Takes a tab out and shows its neighbour, or the home page after the last one.
    fn remove(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> Tab {
        let tab = self.tabs.remove(ix);
        self.widths.close(&tab.path, ix);
        let next = self.active.and_then(|active| {
            let active = if active > ix { active - 1 } else { active };
            Some(active.min(self.tabs.len().checked_sub(1)?))
        });
        match next {
            Some(next) => self.activate(next, window, cx),
            None => self.show_home(window, cx),
        }
        tab
    }

    fn show_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active = None;
        self.home.update(cx, |home, cx| {
            home.look(cx);
            home.focus_list(window, cx);
        });
        self.refresh_menus(window, cx);
        cx.notify();
    }

    pub fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.tabs.len();
        if count == 0 {
            return;
        }
        let next = match self.active {
            Some(active) if forward => (active + 1) % count,
            Some(active) => (active + count - 1) % count,
            None => 0,
        };
        self.activate(next, window, cx);
    }

    // ---- Creating repositories ----

    fn offer_init(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        dialogs::ask(
            t!("app.create.offer_title"),
            t!("app.create.offer", name = name),
            t!("app.create.start"),
            window,
            cx,
            move |window, cx| {
                let _ = owner.update(cx, |this, cx| this.init(path.clone(), window, cx));
            },
        );
    }

    fn init(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let repo = Repository::init(&path)?;
                    let key = windows::worktree_key(repo.root());
                    Ok::<_, GitError>((repo, key))
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok((repo, key)) => this.add(repo, key, Start::Fresh { terminal: false }, window, cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
    }

    pub fn choose_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.home
            .update(cx, |_, cx| choose_folder(t!("app.home.open"), window, cx));
    }

    /// Brings the repositories to choose from to the front, ready for the keyboard.
    pub fn show_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_home(window, cx);
        self.home.update(cx, |home, cx| home.focus_filter(window, cx));
    }

    /// Finds in what is in front: the page of the repository, or the repositories on the home page.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active_workspace() {
            Some(workspace) => workspace.update(cx, |workspace, cx| workspace.search(window, cx)),
            None if self.active.is_none() => {
                self.home.update(cx, |home, cx| home.focus_filter(window, cx));
            }
            // The tab is still opening, or could not be opened
            None => windows::refuse(t!("app.reason.no_repository"), window, cx),
        }
    }

    /// What the user did, across all repositories.
    pub fn show_recap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_home(window, cx);
        self.home.update(cx, |home, cx| home.open_recap(window, cx));
    }

    pub fn scan_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_home(window, cx);
        self.home.update(cx, |home, cx| home.scan(window, cx));
    }

    pub fn import_sourcetree(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_home(window, cx);
        self.home
            .update(cx, |home, cx| home.import_sourcetree(window, cx));
    }

    /// Moves everything on the home page forward that can be without a decision.
    pub fn update_projects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_home(window, cx);
        self.home.update(cx, |home, cx| home.update_all(window, cx));
    }

    pub fn clone_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Progress is shown on the home page
        self.show_home(window, cx);
        self.home.update(cx, |home, cx| home.clone_repository(window, cx));
    }

    /// Clones a repository picked from an account.
    pub fn clone_from(
        &mut self,
        url: String,
        account: gitxium_core::hosting::Account,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_home(window, cx);
        self.home
            .update(cx, |home, cx| home.clone_from(url, account, window, cx));
    }

    /// An existing repository in the chosen folder is opened instead of being initialized again.
    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let Some(path) = commands::pick_folder(t!("app.home.create"), cx).await else {
                return;
            };
            let folder = path.clone();
            let exists = cx
                .background_spawn(async move { is_repository_root(&folder) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                if exists {
                    this.open(path, window, cx);
                } else {
                    this.init(path, window, cx);
                }
            });
        })
        .detach();
    }

    pub fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let palette = self.palette(None, window, cx);
        palette::show(palette, window, cx);
    }

    /// Lets the user pick what a command acts on. The first entry is never assumed.
    pub fn ask_object(&mut self, command: &'static Command, window: &mut Window, cx: &mut Context<Self>) {
        let palette = self.palette(Some(command), window, cx);
        palette::show(palette, window, cx);
    }

    fn palette(
        &self,
        command: Option<&'static Command>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<Palette> {
        // What the palette offers depends on the selection, which must not change once it is open
        let objects: Vec<Object> = Kind::ALL
            .into_iter()
            .filter_map(|kind| self.selection(kind, window, cx))
            .collect();
        let offers = palette::offers(&self.scene(cx), &|kind| {
            objects.iter().find(|object| object.kind() == kind).cloned()
        });
        let repo = self
            .active_workspace()
            .map(|workspace| workspace.read(cx).state.clone());
        cx.new(|cx| Palette::new(offers, command, repo, window, cx))
    }

    // ---- Rendering ----

    fn render_tab(&self, ix: usize, tab: &Tab, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let slot = self.widths.slot(&tab.path, ix, self.tabs.len(), window, cx);
        let theme = cx.theme();
        let active = self.active == Some(ix);
        let target = Target::outside(Object::Project(tab.path.clone()));
        let name: SharedString = self.tab_name(tab, cx).into();
        let waiting = tab.waiting.is_some();
        let count = self.tabs.len();
        let mark = self.drop_mark(cx);
        let (mark_before, mark_after) = (mark == Some(ix), mark == Some(count) && ix + 1 == count);
        let dragged = DraggedTab {
            path: tab.path.clone(),
            name: name.clone(),
            pinned: tab.pinned,
        };
        let tooltip: SharedString = tab.path.display().to_string().into();
        let (dirty, terminal) = match &tab.content {
            Content::Ready(workspace) => {
                let workspace = workspace.read(cx);
                (
                    workspace.state.read(cx).change_count() > 0,
                    workspace.is_terminal(cx),
                )
            }
            _ => (false, tab.view.terminal),
        };
        h_flex()
            .id(("tab", ix))
            .test_support()
            .role(gpui_kit::Role::Tab)
            .aria_label(if waiting {
                t!("app.window.waiting", name = name).into()
            } else {
                name.clone()
            })
            .aria_selected(active)
            .relative()
            // Tabs that do not fit are scrolled. Shrinking them first would cut every name
            .flex_none()
            .h_7()
            .map(|this| {
                if tab.pinned {
                    this.max_w(rems(7. * slot.open)).px_2()
                } else {
                    this.min_w(rems(4. * slot.open))
                        .max_w(rems(14. * slot.open))
                        .pl_3()
                        .pr_1()
                }
            })
            .ml(slot.before)
            .mr(slot.after)
            .when(slot.open < 1., |this| this.overflow_hidden())
            .gap_1()
            .rounded(theme.radius)
            .text_sm()
            .map(|this| {
                if active {
                    this.child(self.tab_mark.spot(tab_key(&tab.path)))
                } else {
                    this.text_color(theme.muted_foreground).child(self.tab_wash(cx))
                }
            })
            .child(self.widths.measure(&tab.path))
            .when(waiting, |this| {
                this.child(
                    Icon::new(IconName::Info)
                        .xsmall()
                        .flex_none()
                        .text_color(theme.warning),
                )
            })
            .when(terminal, |this| {
                this.child(Icon::new(IconName::SquareTerminal).xsmall().flex_none())
            })
            .when(tab.pinned, |this| {
                this.child(Icon::new(IconName::Pin).xsmall().flex_none())
            })
            .child(div().min_w_0().truncate().child(name))
            .when(dirty, |this| {
                this.child(div().size_1p5().flex_none().rounded_full().bg(theme.primary))
            })
            .when(!tab.pinned, |this| {
                this.child(
                    common::icon_button("close-tab", IconName::Close, t!("app.command.close_tab"))
                        .xsmall()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.close_tab(ix, window, cx);
                        })),
                )
            })
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .when(mark_before || mark_after, |this| {
                // Over the tab, so that nothing moves while the pointer looks for a place
                let line = div().absolute().top_0().bottom_0().w_0p5().bg(theme.drag_border);
                this.child(if mark_before {
                    line.left_0()
                } else {
                    line.right_0()
                })
            })
            .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
            .on_drag(dragged, |tab, _, window, cx| {
                let image = dragging::begin(tab, window, cx);
                cx.new(|_| image)
            })
            .context_menu(move |menu, _, cx| {
                let scene = Scene {
                    tabs: count,
                    ..Scene::of(None, cx)
                };
                [
                    &registry::PROJECT_TERMINAL,
                    &registry::OPEN_TERMINAL,
                    &registry::REVEAL_PROJECT,
                    &registry::COPY_PROJECT_PATH,
                    &registry::PIN_TAB,
                    &registry::MOVE_TAB_LEFT,
                    &registry::MOVE_TAB_RIGHT,
                    &registry::MOVE_TO_NEW_WINDOW,
                    &registry::MOVE_TO_WINDOW,
                    &registry::CLOSE_PROJECT,
                    &registry::CLOSE_OTHERS,
                    &registry::REOPEN_TAB,
                ]
                .into_iter()
                .fold(menu, |menu, command| {
                    menu.item(actions::item_in(command, &target, &scene))
                })
            })
            .into_any_element()
    }

    /// All tabs by name, once there are more than fit comfortably.
    fn render_tab_list(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.tabs.len() < MANY_TABS {
            return None;
        }
        let shell = cx.weak_entity();
        let names: Vec<(PathBuf, String, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| (tab.key.clone(), self.tab_name(tab, cx), self.active == Some(ix)))
            .collect();
        let button = common::icon_button("tab-list", IconName::ChevronDown, t!("app.window.all_tabs"))
            .dropdown_menu(move |menu, _, _| {
                names.iter().fold(menu, |menu, (key, name, active)| {
                    let (shell, key) = (shell.clone(), key.clone());
                    menu.item(PopupMenuItem::new(name.clone()).checked(*active).on_click(
                        move |_, window, cx| {
                            let _ = shell.update(cx, |shell, cx| shell.show_key(&key, window, cx));
                        },
                    ))
                })
            });
        Some(button.into_any_element())
    }

    /// The color below the pointer of a tab that is not in front.
    fn tab_wash(&self, cx: &App) -> Wash {
        let theme = cx.theme();
        Wash::new(theme.foreground.opacity(0.06), theme.radius).held(theme.foreground.opacity(0.1))
    }

    /// The way back to the repositories. Always in the same place, however many tabs there are.
    fn render_home_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let is_active = self.active.is_none();
        let label: SharedString = t!("app.nav.home_page").into();
        let name = label.clone();
        h_flex()
            .id("home-tab")
            .test_support()
            .role(gpui_kit::Role::Tab)
            .aria_label(label.clone())
            .aria_selected(is_active)
            .relative()
            .flex_none()
            .h_7()
            .px_2p5()
            .gap_1p5()
            .rounded(theme.radius)
            .text_sm()
            .map(|this| {
                if is_active {
                    this.child(self.tab_mark.spot("home"))
                        .text_color(theme.primary)
                        .font_medium()
                } else {
                    this.text_color(theme.muted_foreground)
                        .child(self.tab_wash(cx))
                        .hover(|this| this.text_color(theme.foreground))
                }
            })
            .child(Icon::new(IconName::House).small().flex_none())
            .child(label)
            .tooltip(move |window, cx| {
                Tooltip::new(name.clone())
                    .action(&*registry::SHOW_PROJECTS.action(), Some(APP_CONTEXT))
                    .build(window, cx)
            })
            // Neither a tab to drop something beside nor a handle of the window
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _, window, cx| this.show_home(window, cx)))
            .into_any_element()
    }

    fn render_title_bar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| self.render_tab(ix, tab, window, cx))
            .collect();
        // Scrolling to a tab that has just been opened finds it without any width yet, so it is followed as it grows
        if let Some(ix) = self.active
            && let Some(tab) = self.tabs.get(ix)
            && self.widths.is_opening(&tab.path)
        {
            self.tab_scroll.scroll_to_item(ix);
        }
        let simple = settings(cx).simple;
        let id = self.window;
        let takes_first = self.tabs.is_empty() && self.drop_mark(cx).is_some();
        let target = cx.theme().drop_target;
        TitleBar::new()
            // Only drawn, and only called, where the system does not have a close button of its own
            .on_close_window(move |_, _, cx| closing::request(What::Window(id), cx))
            .h_10()
            .bg(gpui_kit::transparent_black())
            .border_b_0()
            .child(
                // The title bar is never narrower than what is in it, so many tabs would push it past the edge of the
                // window, with nothing left to scroll. What is positioned does not count for its width.
                div().relative().flex_1().min_w_0().h_full().child(
                    h_flex()
                        .absolute()
                        .inset_0()
                        .gap_1()
                        .when(takes_first, |this| this.bg(target))
                        .child(self.tab_mark.layer(Look {
                            fill: surface::raised_fill(cx),
                            border: None,
                            shadows: surface::raised(cx),
                            radius: cx.theme().radius,
                        }))
                        .children(self.menu_bar.clone())
                        .child(self.render_home_tab(cx))
                        .child(
                            h_flex()
                                .id("tabs")
                                .test_support()
                                .min_w_0()
                                // Room for the edge and the shadow of the open tab, which scrolling would cut off
                                .p_1()
                                .gap_1()
                                .overflow_x_scroll()
                                .track_scroll(&self.tab_scroll)
                                .role(gpui_kit::Role::TabList)
                                // Windows treats the bar behind it as a handle of the window, which would swallow drags
                                .occlude()
                                .on_drop(cx.listener(Self::open_dropped))
                                // Pressing a tab must not start moving the window
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .children(tabs),
                        )
                        .child(
                            h_flex()
                                .flex_none()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .children(self.render_tab_list(cx))
                                .child(soft(
                                    common::icon_button("new-tab", IconName::Plus, t!("app.nav.home"))
                                        .on_click(
                                            cx.listener(|this, _, window, cx| this.show_home(window, cx)),
                                        ),
                                    true,
                                )),
                        ),
                ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .gap_1()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(soft(
                        common::icon_button("palette", IconName::Search, t!("app.command.palette"))
                            .on_click(|_, window, cx| actions::perform(&registry::PALETTE, None, window, cx)),
                        true,
                    ))
                    .child(soft(
                        Button::new("mode")
                            .small()
                            .ghost()
                            .icon(Icon::new(IconName::LayoutDashboard))
                            .label(if simple {
                                t!("app.mode.simple")
                            } else {
                                t!("app.mode.pro")
                            })
                            .tooltip(t!("app.command.toggle_mode"))
                            .on_click(|_, window, cx| {
                                actions::perform(&registry::TOGGLE_MODE, None, window, cx)
                            }),
                        true,
                    ))
                    .child(soft(
                        common::icon_button("settings", IconName::Settings, t!("app.command.settings"))
                            .on_click(|_, window, cx| {
                                actions::perform(&registry::SETTINGS, None, window, cx)
                            }),
                        true,
                    )),
            )
    }

    fn render_content(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some((ix, tab)) = self.active.and_then(|ix| Some((ix, self.tabs.get(ix)?))) else {
            return self.home.clone().into_any_element();
        };
        match &tab.content {
            Content::Ready(workspace) => workspace.clone().into_any_element(),
            Content::Idle | Content::Opening => div().into_any_element(),
            Content::Failed(error) => {
                let error = error.clone();
                let owner = cx.entity().downgrade();
                common::error(
                    "open-error",
                    &error,
                    move |window, cx| {
                        let _ = owner.update(cx, |this, cx| this.activate(ix, window, cx));
                    },
                    window,
                    cx,
                )
            }
        }
    }
}

/// Tells a tab from the others and from the home page.
fn tab_key(path: &Path) -> SharedString {
    format!("tab:{}", path.display()).into()
}

/// Opens the worktree a path belongs to, with what identifies it.
fn open_worktree(path: &Path) -> Result<(Repository, PathBuf), GitError> {
    let repo = Repository::open(path)?;
    let key = windows::worktree_key(repo.root());
    Ok((repo, key))
}

fn is_repository_root(path: &Path) -> bool {
    path.join(".git").exists()
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content(window, cx);
        let front = self
            .active
            .and_then(|ix| self.tabs.get(ix))
            .map(|tab| tab.path.clone());
        let opacity = self.swap.sample(front, window, cx);
        self.widths.tidy(self.tabs.len());
        let workspace = self.active_workspace().cloned();
        let mut context = KeyContext::default();
        context.add(APP_CONTEXT);
        if let Some(workspace) = &workspace {
            let workspace = workspace.read(cx);
            if workspace.has_front(cx) {
                context.add(FRONT_CONTEXT);
            }
            if workspace.is_in_terminal(window, cx) {
                context.add(TERMINAL_CONTEXT);
            }
        }
        let root = v_flex()
            .id("shell")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .key_context(context)
            .capture_key_up(|_, _, cx| actions::keymap::released(cx))
            .on_action(cx.listener(|this, _: &actions::AltAlone, window, cx| {
                if !windows::takes_alt(cx) {
                    this.open_menu_bar(window, cx);
                }
            }))
            .bg(surface::base(cx))
            .text_color(cx.theme().foreground);
        let root = actions::attach(root);
        let root = match workspace {
            Some(workspace) => Workspace::attach(&workspace, root),
            None => root,
        };
        let root = dragging::attach(&cx.entity(), root);
        // The home page takes folders by itself, to list them. Anywhere else they are opened
        root.on_drop(cx.listener(Self::open_dropped))
            .child(self.render_title_bar(window, cx))
            .child(div().flex_1().min_h_0().opacity(opacity).child(content))
    }
}
