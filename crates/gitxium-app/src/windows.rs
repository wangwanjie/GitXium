//! The open windows and which repository each of them shows. A worktree has one tab in the whole application, so that
//! there is one place where its draft, its questions and its running work belong.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Bounds, Entity, Global, Task, TaskExt as _, WeakEntity, Window,
    WindowBounds, WindowId, WindowOptions,
    component::{TitleBar, WindowExt as _, notification::Notification},
    point, px, size,
};

use crate::{
    closing::Work,
    session::{self, Place, WindowSession},
    settings::{AppSettings, settings},
    shell::Shell,
    state::RepoState,
    views::{guide, shortcuts},
};

pub const MIN_SIZE: gpui_kit::Size<gpui_kit::Pixels> = gpui_kit::Size {
    width: px(880.),
    height: px(560.),
};

/// How far a new window is moved from the one in front, so that both can be seen.
const STEP: f32 = 28.;

/// Where a tab goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Destination {
    /// Another window, with the number of tabs before it. Without one it goes to the end.
    Window(WindowId, Option<usize>),
    /// A window of its own, here or next to the one in front.
    New(Option<Place>),
}

/// Something to show once the repository it is about is in front.
pub type Show = Box<dyn FnOnce(&mut Window, &mut App)>;

/// A tab as other windows need to know it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShownTab {
    /// Tells worktrees apart whatever path they were opened by.
    pub key: PathBuf,
    pub path: PathBuf,
    pub pinned: bool,
}

pub struct OpenWindow {
    pub handle: AnyWindowHandle,
    pub title: String,
    pub tabs: Vec<ShownTab>,
    /// Tab name of the repository in front.
    front: Option<String>,
    /// Higher than for the windows that were in front before.
    turn: u64,
    shell: WeakEntity<Shell>,
}

impl OpenWindow {
    pub fn id(&self) -> WindowId {
        self.handle.window_id()
    }
}

/// What would be lost with a window.
type AtStake = Rc<dyn Fn(&App) -> Vec<Work>>;

/// A window that shows no repository but may hold work.
#[derive(Clone)]
pub struct ApartWindow {
    pub handle: AnyWindowHandle,
    pub at_stake: AtStake,
}

#[derive(Default)]
struct ApartWindows(Vec<ApartWindow>);

impl Global for ApartWindows {}

/// A window about a repository that is not its own, such as the one with the files of a version.
struct Guest {
    handle: AnyWindowHandle,
    repo: WeakEntity<RepoState>,
}

#[derive(Default)]
struct Guests(Vec<Guest>);

impl Global for Guests {}

#[derive(Default)]
pub struct Windows(Vec<OpenWindow>);

impl Global for Windows {}

pub fn init(cx: &mut App) {
    cx.set_global(Windows::default());
    cx.on_window_closed(|cx, id| {
        cx.global_mut::<Windows>().0.retain(|window| window.id() != id);
        let apart = &mut cx.default_global::<ApartWindows>().0;
        apart.retain(|window| window.handle.window_id() != id);
        let guests = &mut cx.default_global::<Guests>().0;
        guests.retain(|guest| guest.handle.window_id() != id);
        if all(cx).is_empty() {
            crate::actions::menus::install_empty(cx);
        }
    })
    .detach();
}

/// In the order they were opened.
pub fn all(cx: &App) -> &[OpenWindow] {
    cx.try_global::<Windows>().map_or(&[], |windows| &windows.0)
}

pub fn register(shell: WeakEntity<Shell>, window: &Window, cx: &mut App) {
    let handle = window.window_handle();
    cx.default_global::<Windows>().0.push(OpenWindow {
        handle,
        title: String::new(),
        tabs: Vec::new(),
        front: None,
        turn: 0,
        shell,
    });
}

/// Has a window of its own kind asked about before it is closed.
pub fn register_apart(window: &Window, at_stake: impl Fn(&App) -> Vec<Work> + 'static, cx: &mut App) {
    cx.default_global::<ApartWindows>().0.push(ApartWindow {
        handle: window.window_handle(),
        at_stake: Rc::new(at_stake),
    });
}

pub fn apart(cx: &App) -> &[ApartWindow] {
    cx.try_global::<ApartWindows>().map_or(&[], |windows| &windows.0)
}

pub fn shell_of(id: WindowId, cx: &App) -> Option<Entity<Shell>> {
    all(cx).iter().find(|window| window.id() == id)?.shell.upgrade()
}

/// The window has just come to the front.
pub fn note_active(id: WindowId, cx: &mut App) {
    let windows = &mut cx.default_global::<Windows>().0;
    let turn = windows.iter().map(|window| window.turn).max().unwrap_or(0) + 1;
    if let Some(window) = windows.iter_mut().find(|window| window.id() == id) {
        window.turn = turn;
    }
}

/// Windows as they cover each other. Where the system does not tell, the one in use comes first and then the others
/// as they were used last.
pub fn front_to_back(own: WindowId, cx: &App) -> Vec<(WindowId, AnyWindowHandle)> {
    if let Some(stack) = cx.window_stack().filter(|stack| !stack.is_empty()) {
        let known = |handle: &AnyWindowHandle| all(cx).iter().any(|window| window.handle == *handle);
        let stack = stack.into_iter().filter(known);
        return stack.map(|handle| (handle.window_id(), handle)).collect();
    }
    let mut windows: Vec<_> = all(cx).iter().collect();
    windows.sort_by_key(|window| (window.id() != own, std::cmp::Reverse(window.turn)));
    windows
        .into_iter()
        .map(|window| (window.id(), window.handle))
        .collect()
}

/// Not worth telling the other windows: it only names questions in this one.
pub fn publish_front(id: WindowId, name: Option<String>, cx: &mut App) {
    if all(cx)
        .iter()
        .any(|window| window.id() == id && window.front != name)
        && let Some(window) = cx
            .global_mut::<Windows>()
            .0
            .iter_mut()
            .find(|window| window.id() == id)
    {
        window.front = name;
    }
}

/// The title of a question about the repository in front, which it names when several are open.
pub fn question_title(title: String, window: &Window, cx: &App) -> String {
    let id = window.window_handle().window_id();
    let several = all(cx).iter().map(|window| window.tabs.len()).sum::<usize>() > 1;
    let front = all(cx)
        .iter()
        .find(|window| window.id() == id)
        .and_then(|window| window.front.as_ref());
    match front.filter(|_| several) {
        Some(name) => format!("{name}: {title}"),
        None => title,
    }
}

/// Tells the other windows what this one shows. Only a real change notifies them.
pub fn publish_tabs(id: WindowId, tabs: Vec<ShownTab>, cx: &mut App) {
    if all(cx)
        .iter()
        .any(|window| window.id() == id && window.tabs != tabs)
        && let Some(window) = cx
            .global_mut::<Windows>()
            .0
            .iter_mut()
            .find(|window| window.id() == id)
    {
        window.tabs = tabs;
    }
}

/// Returns whether the title is a new one.
pub fn publish_title(id: WindowId, title: &str, cx: &mut App) -> bool {
    let changed = all(cx)
        .iter()
        .any(|window| window.id() == id && window.title != title);
    if changed
        && let Some(window) = cx
            .global_mut::<Windows>()
            .0
            .iter_mut()
            .find(|window| window.id() == id)
    {
        window.title = title.to_owned();
    }
    changed
}

/// Identifies a worktree. Reads the disk, so never on the UI thread.
pub fn worktree_key(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_owned())
}

/// The tab another window has for this worktree. A tab that was not opened yet is only known by its path.
pub fn elsewhere(key: &Path, path: &Path, own: WindowId, cx: &App) -> Option<(WindowId, PathBuf)> {
    all(cx)
        .iter()
        .filter(|window| window.id() != own)
        .find_map(|window| {
            let tab = window
                .tabs
                .iter()
                .find(|tab| tab.key == key || tab.path == path)?;
            Some((window.id(), tab.key.clone()))
        })
}

/// Whether the folder name alone would not tell this repository from another open one.
pub fn is_ambiguous(path: &Path, cx: &App) -> bool {
    all(cx)
        .iter()
        .flat_map(|window| &window.tabs)
        .any(|tab| tab.path != path && tab.path.file_name() == path.file_name())
}

/// Titles that differ from each other, for choosing a window.
pub fn names(windows: &[OpenWindow]) -> Vec<(WindowId, String)> {
    let mut names: Vec<(WindowId, String)> = Vec::new();
    for window in windows {
        let mut name = window.title.clone();
        let mut number = 2;
        while names.iter().any(|(_, taken)| *taken == name) {
            name = format!("{} ({number})", window.title);
            number += 1;
        }
        names.push((window.id(), name));
    }
    names
}

/// Runs something in a window and its shell once nothing is being updated any more.
pub fn later(
    id: WindowId,
    cx: &mut App,
    run: impl FnOnce(&mut Shell, &mut Window, &mut gpui_kit::Context<Shell>) + 'static,
) {
    cx.defer(move |cx| {
        let Some(window) = all(cx).iter().find(|window| window.id() == id) else {
            return;
        };
        let (handle, Some(shell)) = (window.handle, window.shell.upgrade()) else {
            return;
        };
        let _ = handle.update(cx, |_, window, cx| {
            shell.update(cx, |shell, cx| run(shell, window, cx))
        });
    });
}

/// Set while Windows may still report the Alt key that `activate` caused.
#[derive(Default)]
struct Activated(Option<Instant>);

impl Global for Activated {}

/// Brings a window to the front. Windows only allows that after some input, so GPUI presses and releases Alt there,
/// which reads like the user reaching for the menu bar.
pub fn activate(window: &Window, cx: &mut App) {
    cx.default_global::<Activated>().0 = Some(Instant::now());
    window.activate_window();
}

/// Whether Alt was pressed by `activate` and not by the user. Counts for one press only.
pub fn takes_alt(cx: &mut App) -> bool {
    let activated = cx.default_global::<Activated>().0.take();
    activated.is_some_and(|at| at.elapsed() < Duration::from_secs(2))
}

/// Brings a window to the front, and in it the tab of a worktree.
pub fn bring_forward(id: WindowId, key: Option<PathBuf>, cx: &mut App) {
    later(id, cx, move |shell, window, cx| {
        activate(window, cx);
        if let Some(key) = key {
            shell.show_key(&key, window, cx);
        }
    });
}

// ---- Questions and notices of a repository ----

/// The window that shows a repository now. It may have moved since the work began.
fn owner(repo: &Entity<RepoState>, cx: &App) -> Option<WindowId> {
    let repo = repo.downgrade();
    all(cx)
        .iter()
        .find(|window| {
            let shell = window.shell.upgrade();
            shell.is_some_and(|shell| shell.read(cx).workspace_of(&repo, cx).is_some())
        })
        .map(OpenWindow::id)
}

/// Has questions and notices about a repository appear in this window while it is in use.
pub fn register_guest(window: &Window, repo: &Entity<RepoState>, cx: &mut App) {
    cx.default_global::<Guests>().0.push(Guest {
        handle: window.window_handle(),
        repo: repo.downgrade(),
    });
}

/// The window in use, if it is a guest of the repository. What was asked for there must not be answered behind it.
fn guest_in_use(repo: &Entity<RepoState>, cx: &App) -> Option<AnyWindowHandle> {
    let active = cx.active_window()?;
    let guests = &cx.try_global::<Guests>()?.0;
    guests
        .iter()
        .any(|guest| guest.handle == active && guest.repo.entity_id() == repo.entity_id())
        .then_some(active)
}

/// The window of a repository with its shell, for windows that belong to neither.
pub fn home_of(repo: &Entity<RepoState>, cx: &App) -> Option<(WindowId, Entity<Shell>)> {
    let id = owner(repo, cx)?;
    Some((id, shell_of(id, cx)?))
}

/// Runs in the window of a repository, whichever tab is in front there. Does nothing once its tab is closed.
pub fn in_window_of(
    repo: &Entity<RepoState>,
    cx: &mut App,
    run: impl FnOnce(&mut Window, &mut App) + 'static,
) {
    let repo = repo.clone();
    cx.defer(move |cx| {
        if let Some(id) = owner(&repo, cx) {
            // A dialog may reach for the shell, so it must not be in use
            later(id, cx, |_, window, cx| window.defer(cx, run));
        }
    });
}

/// Opens a dialog about a repository where that repository is shown. While another tab is in front the dialog waits,
/// because a question over the wrong repository would be answered for the wrong one.
pub fn present(repo: &Entity<RepoState>, cx: &mut App, show: impl FnOnce(&mut Window, &mut App) + 'static) {
    let repo = repo.clone();
    cx.defer(move |cx| {
        if let Some(guest) = guest_in_use(&repo, cx) {
            let _ = guest.update(cx, |_, window, cx| window.defer(cx, show));
        } else if let Some(id) = owner(&repo, cx) {
            later(id, cx, move |shell, window, cx| {
                shell.present(&repo.downgrade(), Box::new(show), window, cx);
            });
        }
    });
}

/// A notice about a repository. It names the repository unless that one is in front.
pub fn tell(repo: &Entity<RepoState>, notice: Notification, cx: &mut App) {
    let repo = repo.clone();
    cx.defer(move |cx| {
        if let Some(guest) = guest_in_use(&repo, cx) {
            let _ = guest.update(cx, |_, window, cx| window.push_notification(notice, cx));
        } else if let Some(id) = owner(&repo, cx) {
            later(id, cx, move |shell, window, cx| {
                let notice = match shell.background_name(&repo.downgrade(), cx) {
                    Some(name) => notice.title(name),
                    None => notice,
                };
                window.push_notification(notice, cx);
            });
        }
    });
}

// ---- Opening ----

pub fn options(bounds: Option<WindowBounds>, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(
            bounds.unwrap_or_else(|| WindowBounds::centered(None, size(px(1280.), px(800.)), cx)),
        ),
        window_min_size: Some(MIN_SIZE),
        app_id: Some("cn.vanjay.GitXium".into()),
        ..TitleBar::window_options()
    }
}

fn open_session(session: WindowSession, cx: &mut App) -> Task<gpui_kit::Result<AnyWindowHandle>> {
    let (bounds, screen) = match &session.place {
        Some(place) => {
            let (bounds, screen) = session::restore_place(place, cx);
            (Some(bounds), screen)
        }
        None => (None, None),
    };
    let options = WindowOptions {
        display_id: screen,
        ..options(bounds, cx)
    };
    let opening = gpui_kit::open_window(options, cx, move |window, cx| {
        cx.new(|cx| Shell::restored(session, window, cx))
    });
    cx.spawn(async move |_| opening.await.map(|(handle, _)| handle))
}

/// Opens the windows of the last session, and in the last of them what was given on the command line. If the user wants
/// to start afresh, there is one empty window where the last one was, and the others can still be opened again.
pub fn restore(paths: Vec<PathBuf>, cx: &mut App) -> Task<()> {
    let mut sessions = if settings(cx).desktop.restore_windows {
        session::take_kept(cx)
    } else {
        let place = session::kept_place(cx);
        session::retire_kept(cx);
        vec![WindowSession {
            place,
            ..WindowSession::default()
        }]
    };
    if sessions.is_empty() {
        sessions.push(WindowSession::default());
    }
    if !paths.is_empty()
        && let Some(last) = sessions.last_mut()
    {
        // Something else was asked for; the tabs are still there
        last.active = None;
    }
    cx.spawn(async move |cx| {
        let mut front = None;
        for session in sessions {
            // One window that cannot be opened must not keep the others away
            if let Ok(handle) = cx.update(|cx| open_session(session, cx)).await {
                front = Some(handle);
            }
        }
        if let Some(front) = front {
            cx.update(|cx| {
                later(front.window_id(), cx, move |shell, window, cx| {
                    activate(window, cx);
                    shortcuts::explain_changes(window, cx);
                    shell.check_git(window, cx);
                    // Whoever comes for a certain project is not kept from it
                    if cx.global_mut::<AppSettings>().take_new() && paths.is_empty() {
                        window.defer(cx, guide::open);
                    }
                    shell.open_all(paths, window, cx);
                });
            });
        }
    })
}

/// Opens folders that were asked for from outside, in the window used last. Without folders it only comes forward.
pub fn open_requested(folders: Vec<PathBuf>, cx: &mut App) -> Task<()> {
    cx.activate(true);
    let windows = all(cx);
    let Some(front) = windows
        .iter()
        .max_by_key(|window| window.turn)
        .map(OpenWindow::id)
    else {
        return restore(folders, cx);
    };
    later(front, cx, move |shell, window, cx| {
        if folders.is_empty() || !window.has_active_dialog(cx) {
            activate(window, cx);
            shell.open_all(folders, window, cx);
        } else {
            // Whatever is said about these folders must not cover the question that is open there
            open_new(cx, move |shell, window, cx| shell.open_all(folders, window, cx));
        }
    });
    Task::ready(())
}

/// Opens a window that was closed before.
pub fn reopen(session: WindowSession, cx: &mut App) {
    cx.defer(move |cx| open_session(session, cx).detach_and_log_err(cx));
}

/// Opens a window that shows the home page.
fn open_empty(place: Option<Place>, cx: &mut App) -> Task<gpui_kit::Result<AnyWindowHandle>> {
    if all(cx).is_empty() {
        session::retire_kept(cx);
    }
    let front = cx.active_window().and_then(|front| {
        let bounds = front.update(cx, |_, window, _| window.window_bounds().get_bounds());
        bounds.ok()
    });
    let beside = front.map(|front| {
        let step = point(px(STEP), px(STEP));
        WindowBounds::Windowed(Bounds::new(front.origin + step, front.size))
    });
    let (bounds, screen) = match place {
        Some(place) => {
            let (bounds, screen) = session::restore_place(&place, cx);
            (Some(bounds), screen)
        }
        None => (beside, None),
    };
    let options = WindowOptions {
        display_id: screen,
        ..options(bounds, cx)
    };
    let opening = gpui_kit::open_window(options, cx, |window, cx| {
        cx.new(|cx| Shell::restored(WindowSession::default(), window, cx))
    });
    cx.spawn(async move |_| opening.await.map(|(handle, _)| handle))
}

/// Opens a window and continues in it.
pub fn open_new(
    cx: &mut App,
    then: impl FnOnce(&mut Shell, &mut Window, &mut gpui_kit::Context<Shell>) + 'static,
) {
    cx.defer(move |cx| {
        let opening = open_empty(None, cx);
        cx.spawn(async move |cx| {
            opening.await.map(|handle| {
                cx.update(|cx| {
                    cx.activate(true);
                    later(handle.window_id(), cx, then);
                });
            })
        })
        .detach_and_log_err(cx);
    });
}

// ---- Closing, once `closing` has found nothing to ask about ----

pub fn drop_tabs(id: WindowId, keys: Vec<PathBuf>, cx: &mut App) {
    later(id, cx, move |shell, window, cx| {
        shell.drop_tabs(&keys, window, cx)
    });
}

pub fn close(id: WindowId, cx: &mut App) {
    if let Some(window) = apart(cx)
        .iter()
        .find(|window| window.handle.window_id() == id)
        .cloned()
    {
        cx.defer(move |cx| {
            let _ = window.handle.update(cx, |_, window, _| window.remove_window());
        });
        return;
    }
    later(id, cx, |shell, window, cx| {
        shell.stop_looking(None, cx);
        window.remove_window();
    });
}

// ---- Moving a tab ----

/// Moves a tab into another window, or into a new one. Its draft, its selection and its running work go along.
/// The tab always belongs to one of the two windows: nothing is taken out before the other window is there.
pub fn move_tab(key: PathBuf, from: WindowId, to: Destination, cx: &mut App) {
    cx.defer(move |cx| match to {
        Destination::Window(to, at) => {
            hand_over(&key, from, to, at, cx);
        }
        Destination::New(place) => {
            let opening = open_empty(place, cx);
            cx.spawn(async move |cx| {
                opening.await.map(|created| {
                    cx.update(|cx| {
                        if !hand_over(&key, from, created.window_id(), None, cx) {
                            // The tab was closed in the meantime or may not leave any more
                            let _ = created.update(cx, |_, window, _| window.remove_window());
                        }
                    });
                })
            })
            .detach_and_log_err(cx);
        }
    });
}

fn hand_over(key: &Path, from: WindowId, to: WindowId, at: Option<usize>, cx: &mut App) -> bool {
    let find = |id: WindowId, cx: &App| {
        let window = all(cx).iter().find(|window| window.id() == id)?;
        Some((window.handle, window.shell.upgrade()?))
    };
    let (Some((source, giver)), Some((target, taker))) = (find(from, cx), find(to, cx)) else {
        return false;
    };
    if from == to {
        return false;
    }
    let parcel = source.update(cx, |_, window, cx| {
        giver.update(cx, |shell, cx| shell.release(key, window, cx))
    });
    let Ok(Some(parcel)) = parcel else {
        return false;
    };
    let back = Some(parcel.at);
    // Kept outside, so that the tab survives when the target is gone
    let mut parcel = Some(parcel);
    let mut deliver = |handle: AnyWindowHandle, shell: Entity<Shell>, at: Option<usize>, cx: &mut App| {
        let _ = handle.update(cx, |_, window, cx| {
            if let Some(parcel) = parcel.take() {
                shell.update(cx, |shell, cx| shell.accept(parcel, at, window, cx));
                activate(window, cx);
            }
        });
        parcel.is_none()
    };
    if !deliver(target, taker, at, cx) {
        deliver(source, giver, back, cx);
        return false;
    }
    let _ = source.update(cx, |_, window, cx| {
        if giver.read(cx).is_spent(cx) {
            window.remove_window();
        }
    });
    true
}

/// Explains why nothing happened.
pub fn refuse(reason: String, window: &mut Window, cx: &mut App) {
    struct Refused;
    #[cfg(test)]
    cx.set_global(crate::actions::LastRefusal(reason.clone()));
    window.push_notification(Notification::warning(reason).id::<Refused>(), cx);
}
