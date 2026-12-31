//! Shown without an open repository: open, clone, create, and the repositories as the user arranged them.

mod drop;
mod list;
mod recap;
mod scan;
mod sourcetree;
mod update;

use std::{ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use gitxium_core::{
    ErrorCode, GitError,
    cloning::CloneOptions,
    hosting::{Account, GitLogin},
    model::Oid,
    remote::Progress as CloneProgress,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, ListAlignment, ListState, MouseButton, ParentElement as _, Pixels, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Selectable as _, Sizable as _, StyledExt as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::{InputEvent, InputState},
        progress::Progress,
        resizable::{h_resizable, resizable_panel},
        v_flex,
    },
    div, px, rems,
};

#[cfg(test)]
pub use recap::Clock;
pub use recap::labels;

use super::{
    clone_form, common::Split, glide::Glide, list::RowAnchor, selection::Selection, unfold::Entrance,
};
use crate::{
    actions::{
        UndoOperation, perform,
        registry::{self, Command},
    },
    closing::Work,
    commands::{self, pick_folder},
    dialogs,
    icons::IconName,
    overview::{self, Families, Overviews},
    settings::AppSettings,
    surface,
};

/// Of the column on the left until the user drags its edge, in the size of the text.
const SIDE_WIDTH: f32 = 15.;
/// How far its edge can be dragged. The widest column and the narrowest list fit into the smallest window together.
const SIDE_RANGE: Range<Pixels> = px(170.)..px(300.);
const LIST_LEAST: Pixels = px(580.);
/// Laid out beyond the window, so that the row the keyboard goes to next is known.
const OVERDRAW: f32 = 200.;

pub enum HomeEvent {
    Open(PathBuf),
    /// The repository with this commit in view.
    OpenCommit(PathBuf, Oid),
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
    /// Takes the place of the list while it is open.
    recap: Option<Entity<recap::RecapPage>>,
    selected: Selection<list::Place>,
    focus: FocusHandle,
    anchor: RowAnchor,
    lines: Rc<[list::Line]>,
    /// Those of the lines that can be selected.
    places: Vec<list::Place>,
    /// The selected repositories, each once, in the order they are shown.
    selected_paths: Rc<[PathBuf]>,
    /// The same without those that are only listed as worktrees of another one.
    selected_repositories: Rc<[PathBuf]>,
    /// How many repositories are listed, each once and without their worktrees.
    count: usize,
    /// What Enter in the filter opens.
    found: Option<PathBuf>,
    /// The worktrees as of the last time the lines were worked out.
    families: Arc<Families>,
    glide: Glide,
    /// Something was opened, so the lines that are new with it come in smoothly.
    opening: bool,
    entrance: Entrance,
    scroll: ListState,
    /// Something is held over the page.
    dragging: Option<drop::Dragging>,
}

impl EventEmitter<HomeEvent> for Home {}

impl Home {
    pub fn new(filter: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("desktop.home.filter"))
                .default_value(filter)
        });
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
        cx.observe(&overviews, |this, overviews, cx| {
            if Arc::ptr_eq(&this.families, overviews.read(cx).families()) {
                cx.notify();
            } else {
                this.rebuild(cx);
            }
        })
        .detach();
        let mut this = Self {
            cloning: None,
            filter,
            overviews,
            updating: update::Updating::default(),
            recap: None,
            selected: Selection::default(),
            focus: cx.focus_handle().tab_stop(true),
            anchor: RowAnchor::default(),
            lines: Rc::from([]),
            places: Vec::new(),
            selected_paths: Rc::from([]),
            selected_repositories: Rc::from([]),
            count: 0,
            found: None,
            families: Arc::default(),
            glide: Glide::default(),
            opening: false,
            entrance: Entrance::default(),
            scroll: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            dragging: None,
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

    /// What the repositories are searched for.
    pub fn filter(&self, cx: &App) -> String {
        self.filter.read(cx).value().to_string()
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
        // Its progress is shown above the list
        self.close_recap(window, cx);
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

/// Localized reason a folder could not be opened, or `None` when it just is not a repository yet.
pub fn open_failure(error: GitError) -> Option<GitError> {
    Some(error).filter(|error| error.code != ErrorCode::NotARepository)
}

/// An entry of the column on the left.
fn side_button(id: &'static str, icon: IconName, label: String, command: &'static Command) -> Button {
    Button::new(id)
        .ghost()
        .w_full()
        .icon(Icon::new(icon))
        .accessibility_label(label.clone())
        // A label of the button itself would be in its middle
        .child(div().flex_1().min_w_0().truncate().child(label))
        .on_click(move |_, window, cx| perform(command, None, window, cx))
}

fn side_group(title: String, buttons: impl IntoIterator<Item = Button>, cx: &App) -> AnyElement {
    v_flex()
        // Only the empty space of the page clears the selection
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .gap_0p5()
        .child(
            div()
                .px_2p5()
                .pb_1()
                .text_xs()
                .font_medium()
                .text_color(cx.theme().muted_foreground)
                .child(title),
        )
        .children(buttons)
        .into_any_element()
}

impl Home {
    /// Everything that adds repositories or arranges them, so that the rest of the page belongs to the list.
    fn render_side(&self, cx: &App) -> AnyElement {
        let start = [
            side_button(
                "home-open",
                IconName::FolderOpen,
                t!("app.home.open"),
                &registry::OPEN,
            )
            .tooltip(t!("app.home.open_hint")),
            side_button(
                "home-clone",
                IconName::CloudDownload,
                t!("app.home.clone"),
                &registry::CLONE,
            )
            .tooltip(t!("app.home.clone_hint")),
            side_button(
                "home-accounts",
                IconName::User,
                t!("hosting.home"),
                &registry::ACCOUNTS,
            ),
            side_button(
                "home-create",
                IconName::Plus,
                t!("app.home.create"),
                &registry::CREATE,
            )
            .tooltip(t!("app.home.create_hint")),
        ];
        let arrange = [
            side_button(
                "home-new-group",
                IconName::FolderPlus,
                t!("desktop.home.new_group_short"),
                &registry::NEW_GROUP,
            ),
            side_button(
                "home-scan",
                IconName::FolderSearch,
                t!("desktop.home.scan_short"),
                &registry::SCAN_FOLDER,
            ),
        ];
        let report = side_button(
            "home-recap",
            IconName::ClipboardList,
            t!("recap.title"),
            &registry::RECAP,
        )
        .selected(self.recap.is_some())
        .tooltip(t!("recap.side_hint"));
        v_flex()
            .id("home-side")
            .test_support()
            .size_full()
            .overflow_y_scroll()
            .p_3()
            .gap_5()
            .child(side_group(t!("desktop.home.start"), start, cx))
            .child(side_group(t!("desktop.home.arrange"), arrange, cx))
            .child(side_group(t!("recap.side"), [report], cx))
            .child(div().flex_1())
            .child(
                div()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(side_button(
                        "home-guide",
                        IconName::BookOpen,
                        registry::GUIDE.label(),
                        &registry::GUIDE,
                    )),
            )
            .into_any_element()
    }
}

impl Render for Home {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.anchor.clear();
        let side = self.render_side(cx);
        let side_width = Split::Home.size(rems(SIDE_WIDTH).to_pixels(window.rem_size()), cx);
        let cloning = self
            .cloning
            .as_ref()
            .map(|cloning| self.render_cloning(cloning, cx));
        let list = match &self.recap {
            Some(recap) => recap.clone().into_any_element(),
            None => self.render_list(cloning, cx),
        };
        let root = div().id("home").test_support();
        Self::attach_drop(root, cx)
            .relative()
            .size_full()
            // The entry of the repository menu and its key. Here they are about the list, as no repository is open
            .on_action(|_: &UndoOperation, window, cx| {
                if !commands::restore_projects(window, cx) {
                    cx.propagate();
                }
            })
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus.focus(window, cx);
                this.clear_selection(cx);
            }))
            .child(
                h_resizable("home-split")
                    .with_handle_appearance(surface::seam())
                    .on_resize(Split::Home.keep())
                    .child(
                        resizable_panel()
                            .size(side_width)
                            .size_range(SIDE_RANGE)
                            // A larger window is room for the list, not for the buttons
                            .fixed()
                            .child(side),
                    )
                    .child(
                        resizable_panel().size_range(LIST_LEAST..px(10_000.)).child(
                            div()
                                .size_full()
                                .pr_2()
                                .pb_2()
                                .child(surface::sheet(cx).child(list)),
                        ),
                    ),
            )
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
