//! The window: repository tabs, the home page, global commands and notifications.

mod notices;

use std::path::{Path, PathBuf};

use gitxium_core::{GitError, Repository};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, WeakEntity, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, TitleBar, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::ContextMenuExt as _,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::{
        self, APP_CONTEXT, menus,
        registry::{self, Command},
        scene::Scene,
        target::{Kind, Object, Target},
    },
    commands, dialogs,
    icons::IconName,
    settings::{AppSettings, Appearance, SpaceKey, settings, update_settings},
    state::{RepoEvent, RepoState},
    themes,
    views::{
        common,
        home::{Home, HomeEvent, choose_folder, open_failure},
        menu_bar::MenuBar,
        palette::{self, Palette},
        shortcuts,
        workspace::{SelectionChanged, Workspace},
    },
};

enum Content {
    /// Restored from the last session and not opened yet, so starting stays fast with many tabs.
    Idle,
    Opening,
    Ready(Entity<Workspace>),
    Failed(GitError),
}

struct Tab {
    path: PathBuf,
    content: Content,
    _subscriptions: Vec<Subscription>,
}

impl Tab {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            content: Content::Idle,
            _subscriptions: Vec::new(),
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
    tabs: Vec<Tab>,
    /// `None` shows the home page.
    active: Option<usize>,
    /// Closed tabs, the latest last.
    closed: Vec<PathBuf>,
    home: Entity<Home>,
    /// Drawn in the window only where the system has no global menu bar.
    menu_bar: Option<Entity<MenuBar>>,
    /// What the system menu shows now; setting it again rebuilds every native item.
    menus: Vec<(String, Vec<menus::Entry>)>,
    focus: FocusHandle,
    /// Texts were last set for this language and mode.
    labels: (gitxium_i18n::Language, bool),
    /// The keys the system menu shows.
    keymap: (std::collections::BTreeMap<String, Vec<String>>, SpaceKey),
}

/// Closed tabs that can be opened again.
const MAX_CLOSED: usize = 20;

impl Shell {
    /// `paths` were given on the command line and take precedence over the tabs of the last session.
    pub fn new(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        actions::register_shell(cx.weak_entity(), window, cx);
        let home = cx.new(|_| Home::default());
        cx.subscribe_in(
            &home,
            window,
            |this, _, event: &HomeEvent, window, cx| match event {
                HomeEvent::Open(path) => this.open(path.clone(), window, cx),
            },
        )
        .detach();
        cx.observe_global_in::<AppSettings>(window, |this, window, cx| this.on_settings(window, cx))
            .detach();
        cx.observe_window_appearance(window, |_, _, cx| {
            if settings(cx).appearance == Appearance::System {
                themes::apply(cx);
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            // Another window may have put its own menus there
            this.menus.clear();
            this.refresh_menus(window, cx);
        })
        .detach();
        // Removing the focused element would otherwise leave every shortcut without a receiver
        cx.on_focus_lost(window, |this, window, cx| this.focus_content(window, cx))
            .detach();
        let saved = settings(cx);
        let mut tabs: Vec<Tab> = saved.open_tabs.iter().cloned().map(Tab::new).collect();
        let active = Some(saved.active_tab).filter(|ix| *ix < tabs.len());
        if !paths.is_empty() {
            tabs.retain(|tab| !paths.contains(&tab.path));
        }
        let mut this = Self {
            tabs,
            active: None,
            closed: Vec::new(),
            home,
            menu_bar: (!cfg!(target_os = "macos")).then(|| Self::own_menu_bar(cx)),
            menus: Vec::new(),
            focus: cx.focus_handle(),
            labels: (gitxium_i18n::current_language(), settings(cx).simple),
            keymap: (settings(cx).keymap.clone(), settings(cx).space),
        };
        this.focus.focus(window, cx);
        if paths.is_empty()
            && let Some(active) = active
        {
            this.activate(active, window, cx);
        }
        for path in paths {
            this.open(path, window, cx);
        }
        this.refresh_menus(window, cx);
        shortcuts::explain_space(window, cx);
        this.check_git(window, cx);
        this
    }

    /// A missing or old Git otherwise shows up later as a confusing failure of something else.
    fn check_git(&self, window: &mut Window, cx: &mut Context<Self>) {
        let checked = cx.background_spawn(async { gitxium_core::runner::check_git() });
        cx.spawn_in(window, async move |_, cx| {
            if let Err(error) = checked.await {
                let _ = cx.update(|window, cx| dialogs::show_error(error, window, cx));
            }
        })
        .detach();
    }

    pub fn workspace(&self) -> Option<Entity<Workspace>> {
        self.active_workspace().cloned()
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
            repo: self.active_state(cx),
            settings: settings(cx),
            tabs: self.tabs.len(),
            closed_tabs: self.closed.len(),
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
        let keymap = (settings(cx).keymap.clone(), settings(cx).space);
        if self.keymap != keymap {
            self.keymap = keymap;
            // Shortcuts are copied into the native items
            self.menus.clear();
        }
        self.refresh_menus(window, cx);
        cx.notify();
    }

    // ---- Tabs ----

    /// Opens the repository containing a path, or offers to start one there.
    pub fn open(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let opening = path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { Repository::open(&opening) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(repo) => this.add(repo, window, cx),
                Err(error) => match open_failure(error) {
                    Some(error) => dialogs::show_error(error, window, cx),
                    None => this.offer_init(path, window, cx),
                },
            });
        })
        .detach();
    }

    fn add(&mut self, repo: Repository, window: &mut Window, cx: &mut Context<Self>) {
        let path = repo.root().to_path_buf();
        let known = self.tabs.iter().position(|tab| tab.path == path);
        let ix = known.unwrap_or_else(|| {
            self.tabs.push(Tab::new(path));
            self.tabs.len() - 1
        });
        if !matches!(self.tabs[ix].content, Content::Ready(_)) {
            self.install(ix, repo, window, cx);
        }
        self.activate(ix, window, cx);
    }

    fn install(&mut self, ix: usize, repo: Repository, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = cx.new(|cx| Workspace::new(repo, window, cx));
        let state = workspace.read(cx).state.clone();
        let target = workspace.downgrade();
        let subscriptions = vec![
            cx.subscribe_in(
                &state,
                window,
                move |_, state, event: &RepoEvent, window, cx| match event {
                    RepoEvent::Finished(completion) => {
                        notices::notify_finished(state, &target, completion, window, cx)
                    }
                    RepoEvent::External(entry) => notices::notify_external(entry, window, cx),
                    _ => {}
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
        if matches!(tab.content, Content::Idle | Content::Failed(_)) {
            tab.content = Content::Opening;
            let path = tab.path.clone();
            cx.spawn_in(window, async move |this, cx| {
                let opening = path.clone();
                let result = cx
                    .background_spawn(async move { Repository::open(&opening) })
                    .await;
                let _ = this.update_in(cx, |this, window, cx| {
                    // Tabs may have been closed or moved while Git was running
                    let Some(ix) = this.tabs.iter().position(|tab| tab.path == path) else {
                        return;
                    };
                    match result {
                        Ok(repo) => this.install(ix, repo, window, cx),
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
        self.save_tabs(cx);
        self.refresh_menus(window, cx);
        cx.notify();
    }

    pub fn close_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.active {
            Some(ix) => self.close_tab(ix, window, cx),
            None => window.remove_window(),
        }
    }

    pub fn close_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.tabs.iter().position(|tab| tab.path == path) {
            self.close_tab(ix, window, cx);
        }
    }

    pub fn close_others(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.iter().any(|tab| tab.path == path) {
            let (kept, closed) = std::mem::take(&mut self.tabs)
                .into_iter()
                .partition(|tab| tab.path == path);
            self.tabs = kept;
            closed.into_iter().for_each(|tab| self.remember_closed(tab.path));
            self.activate(0, window, cx);
        }
    }

    /// What a command acts on when it is not started from a menu. `None` when nothing is selected.
    pub fn selection(&self, kind: Kind, window: &Window, cx: &App) -> Option<Object> {
        if kind == Kind::Project {
            return Some(Object::Project(self.tabs.get(self.active?)?.path.clone()));
        }
        self.active_workspace()?.read(cx).selection(kind, window, cx)
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(ix);
        self.remember_closed(tab.path);
        let next = self.active.and_then(|active| {
            let active = if active > ix { active - 1 } else { active };
            Some(active.min(self.tabs.len().checked_sub(1)?))
        });
        match next {
            Some(next) => self.activate(next, window, cx),
            None => self.show_home(window, cx),
        }
    }

    fn remember_closed(&mut self, path: PathBuf) {
        self.closed.retain(|closed| *closed != path);
        self.closed.push(path);
        let extra = self.closed.len().saturating_sub(MAX_CLOSED);
        self.closed.drain(..extra);
    }

    pub fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = self.closed.pop() {
            self.open(path, window, cx);
        }
    }

    fn show_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active = None;
        self.focus.focus(window, cx);
        self.save_tabs(cx);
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

    fn save_tabs(&self, cx: &mut Context<Self>) {
        let paths = self.tabs.iter().map(|tab| tab.path.clone()).collect();
        // Out of range means the home page was showing
        let active = self.active.unwrap_or(usize::MAX);
        update_settings(cx, |settings| {
            settings.open_tabs = paths;
            settings.active_tab = active;
        });
    }

    // ---- Creating repositories ----

    fn offer_init(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let owner = cx.entity().downgrade();
        let name = path
            .file_name()
            .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
        let text: SharedString = t!("app.create.offer", name = name).into();
        window.open_alert_dialog(cx, move |alert, window, _| {
            let (owner, path) = (owner.clone(), path.clone());
            alert
                .confirm()
                .width(rems(28.).to_pixels(window.rem_size()))
                .title(t!("app.create.offer_title"))
                .child(div().text_sm().child(text.clone()))
                .ok_text(t!("app.create.start"))
                .cancel_text(t!("app.common.cancel"))
                .on_ok(move |_, window, cx| {
                    let _ = owner.update(cx, |this, cx| this.init(path.clone(), window, cx));
                    true
                })
        });
    }

    fn init(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx.background_spawn(async move { Repository::init(&path) }).await;
            let _ = this.update_in(cx, |this, window, cx| match result {
                Ok(repo) => this.add(repo, window, cx),
                Err(error) => dialogs::show_error(error, window, cx),
            });
        })
        .detach();
    }

    pub fn choose_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.home
            .update(cx, |_, cx| choose_folder(t!("app.home.open"), window, cx));
    }

    pub fn clone_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Progress is shown on the home page
        self.show_home(window, cx);
        self.home.update(cx, |home, cx| home.clone_repository(window, cx));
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

    fn render_tab(&self, ix: usize, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let active = self.active == Some(ix);
        let target = Target::outside(Object::Project(tab.path.clone()));
        let count = self.tabs.len();
        let tooltip: SharedString = tab.path.display().to_string().into();
        let dirty = match &tab.content {
            Content::Ready(workspace) => workspace.read(cx).state.read(cx).change_count() > 0,
            _ => false,
        };
        h_flex()
            .id(("tab", ix))
            .test_support()
            .role(gpui_kit::Role::Tab)
            .aria_label(tab.name())
            .aria_selected(active)
            .h_7()
            .min_w(rems(4.))
            .max_w(rems(14.))
            .pl_3()
            .pr_1()
            .gap_1()
            .rounded(theme.radius)
            .text_sm()
            .map(|this| {
                if active {
                    this.bg(theme.background).border_1().border_color(theme.border)
                } else {
                    this.text_color(theme.muted_foreground)
                        .hover(|this| this.bg(theme.list_hover))
                }
            })
            .child(div().min_w_0().truncate().child(tab.name()))
            .when(dirty, |this| {
                this.child(div().size_1p5().flex_none().rounded_full().bg(theme.primary))
            })
            .child(
                common::icon_button("close-tab", IconName::Close, t!("app.command.close_tab"))
                    .xsmall()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_tab(ix, window, cx);
                    })),
            )
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| this.activate(ix, window, cx)))
            .context_menu(move |menu, _, cx| {
                let scene = Scene {
                    tabs: count,
                    ..Scene::of(None, cx)
                };
                [
                    &registry::REVEAL_PROJECT,
                    &registry::COPY_PROJECT_PATH,
                    &registry::CLOSE_PROJECT,
                    &registry::CLOSE_OTHERS,
                ]
                .into_iter()
                .fold(menu, |menu, command| {
                    menu.item(actions::item_in(command, &target, &scene))
                })
            })
            .into_any_element()
    }

    fn render_title_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs: Vec<_> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(ix, tab)| self.render_tab(ix, tab, cx))
            .collect();
        let simple = settings(cx).simple;
        TitleBar::new()
            .h_10()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .children(self.menu_bar.clone())
                    .child(
                        h_flex()
                            .id("tabs")
                            .min_w_0()
                            .gap_1()
                            .role(gpui_kit::Role::TabList)
                            // Pressing a tab must not start moving the window
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .children(tabs)
                            .child(
                                common::icon_button("new-tab", IconName::Plus, t!("app.nav.home"))
                                    .on_click(cx.listener(|this, _, window, cx| this.show_home(window, cx))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_none()
                    .px_2()
                    .gap_1()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        common::icon_button("palette", IconName::Search, t!("app.command.palette"))
                            .on_click(|_, window, cx| actions::perform(&registry::PALETTE, None, window, cx)),
                    )
                    .child(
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
                    )
                    .child(
                        common::icon_button("settings", IconName::Settings, t!("app.command.settings"))
                            .on_click(|_, window, cx| {
                                actions::perform(&registry::SETTINGS, None, window, cx)
                            }),
                    ),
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

fn is_repository_root(path: &Path) -> bool {
    path.join(".git").exists()
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content(window, cx);
        let root = v_flex()
            .id("shell")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .key_context(APP_CONTEXT)
            .capture_key_up(|_, _, cx| actions::keymap::released(cx))
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground);
        let root = actions::attach(root);
        let root = match self.active_workspace() {
            Some(workspace) => Workspace::attach(workspace, root),
            None => root,
        };
        root.child(self.render_title_bar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}
