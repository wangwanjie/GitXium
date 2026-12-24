//! The window: repository tabs, the home page, global commands and notifications.

use std::path::{Path, PathBuf};

use gitxium_core::{GitError, Repository, model::JournalEntry};
use gitxium_i18n::{action_name, t};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, TitleBar, WindowExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        menu::AppMenuBar,
        notification::Notification,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use crate::{
    actions::*,
    commands, dialogs, format,
    icons::IconName,
    settings::{AppSettings, Appearance, settings, update_settings},
    state::{Completion, RepoEvent, RepoState},
    themes,
    views::{
        common,
        home::{Home, HomeEvent, choose_folder, open_failure},
        journal::actor_name,
        palette, settings_dialog, toolbar,
        workspace::{Workspace, WorkspaceEvent},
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

/// Marks success notices, so a new one replaces the previous instead of piling up.
struct SuccessNotice;
struct ExternalNotice;

pub struct Shell {
    tabs: Vec<Tab>,
    /// `None` shows the home page.
    active: Option<usize>,
    home: Entity<Home>,
    /// Drawn in the window only where the system has no global menu bar.
    menu_bar: Option<Entity<AppMenuBar>>,
    focus: FocusHandle,
    /// Texts were last set for this language and mode.
    labels: (gitxium_i18n::Language, bool),
}

impl Shell {
    /// `paths` were given on the command line and take precedence over the tabs of the last session.
    pub fn new(paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<Self>) -> Self {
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
            home,
            menu_bar: (!cfg!(target_os = "macos")).then(|| AppMenuBar::new(cx)),
            focus: cx.focus_handle(),
            labels: (gitxium_i18n::current_language(), settings(cx).simple),
        };
        this.focus.focus(window, cx);
        if paths.is_empty() {
            if let Some(active) = active {
                this.activate(active, window, cx);
            }
        }
        for path in paths {
            this.open(path, window, cx);
        }
        this
    }

    #[cfg(test)]
    pub fn workspace(&self) -> Option<Entity<Workspace>> {
        self.active_workspace().cloned()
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
                menu_bar.update(cx, |menu_bar, cx| menu_bar.reload(cx));
            }
            window.refresh();
            // The views of the other mode are gone from the screen, and the focus with them
            self.focus_content(window, cx);
        }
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
        let subscriptions = vec![
            cx.subscribe_in(
                &state,
                window,
                |_, state, event: &RepoEvent, window, cx| match event {
                    RepoEvent::Finished(completion) => notify_finished(state, completion, window, cx),
                    RepoEvent::External(entry) => notify_external(entry, window, cx),
                    _ => {}
                },
            ),
            cx.subscribe_in(
                &workspace,
                window,
                |this, _, event: &WorkspaceEvent, window, cx| match event {
                    WorkspaceEvent::OpenPath(path) => this.open(path.clone(), window, cx),
                },
            ),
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
                    cx.notify();
                });
            })
            .detach();
        }
        self.focus_content(window, cx);
        self.save_tabs(cx);
        cx.notify();
    }

    fn close_tab(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.tabs.len() {
            return;
        }
        self.tabs.remove(ix);
        let next = self.active.and_then(|active| {
            let active = if active > ix { active - 1 } else { active };
            Some(active.min(self.tabs.len().checked_sub(1)?))
        });
        match next {
            Some(next) => self.activate(next, window, cx),
            None => self.show_home(window, cx),
        }
    }

    fn show_home(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.active = None;
        self.focus.focus(window, cx);
        self.save_tabs(cx);
        cx.notify();
    }

    fn step_tab(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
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

    /// An existing repository in the chosen folder is opened instead of being initialized again.
    fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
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

    fn open_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let owner = cx.entity().downgrade();
        let repo = self
            .active_workspace()
            .map(|workspace| workspace.read(cx).state.clone());
        palette::open(repo, window, cx, move |path, window, cx| {
            let _ = owner.update(cx, |this, cx| this.open(path, window, cx));
        });
    }

    // ---- Rendering ----

    fn render_tab(&self, ix: usize, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let active = self.active == Some(ix);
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
                            .on_click(cx.listener(|this, _, window, cx| this.open_palette(window, cx))),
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
                            .on_click(|_, _, cx| toggle_mode(cx)),
                    )
                    .child(
                        common::icon_button("settings", IconName::Settings, t!("app.command.settings"))
                            .on_click(|_, window, cx| settings_dialog::open(window, cx)),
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

fn toggle_mode(cx: &mut App) {
    update_settings(cx, |settings| settings.simple = !settings.simple);
}

fn toggle_appearance(cx: &mut App) {
    let dark = cx.theme().mode.is_dark();
    update_settings(cx, |settings| {
        settings.appearance = if dark { Appearance::Light } else { Appearance::Dark };
    });
}

/// Reports how an operation ended, with "undo" or the details one click away.
fn notify_finished(state: &Entity<RepoState>, completion: &Completion, window: &mut Window, cx: &mut App) {
    let name = toolbar::op_name(completion.op.name);
    if let Some(error) = completion.error.clone() {
        if error.code == gitxium_core::ErrorCode::Cancelled {
            return;
        }
        let title = t!("app.notice.failed", name = name);
        let message = format!("{}\n{}", format::error_title(&error), format::error_hint(&error));
        window.push_notification(
            Notification::error(message)
                .title(title)
                .autohide(false)
                .action(move |_, _, _| {
                    let error = error.clone();
                    Button::new("error-details")
                        .small()
                        .label(t!("app.common.show_details"))
                        .on_click(move |_, window, cx| dialogs::show_error(error.clone(), window, cx))
                }),
            cx,
        );
        return;
    }
    if completion.op.quiet {
        return;
    }
    let repo = state.clone();
    let notice = Notification::success(t!("app.notice.done", name = name)).id::<SuccessNotice>();
    let undo = completion.op.name != "undo";
    let notice = if completion.op.undoable && completion.op.name != "checkpoint" {
        notice
            .action(move |_, _, cx| {
                let repo = repo.clone();
                Button::new("notice-undo")
                    .small()
                    .label(if undo {
                        t!("app.common.undo")
                    } else {
                        t!("app.common.redo")
                    })
                    .on_click(cx.listener(move |notice, _, window, cx| {
                        notice.dismiss(window, cx);
                        if undo {
                            commands::undo(&repo, cx);
                        } else {
                            commands::redo(&repo, cx);
                        }
                    }))
            })
            // An action normally pins a notice, but undo stays available in the toolbar
            .autohide(true)
    } else {
        notice
    };
    window.push_notification(notice, cx);
}

fn notify_external(entry: &JournalEntry, window: &mut Window, cx: &mut App) {
    let text = t!(
        "app.notice.external",
        actor = actor_name(entry.actor),
        action = action_name(&entry.action)
    );
    window.push_notification(Notification::info(text).id::<ExternalNotice>(), cx);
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
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .on_action(cx.listener(|this, _: &OpenRepository, window, cx| {
                this.home
                    .update(cx, |_, cx| choose_folder(t!("app.home.open"), window, cx));
            }))
            .on_action(cx.listener(|this, _: &CloneRepository, window, cx| {
                // Progress is shown on the home page
                this.show_home(window, cx);
                this.home.update(cx, |home, cx| home.clone_repository(window, cx));
            }))
            .on_action(cx.listener(|this, _: &CreateRepository, window, cx| this.create(window, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, window, cx| match this.active {
                Some(ix) => this.close_tab(ix, window, cx),
                None => window.remove_window(),
            }))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.step_tab(true, window, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, window, cx| this.step_tab(false, window, cx)))
            .on_action(cx.listener(|this, _: &CommandPalette, window, cx| this.open_palette(window, cx)))
            .on_action(|_: &OpenSettings, window, cx| settings_dialog::open(window, cx))
            .on_action(|_: &ToggleMode, _, cx| toggle_mode(cx))
            .on_action(|_: &ToggleAppearance, _, cx| toggle_appearance(cx));
        let root = match self.active_workspace() {
            Some(workspace) => Workspace::attach(workspace, root),
            None => root,
        };
        root.child(self.render_title_bar(cx))
            .child(div().flex_1().min_h_0().child(content))
    }
}
