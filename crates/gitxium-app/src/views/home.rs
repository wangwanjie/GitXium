//! Shown without an open repository: open, clone, create, and the repositories as the user arranged them.

mod list;
mod scan;
mod sourcetree;
mod update;

use std::{path::PathBuf, rc::Rc};

use gitxium_core::{
    ErrorCode, GitError,
    cloning::CloneOptions,
    hosting::{Account, GitLogin},
    remote::Progress as CloneProgress,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, ExternalPaths, FocusHandle,
    InteractiveElement as _, IntoElement, ListAlignment, ListState, MouseButton, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        input::{InputEvent, InputState},
        progress::Progress,
        scroll::Scrollbar,
        v_flex,
    },
    div, px,
};

use super::{clone_form, list::RowAnchor, selection::Selection};
use crate::{
    actions::{perform, registry},
    closing::Work,
    commands::pick_folder,
    dialogs,
    icons::IconName,
    overview::{self, Overviews},
    settings::AppSettings,
};

/// Laid out beyond the window, so that the row the keyboard goes to next is known.
const OVERDRAW: f32 = 200.;

pub enum HomeEvent {
    Open(PathBuf),
    /// Other repositories are selected than before.
    Selected,
}

struct Cloning {
    name: String,
    progress: Option<CloneProgress>,
    cancel: Cancel,
    _task: Task<()>,
}

pub struct Home {
    cloning: Option<Cloning>,
    filter: Entity<InputState>,
    overviews: Entity<Overviews>,
    updating: update::Updating,
    selected: Selection<list::Place>,
    focus: FocusHandle,
    anchor: RowAnchor,
    lines: Rc<[list::Line]>,
    /// Those of the lines that can be selected.
    places: Vec<list::Place>,
    /// The selected repositories, each once, in the order they are shown.
    selected_paths: Rc<[PathBuf]>,
    scroll: ListState,
}

impl EventEmitter<HomeEvent> for Home {}

impl Home {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(t!("desktop.home.filter")));
        cx.subscribe(&filter, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.rebuild(cx),
            InputEvent::PressEnter { .. } => this.open_found(cx),
            _ => {}
        })
        .detach();
        // Repositories are arranged, taken off the page or hidden in a closed group
        cx.observe_global::<AppSettings>(|this, cx| {
            this.rebuild(cx);
        })
        .detach();
        let overviews = overview::shared(cx);
        cx.observe(&overviews, |_, _, cx| cx.notify()).detach();
        let mut this = Self {
            cloning: None,
            filter,
            overviews,
            updating: update::Updating::default(),
            selected: Selection::default(),
            focus: cx.focus_handle().tab_stop(true),
            anchor: RowAnchor::default(),
            lines: Rc::from([]),
            places: Vec::new(),
            selected_paths: Rc::from([]),
            scroll: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
        };
        this.rebuild(cx);
        this
    }

    pub fn at_stake(&self) -> Vec<Work> {
        let cloning = self.cloning.as_ref().map(|cloning| {
            let cancel = cloning.cancel.clone();
            Work::running(
                t!("app.clone.running", name = cloning.name),
                Some(Rc::new(move |_| cancel.cancel())),
            )
        });
        cloning.into_iter().chain(self.updating.at_stake()).collect()
    }

    pub fn is_cloning(&self) -> bool {
        self.cloning.is_some()
    }

    /// Asks for the address, then for the folder to put the copy into.
    pub fn clone_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cloning.is_some() {
            return;
        }
        let owner = cx.entity().downgrade();
        clone_form::open(window, cx, move |url, options, window, cx| {
            let owner = owner.clone();
            window
                .spawn(cx, async move |cx| {
                    let Some(folder) = pick_folder(t!("app.clone.choose_folder"), cx).await else {
                        return;
                    };
                    let _ = owner.update_in(cx, |this, window, cx| {
                        this.start_clone(url, folder, options, None, window, cx)
                    });
                })
                .detach();
        });
    }

    /// Clones what was picked from the repositories of an account; only the folder is asked for.
    pub fn clone_from(&mut self, url: String, account: Account, window: &mut Window, cx: &mut Context<Self>) {
        if self.cloning.is_some() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            let Some(folder) = pick_folder(t!("app.clone.choose_folder"), cx).await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| {
                this.start_clone(url, folder, CloneOptions::default(), Some(account), window, cx);
            });
        })
        .detach();
    }

    fn start_clone(
        &mut self,
        url: String,
        folder: PathBuf,
        options: CloneOptions,
        account: Option<Account>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = repository_name(&url);
        let path = folder.join(&name);
        let cancel = Cancel::new();
        let (sender, mut receiver) = futures::channel::mpsc::unbounded::<CloneProgress>();
        let (stop, target) = (cancel.clone(), path.clone());
        let work = cx.background_spawn(async move {
            let login = match &account {
                Some(account) => Some(GitLogin::new(account, account.token(crate::hosting::keys())?)),
                None => None,
            };
            gitxium_core::remote::clone_as(&url, &target, &options, login.as_ref(), &stop, &mut |progress| {
                let _ = sender.unbounded_send(progress);
            })
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt as _;
            while let Some(mut progress) = receiver.next().await {
                // Only the newest of a burst is worth drawing
                while let Ok(newer) = receiver.try_recv() {
                    progress = newer;
                }
                let _ = this.update(cx, |this, cx| {
                    if let Some(cloning) = &mut this.cloning {
                        cloning.progress = Some(progress);
                        cx.notify();
                    }
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(60))
                    .await;
            }
            let result = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.cloning = None;
                cx.notify();
                match result {
                    Ok(repo) => cx.emit(HomeEvent::Open(repo.root().to_path_buf())),
                    Err(error) if error.code == ErrorCode::Cancelled => {}
                    Err(error) => dialogs::show_error(error, window, cx),
                }
            });
        });
        self.cloning = Some(Cloning {
            name,
            progress: None,
            cancel,
            _task: task,
        });
        cx.notify();
    }

    fn render_cloning(&self, cloning: &Cloning, cx: &mut Context<Self>) -> AnyElement {
        let percent = cloning.progress.as_ref().and_then(|progress| progress.percent);
        let stage = cloning
            .progress
            .as_ref()
            .map(|progress| progress.stage.clone())
            .unwrap_or_default();
        let title = t!("app.clone.running", name = cloning.name);
        v_flex()
            .p_4()
            .gap_3()
            .rounded(cx.theme().radius_lg)
            .border_1()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .gap_3()
                    .child(div().flex_1().min_w_0().font_medium().child(title.clone()))
                    .child(
                        Button::new("cancel-clone")
                            .small()
                            .label(t!("app.common.cancel"))
                            .on_click(cx.listener(|this, _, _, _| {
                                if let Some(cloning) = &this.cloning {
                                    cloning.cancel.cancel();
                                }
                            })),
                    ),
            )
            .child(
                Progress::new("clone-progress")
                    .loading(percent.is_none())
                    .value(percent.map_or(0., f32::from))
                    .accessibility_label(title),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(stage),
            )
            .into_any_element()
    }
}

/// Opens a folder chosen by the user; the caller decides what to do when it is not a repository yet.
pub fn choose_folder(title: String, window: &mut Window, cx: &mut Context<Home>) {
    cx.spawn_in(window, async move |this, cx| {
        if let Some(path) = pick_folder(title, cx).await {
            let _ = this.update(cx, |_, cx| cx.emit(HomeEvent::Open(path)));
        }
    })
    .detach();
}

/// Folder name Git itself would choose for an address.
fn repository_name(url: &str) -> String {
    let trimmed = url.trim_end_matches('/').trim_end_matches(".git");
    let name = trimmed.rsplit(['/', ':', '\\']).next().unwrap_or_default();
    if name.is_empty() || name == "." || name == ".." {
        "repository".into()
    } else {
        name.into()
    }
}

/// `~/Projects/app`, which is shorter and does not repeat the account name.
fn home_relative(path: &std::path::Path) -> SharedString {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    match home.and_then(|home| {
        path.strip_prefix(home)
            .ok()
            .map(|rest| rest.display().to_string())
    }) {
        Some(rest) => format!("~{}{rest}", std::path::MAIN_SEPARATOR).into(),
        None => path.display().to_string().into(),
    }
}

fn card(
    id: &'static str,
    icon: IconName,
    title: String,
    text: String,
    cx: &App,
    on_click: impl Fn(&mut Window, &mut App) + 'static,
) -> AnyElement {
    let theme = cx.theme();
    v_flex()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::Button)
        .aria_label(title.clone())
        .flex_1()
        .min_w_0()
        .p_4()
        .gap_2()
        .rounded(theme.radius_lg)
        .border_1()
        .border_color(theme.border)
        .hover(|this| this.bg(theme.list_hover).border_color(theme.primary))
        .child(Icon::new(icon).size_6().text_color(theme.primary))
        .child(div().pt_1().font_medium().child(title))
        .child(div().text_sm().text_color(theme.muted_foreground).child(text))
        .on_click(move |_, window, cx| on_click(window, cx))
        .into_any_element()
}

/// Localized reason a folder could not be opened, or `None` when it just is not a repository yet.
pub fn open_failure(error: GitError) -> Option<GitError> {
    Some(error).filter(|error| error.code != ErrorCode::NotARepository)
}

impl Home {
    /// What is above the repositories.
    fn render_top(&self, cx: &mut Context<Self>) -> AnyElement {
        let cloning = self
            .cloning
            .as_ref()
            .map(|cloning| self.render_cloning(cloning, cx));
        let filter = self.render_filter(cx);
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_2xl().font_semibold().child(t!("app.home.title")))
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .child(t!("app.home.subtitle")),
                    ),
            )
            .child(
                h_flex()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .items_stretch()
                    .gap_3()
                    .child(card(
                        "home-open",
                        IconName::FolderOpen,
                        t!("app.home.open"),
                        t!("app.home.open_hint"),
                        cx,
                        |window, cx| perform(&registry::OPEN, None, window, cx),
                    ))
                    .child(card(
                        "home-clone",
                        IconName::CloudDownload,
                        t!("app.home.clone"),
                        t!("app.home.clone_hint"),
                        cx,
                        |window, cx| perform(&registry::CLONE, None, window, cx),
                    ))
                    .child(card(
                        "home-create",
                        IconName::FolderPlus,
                        t!("app.home.create"),
                        t!("app.home.create_hint"),
                        cx,
                        |window, cx| perform(&registry::CREATE, None, window, cx),
                    )),
            )
            .child(
                h_flex()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .gap_2()
                    .child(
                        Button::new("home-guide")
                            .small()
                            .icon(Icon::new(IconName::BookOpen))
                            .label(registry::GUIDE.label())
                            .on_click(|_, window, cx| perform(&registry::GUIDE, None, window, cx)),
                    )
                    .child(
                        Button::new("home-accounts")
                            .small()
                            .label(t!("hosting.home"))
                            .on_click(|_, window, cx| perform(&registry::ACCOUNTS, None, window, cx)),
                    ),
            )
            .children(cloning)
            .child(filter)
            .into_any_element()
    }
}

impl Render for Home {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.anchor.clear();
        let lines = self.render_lines(cx);
        let theme = cx.theme();
        let highlight = theme.primary.opacity(0.08);
        div()
            .id("home")
            .test_support()
            .relative()
            .size_full()
            .bg(theme.background)
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(highlight))
            .on_drop(cx.listener(|_, paths: &ExternalPaths, _, cx| {
                for path in paths.paths() {
                    cx.emit(HomeEvent::Open(path.clone()));
                }
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus.focus(window, cx);
                this.clear_selection(cx);
            }))
            .child(lines)
            .child(Scrollbar::vertical(&self.scroll))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_follow_the_address() {
        assert_eq!(repository_name("https://example.com/team/app.git"), "app");
        assert_eq!(repository_name("git@example.com:app.git/"), "app");
        assert_eq!(repository_name(".."), "repository");
    }
}
