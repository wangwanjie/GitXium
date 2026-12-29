//! Tabs that come from or go to another window, and what a repository has to say while another tab is in front.

use std::{
    path::{Path, PathBuf},
    rc::Rc,
};

use gitxium_i18n::t;
use gpui_kit::{
    App, AppContext as _, Context, Entity, WeakEntity, Window, WindowId,
    component::{Sizable as _, WindowExt as _, button::Button, notification::Notification},
};

use super::{Content, Shell, Tab};
use crate::{
    closing::Work,
    dialogs,
    session::{self, Closed, WindowSession},
    settings::settings,
    state::RepoState,
    views::{
        luggage::{Luggage, TabView},
        workspace::Workspace,
    },
    windows::{self, Destination, Show, ShownTab},
};

/// Tells the notices about waiting questions apart by their tab.
struct Waiting;

enum Cargo {
    /// Not opened yet, or it could not be opened.
    Closed,
    /// The state goes along as it is, together with the work that is running in it.
    Open(Entity<RepoState>, Box<Luggage>),
}

/// A tab between two windows.
pub struct Parcel {
    path: PathBuf,
    key: PathBuf,
    pinned: bool,
    /// Where it was, in case it has to go back.
    pub at: usize,
    cargo: Cargo,
    view: TabView,
    waiting: Option<Show>,
}

impl Shell {
    /// Lets the other windows know which repositories are open here, and names the window after the one in front.
    pub(super) fn publish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tabs = self
            .tabs
            .iter()
            .map(|tab| ShownTab {
                key: tab.key.clone(),
                path: tab.path.clone(),
                pinned: tab.pinned,
            })
            .collect();
        windows::publish_tabs(self.window, tabs, cx);
        let front = self.active.and_then(|ix| self.tabs.get(ix));
        windows::publish_front(self.window, front.map(|tab| self.tab_name(tab, cx)), cx);
        let title = self.title(cx);
        if windows::publish_title(self.window, &title, cx) {
            window.set_window_title(&title);
        }
    }

    /// Keeps the session of this window up to date.
    pub(super) fn record(&self, window: &mut Window, cx: &mut Context<Self>) {
        let session = WindowSession {
            place: Some(self.place.clone()),
            tabs: self.tabs.iter().map(|tab| tab.session(cx)).collect(),
            active: self.active,
            home_filter: self.home.read(cx).filter(cx),
        };
        let in_front = cx.active_window() == Some(window.window_handle());
        session::record(self.window, session, in_front, cx);
    }

    /// Opens the tab or window that was closed last.
    pub fn reopen_tab(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match session::take_closed(cx) {
            Some(Closed::Tab(tab)) => {
                self.open_at(tab.path, super::Start::Again(Box::new(tab.view)), window, cx)
            }
            Some(Closed::Window(session)) => windows::reopen(session, cx),
            None => {}
        }
        self.refresh_menus(window, cx);
    }

    /// Repository and branch, and the folder above when another open repository has the same name.
    fn title(&self, cx: &Context<Self>) -> String {
        let Some(tab) = self.active.and_then(|ix| self.tabs.get(ix)) else {
            return "GitXium".into();
        };
        let branch = self
            .active_state(cx)
            .and_then(|state| state.status())
            .and_then(|status| status.branch.clone());
        let parent = tab
            .path
            .parent()
            .filter(|_| windows::is_ambiguous(&tab.path, cx))
            .map(|parent| parent.display().to_string());
        [Some(tab.name()), branch, parent]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" — ")
    }

    /// The name on a tab. The folder above tells repositories of the same name apart.
    pub(super) fn tab_name(&self, tab: &Tab, cx: &App) -> String {
        if let Some(alias) = settings(cx).desktop.library.alias(&tab.path) {
            return alias.to_owned();
        }
        let parent = tab.path.parent().and_then(Path::file_name);
        match parent.filter(|_| windows::is_ambiguous(&tab.path, cx)) {
            Some(parent) => format!("{} — {}", tab.name(), parent.to_string_lossy()),
            None => tab.name(),
        }
    }

    fn position(&self, repo: &WeakEntity<RepoState>, cx: &gpui_kit::App) -> Option<usize> {
        self.tabs.iter().position(|tab| match &tab.content {
            Content::Ready(workspace) => workspace.read(cx).state.entity_id() == repo.entity_id(),
            _ => false,
        })
    }

    /// The tab name of a repository that is open here but not in front.
    pub fn background_name(&self, repo: &WeakEntity<RepoState>, cx: &Context<Self>) -> Option<String> {
        let ix = self.position(repo, cx).filter(|ix| self.active != Some(*ix))?;
        Some(self.tab_name(&self.tabs[ix], cx))
    }

    /// Whether another tab may come to the front. A dialog belongs to the tab below it.
    pub(super) fn may_switch(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.active.is_none() || self.active == Some(ix) || !window.has_active_dialog(cx)
    }

    /// Asked for from outside, where the user does not see what is open in this window.
    pub fn show_key(&mut self, key: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|tab| tab.key == key) else {
            return;
        };
        if self.may_switch(ix, window, cx) {
            self.activate(ix, window, cx);
        } else {
            windows::refuse(t!("app.window.answer_first"), window, cx);
        }
    }

    pub fn show_repo(&mut self, repo: &WeakEntity<RepoState>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.position(repo, cx)
            && self.active != Some(ix)
            && self.may_switch(ix, window, cx)
        {
            self.activate(ix, window, cx);
        }
    }

    /// Opens a dialog now, or once its repository comes to the front.
    pub fn present(
        &mut self,
        repo: &WeakEntity<RepoState>,
        show: Show,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(ix) = self.position(repo, cx) else {
            return;
        };
        if self.active == Some(ix) {
            window.defer(cx, show);
            return;
        }
        // Only the newest question counts: nothing happens without an answer, and what led to it is still there
        self.tabs[ix].waiting = Some(show);
        self.announce(ix, window, cx);
        cx.notify();
    }

    fn announce(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let tab = &self.tabs[ix];
        let (shell, key) = (cx.weak_entity(), tab.key.clone());
        let text = t!("app.window.waiting", name = self.tab_name(tab, cx));
        window.push_notification(
            Notification::info(text)
                .id1::<Waiting>(notice_key(&tab.key))
                .autohide(false)
                .action(move |_, _, _| {
                    let (shell, key) = (shell.clone(), key.clone());
                    Button::new("show-waiting")
                        .small()
                        .label(t!("app.window.show"))
                        .on_click(move |_, window, cx| {
                            let _ = shell.update(cx, |shell, cx| shell.show_key(&key, window, cx));
                        })
                }),
            cx,
        );
    }

    /// Whatever waited for this tab may open now.
    pub(super) fn ask_waiting(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(show) = self.tabs[ix].waiting.take() {
            window.remove_notification1::<Waiting>(notice_key(&self.tabs[ix].key), cx);
            window.defer(cx, show);
        }
    }

    // ---- Closing ----

    /// What closing these tabs, or the whole window, would interrupt or lose.
    pub fn at_stake(&self, keys: Option<&[PathBuf]>, cx: &App) -> Vec<Work> {
        let concerned = |tab: &&Tab| keys.is_none_or(|keys| keys.contains(&tab.key));
        let mut all = Vec::new();
        for tab in self.tabs.iter().filter(concerned) {
            if let Content::Ready(workspace) = &tab.content {
                let name = self.tab_name(tab, cx);
                all.extend(workspace.read(cx).at_stake(cx).into_iter().map(|work| Work {
                    text: format!("{name}: {}", work.text),
                    ..work
                }));
            }
        }
        if keys.is_none() {
            all.extend(self.home.read(cx).at_stake());
        }
        all
    }

    /// Previews that are still computed for tabs about to go have nobody left to look at them.
    pub fn stop_looking(&self, keys: Option<&[PathBuf]>, cx: &App) {
        for tab in &self.tabs {
            if keys.is_none_or(|keys| keys.contains(&tab.key))
                && let Content::Ready(workspace) = &tab.content
            {
                workspace.read(cx).state.read(cx).cancel_running();
            }
        }
    }

    pub fn drop_tabs(&mut self, keys: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        self.stop_looking(Some(keys), cx);
        // Going to a tab that stays first keeps the others from being opened one after the other
        let stays = |tab: &Tab| !keys.contains(&tab.key);
        if self.active.is_some_and(|ix| !stays(&self.tabs[ix]))
            && keys.len() > 1
            && let Some(ix) = self.tabs.iter().position(stays)
        {
            self.activate(ix, window, cx);
        }
        for key in keys {
            let Some(ix) = self.tabs.iter().position(|tab| tab.key == *key) else {
                continue;
            };
            window.remove_notification1::<Waiting>(notice_key(key), cx);
            let tab = self.tabs[ix].session(cx);
            session::remember_closed(tab, cx);
            self.remove(ix, window, cx);
        }
    }

    // ---- Between windows ----

    /// Why a tab has to stay for now.
    fn held(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        if window.has_active_dialog(cx) {
            return Some(t!("app.window.answer_first"));
        }
        let Content::Ready(workspace) = &self.tabs[ix].content else {
            return None;
        };
        workspace
            .read(cx)
            .is_working(cx)
            .then(|| t!("app.window.tab_working", name = self.tabs[ix].name()))
    }

    pub fn move_path(&mut self, path: &Path, to: Destination, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.tabs.iter().position(|tab| tab.path == path) else {
            return;
        };
        let alone = self.tabs.len() == 1 && matches!(to, Destination::New(_));
        let reason = if alone {
            Some(t!("app.reason.only_tab"))
        } else {
            self.held(ix, window, cx)
        };
        match reason {
            Some(reason) => windows::refuse(reason, window, cx),
            None => windows::move_tab(self.tabs[ix].key.clone(), self.window, to, cx),
        }
    }

    /// Moves a tab to the only other window, or asks which one.
    pub fn choose_window_for(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let mut others = windows::names(windows::all(cx));
        others.retain(|(id, _)| *id != self.window);
        if let [(only, _)] = &others[..] {
            self.move_path(path, Destination::Window(*only, None), window, cx);
            return;
        }
        let (shell, path) = (cx.weak_entity(), path.to_owned());
        choose_window(
            t!("app.window.choose_target"),
            others,
            window,
            cx,
            move |id, window, cx| {
                let _ = shell.update(cx, |shell, cx| {
                    shell.move_path(&path, Destination::Window(id, None), window, cx);
                });
            },
        );
    }

    /// Lists all windows, with this one left out.
    pub fn go_to_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut others = windows::names(windows::all(cx));
        others.retain(|(id, _)| *id != self.window);
        choose_window(t!("app.command.go_to_window"), others, window, cx, |id, _, cx| {
            windows::bring_forward(id, None, cx);
        });
    }

    /// Takes a tab out for another window. `None` when it is gone or has to stay.
    pub fn release(&mut self, key: &Path, window: &mut Window, cx: &mut Context<Self>) -> Option<Parcel> {
        let ix = self.tabs.iter().position(|tab| tab.key == key)?;
        if let Some(reason) = self.held(ix, window, cx) {
            windows::refuse(reason, window, cx);
            return None;
        }
        window.remove_notification1::<Waiting>(notice_key(key), cx);
        let tab = self.remove(ix, window, cx);
        let cargo = match tab.content {
            Content::Ready(workspace) => {
                let state = workspace.read(cx).state.clone();
                let luggage = workspace.update(cx, |workspace, cx| workspace.pack(cx));
                Cargo::Open(state, Box::new(luggage))
            }
            _ => Cargo::Closed,
        };
        Some(Parcel {
            path: tab.path,
            key: tab.key,
            pinned: tab.pinned,
            at: ix,
            cargo,
            view: tab.view,
            waiting: tab.waiting,
        })
    }

    /// Without a place the tab goes to the end.
    pub fn accept(&mut self, parcel: Parcel, at: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let mut tab = Tab::new(parcel.path);
        tab.key = parcel.key;
        tab.pinned = parcel.pinned;
        tab.view = parcel.view;
        tab.waiting = parcel.waiting;
        let ix = self.insert(tab, at);
        if let Cargo::Open(state, luggage) = parcel.cargo {
            let workspace = cx.new(|cx| Workspace::new(state, *luggage, window, cx));
            self.settle(ix, workspace, window, cx);
        }
        if self.may_switch(ix, window, cx) {
            self.activate(ix, window, cx);
        } else {
            self.refresh_menus(window, cx);
            cx.notify();
        }
    }

    /// Nothing is left in this window after its last tab moved away.
    pub fn is_spent(&self, cx: &gpui_kit::App) -> bool {
        self.tabs.is_empty() && !self.home.read(cx).is_cloning()
    }
}

fn notice_key(key: &Path) -> gpui_kit::SharedString {
    key.display().to_string().into()
}

fn choose_window(
    title: String,
    others: Vec<(WindowId, String)>,
    window: &mut Window,
    cx: &mut gpui_kit::App,
    then: impl Fn(WindowId, &mut Window, &mut gpui_kit::App) + 'static,
) {
    let names = others.iter().map(|(_, name)| name.clone()).collect();
    let others: Rc<[(WindowId, String)]> = others.into();
    dialogs::choose(
        title,
        t!("app.window.choose_note"),
        names,
        window,
        cx,
        move |chosen, window, cx| {
            if let Some((id, _)) = others.iter().find(|(_, name)| name == chosen) {
                then(*id, window, cx);
            }
        },
    );
}
