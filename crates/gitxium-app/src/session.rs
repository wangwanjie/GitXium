//! What the windows looked like, stored in a file of its own, so that opening a tab never touches the preferences.
//! Only places are stored: commit messages and other unsaved texts may be confidential and stay in memory.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use gpui_kit::{
    App, AppContext as _, Bounds, DisplayId, Global, Pixels, Window, WindowBounds, WindowId, point, px, size,
};
use serde::{Deserialize, Serialize};

use crate::{settings::write_atomically, stored, views::luggage::TabView};

const FILE: &str = "session.json";
/// Moving a window reports every step; only where it ends up matters.
const DELAY: Duration = Duration::from_millis(500);
/// Closed tabs and windows that can be opened again.
const MAX_CLOSED: usize = 20;
/// Windows closed at most this long after each other were closed together, as when leaving the application.
const TOGETHER: Duration = Duration::from_secs(10);
/// At least this much of a window has to be on a screen for the user to find and move it.
const MIN_VISIBLE: f32 = 120.;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TabSession {
    pub path: PathBuf,
    pub pinned: bool,
    pub view: TabView,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Extent {
    #[default]
    Normal,
    Maximized,
    FullScreen,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub extent: Extent,
    /// The screen, where the system can tell screens apart after a restart.
    pub screen: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSession {
    pub place: Option<Place>,
    pub tabs: Vec<TabSession>,
    /// `None` shows the home page.
    pub active: Option<usize>,
    /// What the repositories on the home page are searched for.
    pub home_filter: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Closed {
    Tab(Box<TabSession>),
    Window(WindowSession),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub windows: Vec<WindowSession>,
    /// The window that was in front.
    pub front: usize,
    /// Latest last.
    pub closed: Vec<Closed>,
}

pub struct SessionStore {
    dir: PathBuf,
    /// Windows that are open now, in the order they were opened.
    open: Vec<(WindowId, WindowSession)>,
    front: Option<WindowId>,
    /// Windows to bring back at the next start: those of the last session, and those closed at the end.
    kept: Session,
    /// Windows closed one after the other, the last of them at this time.
    leaving: Option<(Instant, Vec<WindowSession>)>,
    revision: Arc<AtomicU64>,
    write_lock: Arc<Mutex<()>>,
    /// Nothing is written: the file belongs to another process.
    apart: bool,
}

impl Global for SessionStore {}

/// Reads the last session. `legacy` are the tabs that older versions kept in the settings; it is told once they
/// are stored here.
pub fn load(dir: &Path, legacy: Option<WindowSession>) -> (SessionStore, bool) {
    let path = dir.join(FILE);
    let saved = match std::fs::read(&path) {
        Ok(bytes) => Some(stored::read(&bytes, &path, "session.broken.json").unwrap_or_default()),
        Err(_) => None,
    };
    let mut migrated = saved.is_some();
    let kept = saved.unwrap_or_else(|| {
        let session = Session {
            windows: legacy.into_iter().collect(),
            ..Session::default()
        };
        migrated = !session.windows.is_empty()
            && serde_json::to_vec_pretty(&session)
                .is_ok_and(|bytes| write_atomically(dir, FILE, &bytes).is_ok());
        session
    });
    let store = SessionStore {
        dir: dir.to_owned(),
        open: Vec::new(),
        front: None,
        kept,
        leaving: None,
        revision: Arc::default(),
        write_lock: Arc::default(),
        apart: false,
    };
    (store, migrated)
}

/// For a process next to the application, which neither knows the last session nor adds to it.
pub fn apart(dir: &Path) -> SessionStore {
    SessionStore {
        dir: dir.to_owned(),
        open: Vec::new(),
        front: None,
        kept: Session::default(),
        leaving: None,
        revision: Arc::default(),
        write_lock: Arc::default(),
        apart: true,
    }
}

pub fn init(cx: &mut App) {
    cx.on_window_closed(|cx, id| forget(id, cx)).detach();
    // The delayed write may not come any more
    cx.on_app_quit(|cx| {
        let store = cx.global::<SessionStore>();
        // A run that opened no repository window has nothing to add, and may be older than what is stored
        let write = (store.revision.load(Ordering::SeqCst) > 0).then(|| store.writer());
        async move {
            if let Some(write) = write {
                write();
            }
        }
    })
    .detach();
}

impl SessionStore {
    pub fn snapshot(&self) -> Session {
        if self.open.is_empty() {
            return self.kept.clone();
        }
        Session {
            windows: self.open.iter().map(|(_, window)| window.clone()).collect(),
            front: self
                .open
                .iter()
                .position(|(id, _)| Some(*id) == self.front)
                .unwrap_or(0),
            closed: self.kept.closed.clone(),
        }
    }

    /// Writes what the windows look like now, unless something newer has been written by then.
    fn writer(&self) -> impl FnOnce() + Send + 'static + use<> {
        let bytes = serde_json::to_vec_pretty(&self.snapshot());
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        let (latest, lock, dir) = (self.revision.clone(), self.write_lock.clone(), self.dir.clone());
        let apart = self.apart;
        move || {
            if apart {
                return;
            }
            let _guard = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if latest.load(Ordering::SeqCst) == revision
                && let Ok(bytes) = bytes
            {
                // A lost window position must not interrupt the user
                let _ = write_atomically(&dir, FILE, &bytes);
            }
        }
    }
}

fn save_later(cx: &mut App) {
    let store = cx.global::<SessionStore>();
    // Counting up makes every write waiting for an earlier state step back
    let revision = store.revision.fetch_add(1, Ordering::SeqCst) + 1;
    cx.spawn(async move |cx| {
        cx.background_executor().timer(DELAY).await;
        let write = cx.update(|cx| {
            let store = cx.global::<SessionStore>();
            (store.revision.load(Ordering::SeqCst) == revision).then(|| store.writer())
        });
        if let Some(write) = write {
            cx.background_spawn(async move { write() }).await;
        }
    })
    .detach();
}

/// Notes what a window looks like now.
pub fn record(id: WindowId, session: WindowSession, in_front: bool, cx: &mut App) {
    let store = cx.global_mut::<SessionStore>();
    let mut changed = in_front && store.front != Some(id);
    if in_front {
        store.front = Some(id);
    }
    match store.open.iter_mut().find(|(open, _)| *open == id) {
        Some((_, known)) => {
            if *known != session {
                *known = session;
                changed = true;
            }
        }
        None => {
            store.open.push((id, session));
            // Whoever opens a window goes on working
            store.leaving = None;
            changed = true;
        }
    }
    if changed {
        save_later(cx);
    }
}

/// A closed window can be opened again. The last one also comes back at the next start, together with those that were
/// closed just before it: closing all windows is a way of leaving, and nobody means to give up all but one then.
fn forget(id: WindowId, cx: &mut App) {
    let now = cx.background_executor().now();
    let store = cx.global_mut::<SessionStore>();
    let Some(ix) = store.open.iter().position(|(open, _)| *open == id) else {
        return;
    };
    let (_, session) = store.open.remove(ix);
    let recent = store.leaving.take();
    let recent = recent.filter(|(last, _)| now.saturating_duration_since(*last) <= TOGETHER);
    let mut together = recent.map_or_else(Vec::new, |(_, windows)| windows);
    if store.open.is_empty() {
        // One that was opened again in the meantime is no longer listed as closed
        together.retain(|window| {
            let closed = &mut store.kept.closed;
            let same = |known: &Closed| matches!(known, Closed::Window(known) if known == window);
            closed
                .iter()
                .rposition(same)
                .map(|ix| closed.remove(ix))
                .is_some()
        });
        if together.is_empty() || !session.tabs.is_empty() {
            together.push(session);
        }
        store.kept.front = together.len() - 1;
        store.kept.windows = together;
    } else {
        if !session.tabs.is_empty() {
            together.push(session.clone());
            push_closed(store, Closed::Window(session));
        }
        store.leaving = Some((now, together));
    }
    save_later(cx);
}

fn push_closed(store: &mut SessionStore, closed: Closed) {
    let same = |known: &Closed| match (known, &closed) {
        (Closed::Tab(known), Closed::Tab(closed)) => known.path == closed.path,
        _ => false,
    };
    store.kept.closed.retain(|known| !same(known));
    store.kept.closed.push(closed);
    let excess = store.kept.closed.len().saturating_sub(MAX_CLOSED);
    store.kept.closed.drain(..excess);
}

pub fn remember_closed(tab: TabSession, cx: &mut App) {
    push_closed(cx.global_mut::<SessionStore>(), Closed::Tab(Box::new(tab)));
    save_later(cx);
}

/// How a repository was shown when it was closed last.
pub fn last_view(path: &Path, cx: &App) -> Option<TabView> {
    let closed = &cx.try_global::<SessionStore>()?.kept.closed;
    closed.iter().rev().find_map(|closed| {
        let tabs = match closed {
            Closed::Tab(tab) => std::slice::from_ref(&**tab),
            Closed::Window(window) => &window.tabs,
        };
        let tab = tabs.iter().find(|tab| tab.path == path)?;
        Some(tab.view.clone())
    })
}

/// Tabs and windows that can be opened again.
pub fn closed_count(cx: &App) -> usize {
    cx.try_global::<SessionStore>()
        .map_or(0, |store| store.kept.closed.len())
}

pub fn take_closed(cx: &mut App) -> Option<Closed> {
    let closed = cx.global_mut::<SessionStore>().kept.closed.pop();
    save_later(cx);
    closed
}

/// The windows to open at the start, or after the last one was closed. The one that was in front comes last.
pub fn take_kept(cx: &mut App) -> Vec<WindowSession> {
    let store = cx.global_mut::<SessionStore>();
    let mut windows = std::mem::take(&mut store.kept.windows);
    if store.kept.front < windows.len() {
        let front = windows.remove(store.kept.front);
        windows.push(front);
    }
    windows
}

/// Where the window was that was in front last.
pub fn kept_place(cx: &App) -> Option<Place> {
    let kept = &cx.global::<SessionStore>().kept;
    let front = kept.windows.get(kept.front).or_else(|| kept.windows.last());
    front?.place.clone()
}

/// A new window was asked for instead of the last one, which can still be opened again.
pub fn retire_kept(cx: &mut App) {
    for window in take_kept(cx) {
        if !window.tabs.is_empty() {
            push_closed(cx.global_mut::<SessionStore>(), Closed::Window(window));
        }
    }
}

// ---- Where a window is ----

pub fn place_of(window: &Window, cx: &App) -> Place {
    let (bounds, extent) = match window.window_bounds() {
        WindowBounds::Windowed(bounds) => (bounds, Extent::Normal),
        WindowBounds::Maximized(bounds) => (bounds, Extent::Maximized),
        WindowBounds::Fullscreen(bounds) => (bounds, Extent::FullScreen),
    };
    let screen = window.display(cx).and_then(|display| display.uuid().ok());
    Place {
        x: bounds.origin.x.into(),
        y: bounds.origin.y.into(),
        width: bounds.size.width.into(),
        height: bounds.size.height.into(),
        extent,
        screen: screen.map(|screen| screen.to_string()),
    }
}

/// A screen as far as placing windows is concerned.
struct Screen {
    id: DisplayId,
    name: Option<String>,
    area: Bounds<Pixels>,
}

/// Where to open a window again, and on which screen.
pub fn restore_place(place: &Place, cx: &App) -> (WindowBounds, Option<DisplayId>) {
    let mut screens: Vec<Screen> = cx
        .displays()
        .into_iter()
        .map(|display| Screen {
            id: display.id(),
            name: display.uuid().ok().map(|name| name.to_string()),
            area: display.visible_bounds(),
        })
        .collect();
    let main = cx.primary_display().map(|display| display.id());
    // The main screen takes in the windows of a missing one
    screens.sort_by_key(|screen| Some(screen.id) != main);
    let (bounds, screen) = fit(place, &screens);
    let bounds = match place.extent {
        Extent::Normal => WindowBounds::Windowed(bounds),
        Extent::Maximized => WindowBounds::Maximized(bounds),
        Extent::FullScreen => WindowBounds::Fullscreen(bounds),
    };
    (bounds, screen)
}

/// Keeps a window that can still be reached, and moves any other onto a screen that is there.
fn fit(place: &Place, screens: &[Screen]) -> (Bounds<Pixels>, Option<DisplayId>) {
    let number = |value: f32, otherwise: f32| if value.is_finite() { value } else { otherwise };
    let wanted = Bounds::new(
        point(px(number(place.x, 0.)), px(number(place.y, 0.))),
        size(
            px(number(place.width, 0.)).max(crate::windows::MIN_SIZE.width),
            px(number(place.height, 0.)).max(crate::windows::MIN_SIZE.height),
        ),
    );
    // The upper edge carries the title bar, without which a window cannot be moved
    let reachable = |screen: &Screen| {
        let visible = wanted.intersect(&screen.area);
        visible.size.width >= px(MIN_VISIBLE)
            && visible.size.height >= px(MIN_VISIBLE)
            && wanted.origin.y >= screen.area.origin.y
    };
    // Where screens have no lasting names, all of them share one coordinate system
    let same = screens.iter().find(|screen| match &place.screen {
        Some(name) => screen.name.as_ref() == Some(name),
        None => reachable(screen),
    });
    if let Some(screen) = same.filter(|screen| reachable(screen)) {
        return (wanted, Some(screen.id));
    }
    let Some(screen) = same.or(screens.first()) else {
        return (wanted, None);
    };
    let area = screen.area;
    let fitted = size(
        wanted.size.width.min(area.size.width),
        wanted.size.height.min(area.size.height),
    );
    let origin = area.origin
        + point(
            (area.size.width - fitted.width) / 2.,
            (area.size.height - fitted.height) / 2.,
        );
    (Bounds::new(origin, fitted), Some(screen.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_survive_a_value_of_another_version() {
        let dir = tempfile::tempdir().expect("temp dir");
        let text = r#"{"front": 0, "windows": [{"active": 1,
            "place": {"x": 7.0, "extent": "later"},
            "tabs": [{"path": "/a", "view": {"page": "later"}}, {"path": "/b", "pinned": true}]}],
            "closed": [{"later": {}}, {"tab": {"path": "/c"}}]}"#;
        std::fs::write(dir.path().join(FILE), text).expect("write");
        let (store, _) = load(dir.path(), None);
        let window = &store.kept.windows[0];
        let paths: Vec<_> = window.tabs.iter().map(|tab| tab.path.as_path()).collect();
        assert_eq!(paths, [Path::new("/a"), Path::new("/b")]);
        assert!(window.tabs[1].pinned);
        assert_eq!(window.active, Some(1));
        assert_eq!(window.place.as_ref().map(|place| place.x), Some(7.));
        assert_eq!(store.kept.closed.len(), 1);
        assert!(dir.path().join("session.broken.json").exists());
    }

    fn screen(id: u64, name: &str, width: f32, height: f32) -> Screen {
        Screen {
            id: DisplayId::new(id),
            name: Some(name.into()),
            area: Bounds::new(point(px(0.), px(25.)), size(px(width), px(height))),
        }
    }

    fn place(x: f32, y: f32, screen: &str) -> Place {
        Place {
            x,
            y,
            width: 1200.,
            height: 800.,
            extent: Extent::Normal,
            screen: Some(screen.into()),
        }
    }

    #[test]
    fn a_window_returns_to_its_place() {
        let screens = [screen(1, "main", 1920., 1055.), screen(2, "side", 2560., 1415.)];
        let (bounds, id) = fit(&place(1300., 600., "side"), &screens);
        assert_eq!(
            (bounds.origin, id),
            (point(px(1300.), px(600.)), Some(DisplayId::new(2)))
        );
    }

    #[test]
    fn a_window_of_a_missing_screen_moves_to_the_main_one() {
        let screens = [screen(1, "main", 1000., 700.)];
        // It would be visible here by its numbers alone, but nobody put it there
        for wanted in [place(3000., 100., "side"), place(100., 100., "side")] {
            let (bounds, id) = fit(&wanted, &screens);
            assert_eq!(id, Some(DisplayId::new(1)));
            assert_eq!(bounds.intersect(&screens[0].area), bounds);
        }
    }

    #[test]
    fn an_unreachable_or_broken_place_is_repaired() {
        let screens = [screen(1, "main", 1920., 1055.)];
        for wanted in [
            place(5000., 100., "main"),
            place(100., -900., "main"),
            place(f32::NAN, f32::INFINITY, "main"),
        ] {
            let (bounds, _) = fit(&wanted, &screens);
            assert_eq!(bounds.intersect(&screens[0].area), bounds, "{wanted:?}");
        }
        // Without any screen there is nothing to check against
        assert_eq!(fit(&place(1., 2., "main"), &[]).1, None);
    }
}
