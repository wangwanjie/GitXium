//! The terminals of one repository. They belong to the repository rather than to a window, so moving its tab to
//! another window does not disturb what runs in them.

pub mod layout;
mod tab;

use std::{
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use futures::{StreamExt as _, channel::mpsc};
use gitxium_i18n::t;
use gitxium_terminal::{Event, Options, Palette, Preferences, Session, clean_title};
use gpui_kit::{App, AppContext as _, ClipboardItem, Context, Entity, Window};

use self::layout::{Axis, Toward};
pub use self::tab::{Life, Pane, Tab};
use crate::{
    closing::{Stop, Work},
    dialogs::{Confirmation, confirm},
    settings::{AppSettings, settings},
};

/// A shell that ends sooner than this has not been used: whatever it said is worth reading.
const TOO_SHORT: Duration = Duration::from_secs(2);
/// Longer than any shell needs that gets the news, and then the rest is ended by force.
const QUIT_LIMIT: Duration = Duration::from_secs(2);

/// Where the terminals are seen. The shells go on in any case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    Hidden,
    /// Below the page.
    Panel,
    /// Instead of the repository. Remembers whether the panel was there before.
    Full {
        panel: bool,
    },
}

pub struct Terminals {
    folder: PathBuf,
    tabs: Vec<Tab>,
    /// Position of the tab in front.
    active: usize,
    shown: Shown,
    /// Tabs and panes share the numbers.
    next: u64,
    /// The next one in front gets the keyboard, which a question had in the meantime.
    regain: bool,
    palette: Palette,
    preferences: Preferences,
}

impl Terminals {
    pub fn new(folder: PathBuf, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<AppSettings>(|this, cx| {
            let preferences = settings(cx).desktop.terminal.preferences();
            if this.preferences != preferences {
                for session in this.sessions() {
                    session.set_preferences(&preferences);
                }
                this.preferences = preferences;
            }
            // The size of the text may be another one
            cx.notify();
        })
        .detach();
        Self {
            folder,
            tabs: Vec::new(),
            active: 0,
            shown: Shown::Hidden,
            next: 0,
            regain: false,
            palette: Palette::default(),
            preferences: settings(cx).desktop.terminal.preferences(),
        }
    }

    // ---- What there is ----

    /// Where shells begin.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    /// The tab in front.
    pub fn active(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn active_pane(&self) -> Option<&Pane> {
        self.active()?.active_pane()
    }

    pub fn pane(&self, id: u64) -> Option<&Pane> {
        self.tabs.iter().find_map(|tab| tab.pane(id))
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// The tab a pane is in.
    fn holder(&mut self, pane: u64) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|tab| tab.pane(pane).is_some())
    }

    fn pane_mut(&mut self, id: u64) -> Option<&mut Pane> {
        self.holder(id)?.panes.iter_mut().find(|pane| pane.id == id)
    }

    fn sessions(&self) -> impl Iterator<Item = &Rc<Session>> {
        self.tabs.iter().flat_map(Tab::panes).filter_map(Pane::session)
    }

    // ---- Where they are seen ----

    pub fn is_visible(&self) -> bool {
        self.shown != Shown::Hidden
    }

    /// Whether they are below the page, or will be again once they give way.
    pub fn has_panel(&self) -> bool {
        matches!(self.shown, Shown::Panel | Shown::Full { panel: true })
    }

    pub fn is_full(&self) -> bool {
        matches!(self.shown, Shown::Full { .. })
    }

    fn set_shown(&mut self, shown: Shown, cx: &mut Context<Self>) {
        self.shown = shown;
        if shown != Shown::Hidden {
            if self.tabs.is_empty() {
                self.open(cx);
            }
            if let Some(tab) = self.tabs.get_mut(self.active) {
                tab.rang = false;
            }
        }
        cx.notify();
    }

    /// Shows them, with a shell when there is none. Where they are seen already, they stay.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        let shown = if self.is_full() { self.shown } else { Shown::Panel };
        self.set_shown(shown, cx);
    }

    /// Lets them take the place of the repository.
    pub fn fill(&mut self, cx: &mut Context<Self>) {
        if !self.is_full() {
            let panel = self.shown == Shown::Panel;
            self.set_shown(Shown::Full { panel }, cx);
        }
    }

    /// Makes room for the repository again.
    pub fn give_way(&mut self, cx: &mut Context<Self>) {
        if let Shown::Full { panel } = self.shown {
            self.set_shown(if panel { Shown::Panel } else { Shown::Hidden }, cx);
        }
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.set_shown(Shown::Hidden, cx);
    }

    /// Whether the keyboard has to come back after a question. Only once for each.
    pub fn take_regain(&mut self) -> bool {
        std::mem::take(&mut self.regain)
    }

    // ---- Tabs ----

    pub fn activate(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(ix) = self.position(id) {
            self.active = ix;
            self.tabs[ix].rang = false;
            cx.notify();
        }
    }

    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.tabs.len();
        let next = (self.active + if forward { 1 } else { count.saturating_sub(1) }) % count.max(1);
        if let Some(id) = self.tabs.get(next).map(|tab| tab.id) {
            self.activate(id, cx);
        }
    }

    /// Puts a tab before the one at this position, or behind the last one.
    pub fn move_tab(&mut self, id: u64, to: usize, cx: &mut Context<Self>) {
        let Some(from) = self.position(id) else {
            return;
        };
        let front = self.active().map(|tab| tab.id);
        let tab = self.tabs.remove(from);
        let to = if to > from { to - 1 } else { to };
        self.tabs.insert(to.min(self.tabs.len()), tab);
        self.active = front.and_then(|front| self.position(front)).unwrap_or(0);
        cx.notify();
    }

    /// An empty name returns to the one the shell sets.
    pub fn rename(&mut self, id: u64, name: &str, cx: &mut Context<Self>) {
        if let Some(ix) = self.position(id) {
            self.tabs[ix].given = clean_title(name);
            cx.notify();
        }
    }

    /// Opens another tab with a shell, in the folder where the shell in front is now.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        let beside = self.active_pane().map(|pane| pane.id);
        // The lowest number that is free, as numbers that only grow would soon say nothing
        let number = (1..)
            .find(|number| self.tabs.iter().all(|tab| tab.number() != *number))
            .unwrap_or(1);
        let (tab, pane) = (self.number(), self.number());
        self.tabs.push(Tab::new(tab, number, Pane::new(pane)));
        self.active = self.tabs.len() - 1;
        self.start(pane, beside, cx);
        self.show(cx);
    }

    fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Closes a tab and ends what runs in it.
    pub fn close(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id) else {
            return;
        };
        let tab = self.tabs.remove(ix);
        for session in tab.panes().iter().filter_map(Pane::session) {
            // A view that is being painted may hold on to it a little longer
            session.end();
        }
        // The one before it comes to the front, like with panes
        if self.active >= ix {
            self.active = self.active.saturating_sub(1);
        }
        if let Some(tab) = self.tabs.get_mut(self.active) {
            tab.rang &= self.shown == Shown::Hidden;
        }
        if self.tabs.is_empty() {
            self.shown = Shown::Hidden;
        }
        cx.notify();
    }

    // ---- Panes ----

    /// Divides the pane in front and opens a shell in the new half. `false` when there are too many already.
    pub fn split(&mut self, axis: Axis, cx: &mut Context<Self>) -> bool {
        let new = self.number();
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let beside = tab.active;
        if !tab.layout.split(beside, axis, new) {
            return false;
        }
        tab.panes.push(Pane::new(new));
        tab.active = new;
        self.start(new, Some(beside), cx);
        cx.notify();
        true
    }

    /// Closes one pane and ends what runs in it; with the last one goes its tab.
    pub fn close_pane(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.holder(id) else {
            return;
        };
        let Some(next) = tab.layout.remove(id) else {
            let tab = tab.id;
            self.close(tab, cx);
            return;
        };
        if tab.active == id {
            tab.active = next;
        }
        if let Some(ix) = tab.panes.iter().position(|pane| pane.id == id)
            && let Some(session) = tab.panes.remove(ix).session()
        {
            session.end();
        }
        cx.notify();
    }

    /// Notes which pane has the keyboard.
    pub fn enter(&mut self, pane: u64, cx: &mut Context<Self>) {
        if let Some(tab) = self.holder(pane)
            && tab.active != pane
        {
            tab.active = pane;
            cx.notify();
        }
    }

    /// Goes to the pane next to the one in front.
    pub fn step_pane(&mut self, toward: Toward, cx: &mut Context<Self>) {
        if let Some(next) = self
            .active()
            .and_then(|tab| tab.layout.neighbour(tab.active, toward))
        {
            self.enter(next, cx);
        }
    }

    pub fn set_share(&mut self, tab: u64, divider: usize, share: f32, cx: &mut Context<Self>) {
        if let Some(ix) = self.position(tab) {
            self.tabs[ix].layout.set_share(divider, share);
            cx.notify();
        }
    }

    pub fn restart(&mut self, pane: u64, cx: &mut Context<Self>) {
        if let Some(known) = self.pane_mut(pane) {
            *known = Pane::new(pane);
            self.start(pane, None, cx);
            cx.notify();
        }
    }

    // ---- Shells ----

    /// Starts the shell of a pane, where another one is now if there is one.
    fn start(&self, id: u64, beside: Option<u64>, cx: &mut Context<Self>) {
        let beside = beside.and_then(|pane| self.pane(pane)?.session().map(|session| session.background()));
        let mut options = Options::new(&self.folder);
        options.palette = self.palette;
        options.preferences = self.preferences.clone();
        options.shell = settings(cx).desktop.terminal.shell.clone();
        #[cfg(test)]
        {
            // Nobody's own startup files take part in a test
            options.program = cfg!(unix).then(|| ("/bin/sh".into(), vec!["-i".into()]));
        }
        let (sender, mut events) = mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move {
                    if let Some(folder) = beside.and_then(|beside| beside.folder()) {
                        options.folder = folder;
                    }
                    Session::open(options, move |event| {
                        let _ = sender.unbounded_send(event);
                    })
                })
                .await;
            // When the pane was closed in the meantime, dropping the session ends the shell
            let kept = this.update(cx, |this, cx| {
                let (palette, preferences) = (this.palette, this.preferences.clone());
                let Some(pane) = this.pane_mut(id) else {
                    return false;
                };
                pane.life = match opened {
                    Ok(session) => {
                        session.set_palette(palette);
                        session.set_preferences(&preferences);
                        Life::Running(Rc::new(session))
                    }
                    Err(error) => Life::Failed(error.to_string()),
                };
                cx.notify();
                true
            });
            if !matches!(kept, Ok(true)) {
                return;
            }
            while let Some(event) = events.next().await {
                if this.update(cx, |this, cx| this.on_event(id, event, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn on_event(&mut self, id: u64, event: Event, cx: &mut Context<Self>) {
        match event {
            Event::Changed => cx.notify(),
            Event::News => self.on_news(id, cx),
            Event::Exited(code) => {
                let Some(pane) = self.pane_mut(id) else {
                    return;
                };
                if pane.started.elapsed() > TOO_SHORT {
                    self.close_pane(id, cx);
                } else if let Life::Running(session) = &pane.life {
                    pane.life = Life::Ended(session.clone(), code);
                    cx.notify();
                }
            }
        }
    }

    fn on_news(&mut self, id: u64, cx: &mut Context<Self>) {
        let seen = self
            .is_visible()
            .then(|| self.active().map(|tab| tab.id))
            .flatten();
        let Some(tab) = self.holder(id) else {
            return;
        };
        let Some(pane) = tab.panes.iter_mut().find(|pane| pane.id == id) else {
            return;
        };
        let Some(news) = pane.session().map(|session| session.news()) else {
            return;
        };
        let changed = pane.title != news.title;
        pane.title = news.title;
        let rang = news.bell && seen != Some(tab.id) && !tab.rang;
        tab.rang |= rang;
        if let Some(text) = news.copied {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
        if changed || rang {
            cx.notify();
        }
    }

    pub fn set_palette(&mut self, palette: Palette) {
        if self.palette != palette {
            self.palette = palette;
            for session in self.sessions() {
                session.set_palette(palette);
            }
        }
    }

    /// Programs that would be ended together with the tab of the repository.
    pub fn at_stake(&self) -> Vec<Work> {
        self.sessions()
            .filter_map(|session| {
                let session = session.clone();
                let job = session.job()?;
                let stop: Stop = Rc::new(move |_| session.end());
                Some(Work::running(
                    t!("desktop.terminal.running", name = job),
                    Some(stop),
                ))
            })
            .collect()
    }
}

/// What the user wants to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Tab(u64),
    Pane(u64),
}

impl Part {
    fn jobs(self, terminals: &Terminals) -> Vec<String> {
        match self {
            Self::Tab(id) => {
                let tab = terminals.position(id).map(|ix| &terminals.tabs[ix]);
                tab.map(Tab::jobs).unwrap_or_default()
            }
            Self::Pane(id) => {
                let session = terminals.pane(id).and_then(Pane::session);
                session.and_then(|session| session.job()).into_iter().collect()
            }
        }
    }

    fn close(self, terminals: &mut Terminals, cx: &mut Context<Terminals>) {
        match self {
            Self::Tab(id) => terminals.close(id, cx),
            Self::Pane(id) => terminals.close_pane(id, cx),
        }
    }
}

/// Closes a tab or a pane, after a question when a program still runs in it.
pub fn request_close(terminals: &Entity<Terminals>, part: Part, window: &mut Window, cx: &mut App) {
    let jobs = part.jobs(terminals.read(cx));
    if jobs.is_empty() {
        terminals.update(cx, |terminals, cx| part.close(terminals, cx));
        return;
    }
    let terminals = terminals.downgrade();
    confirm(
        Confirmation {
            title: t!("desktop.terminal.close_title"),
            effect: t!("desktop.terminal.close_effect", name = jobs.join(", ")),
            scope: t!("desktop.terminal.close_scope"),
            undo: t!("desktop.terminal.close_undo"),
            confirm: t!("desktop.terminal.close_confirm"),
        },
        window,
        cx,
        move |_, cx| {
            let _ = terminals.update(cx, |terminals, cx| {
                terminals.regain = true;
                part.close(terminals, cx);
            });
        },
    );
}

/// Quitting does not drop what windows hold, so the shells are ended here, and it waits until they are.
pub fn init(cx: &mut App) {
    cx.on_app_quit(|_| {
        gitxium_terminal::shutdown_all(QUIT_LIMIT);
        async {}
    })
    .detach();
}
