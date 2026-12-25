//! The terminals of one repository. They belong to the repository rather than to a window, so moving its tab to
//! another window does not disturb what runs in them.

use std::{
    path::PathBuf,
    rc::Rc,
    time::{Duration, Instant},
};

use futures::{StreamExt as _, channel::mpsc};
use gitxium_i18n::t;
use gitxium_terminal::{Event, Options, Palette, Session};
use gpui_kit::{App, AppContext as _, Context, Entity, Window};

use crate::{
    closing::{Stop, Work},
    dialogs::{Confirmation, confirm},
    settings::settings,
};

/// More lines than this take too much memory, also when they come from an edited file.
const MAX_HISTORY: usize = 100_000;

/// A shell that ends sooner than this has not been used: whatever it said is worth reading.
const TOO_SHORT: Duration = Duration::from_secs(2);
/// Longer than any shell needs that gets the news, and then the rest is ended by force.
const QUIT_LIMIT: Duration = Duration::from_secs(2);

pub enum Life {
    Starting,
    Running(Rc<Session>),
    /// Its last output can still be read.
    Ended(Rc<Session>, Option<i32>),
    Failed(String),
}

pub struct Tab {
    pub id: u64,
    number: usize,
    /// As set by the shell, usually the folder or the program.
    title: Option<String>,
    pub life: Life,
    started: Instant,
}

impl Tab {
    pub fn name(&self) -> String {
        self.title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| t!("desktop.terminal.name", number = self.number))
    }

    pub fn session(&self) -> Option<&Rc<Session>> {
        match &self.life {
            Life::Running(session) | Life::Ended(session, _) => Some(session),
            Life::Starting | Life::Failed(_) => None,
        }
    }

    /// The program that closing would interrupt.
    pub fn job(&self) -> Option<String> {
        self.session()?.job()
    }
}

pub struct Terminals {
    folder: PathBuf,
    tabs: Vec<Tab>,
    active: usize,
    visible: bool,
    next: u64,
    palette: Palette,
}

impl Terminals {
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            tabs: Vec::new(),
            active: 0,
            visible: false,
            next: 0,
            palette: Palette::default(),
        }
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn active(&self) -> Option<&Tab> {
        self.tabs.get(self.active)
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Shows the panel, with a shell in it.
    pub fn show(&mut self, cx: &mut Context<Self>) {
        self.visible = true;
        if self.tabs.is_empty() {
            self.open(cx);
        }
        cx.notify();
    }

    /// The shells go on.
    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.visible = false;
        cx.notify();
    }

    pub fn activate(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(ix) = self.position(id) {
            self.active = ix;
            cx.notify();
        }
    }

    fn position(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// Opens another shell in the folder of the repository.
    pub fn open(&mut self, cx: &mut Context<Self>) {
        let id = self.next;
        self.next += 1;
        // The lowest number that is free, as numbers that only grow would soon say nothing
        let number = (1..)
            .find(|number| self.tabs.iter().all(|tab| tab.number != *number))
            .unwrap_or(1);
        self.tabs.push(Tab {
            id,
            number,
            title: None,
            life: Life::Starting,
            started: Instant::now(),
        });
        self.active = self.tabs.len() - 1;
        self.visible = true;
        self.start(id, cx);
        cx.notify();
    }

    pub fn restart(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(ix) = self.position(id) {
            let tab = &mut self.tabs[ix];
            tab.life = Life::Starting;
            tab.title = None;
            tab.started = Instant::now();
            self.start(id, cx);
            cx.notify();
        }
    }

    fn start(&self, id: u64, cx: &mut Context<Self>) {
        let mut options = Options::new(&self.folder);
        options.palette = self.palette;
        options.history = settings(cx).desktop.terminal_history.min(MAX_HISTORY);
        #[cfg(test)]
        {
            // Nobody's own startup files take part in a test
            options.program = cfg!(unix).then(|| ("/bin/sh".into(), vec!["-i".into()]));
        }
        let (sender, mut events) = mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            let opened = cx
                .background_spawn(async move {
                    Session::open(options, move |event| {
                        let _ = sender.unbounded_send(event);
                    })
                })
                .await;
            // When the tab was closed in the meantime, dropping the session ends the shell
            let kept = this.update(cx, |this, cx| {
                let Some(ix) = this.position(id) else {
                    return false;
                };
                this.tabs[ix].life = match opened {
                    Ok(session) => {
                        session.set_palette(this.palette);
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
        let Some(ix) = self.position(id) else {
            return;
        };
        let tab = &mut self.tabs[ix];
        match event {
            Event::Changed => {}
            Event::Title(title) => tab.title = title,
            Event::Bell => return,
            Event::Exited(code) => {
                if tab.started.elapsed() > TOO_SHORT {
                    self.close(id, cx);
                } else if let Life::Running(session) = &tab.life {
                    tab.life = Life::Ended(session.clone(), code);
                }
            }
        }
        cx.notify();
    }

    /// Closes a tab and ends what runs in it.
    pub fn close(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(ix) = self.position(id) else {
            return;
        };
        let tab = self.tabs.remove(ix);
        // A view that is being painted may hold on to it a little longer
        if let Some(session) = tab.session() {
            session.end();
        }
        if self.active > ix || self.active == self.tabs.len() {
            self.active = self.active.saturating_sub(1);
        }
        if self.tabs.is_empty() {
            self.visible = false;
        }
        cx.notify();
    }

    pub fn set_palette(&mut self, palette: Palette) {
        if self.palette != palette {
            self.palette = palette;
            for session in self.tabs.iter().filter_map(Tab::session) {
                session.set_palette(palette);
            }
        }
    }

    /// Programs that would be ended together with the tab of the repository.
    pub fn at_stake(&self) -> Vec<Work> {
        self.tabs
            .iter()
            .filter_map(|tab| {
                let session = tab.session()?.clone();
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

/// Closes a tab, after a question when a program still runs in it.
pub fn request_close(terminals: &Entity<Terminals>, id: u64, window: &mut Window, cx: &mut App) {
    let state = terminals.read(cx);
    let job = state
        .position(id)
        .and_then(|ix| state.tabs.get(ix))
        .and_then(Tab::job);
    let Some(job) = job else {
        terminals.update(cx, |terminals, cx| terminals.close(id, cx));
        return;
    };
    let terminals = terminals.downgrade();
    confirm(
        Confirmation {
            title: t!("desktop.terminal.close_title"),
            effect: t!("desktop.terminal.close_effect", name = job),
            scope: t!("desktop.terminal.close_scope"),
            undo: t!("desktop.terminal.close_undo"),
            confirm: t!("desktop.terminal.close_confirm"),
        },
        window,
        cx,
        move |_, cx| {
            let _ = terminals.update(cx, |terminals, cx| terminals.close(id, cx));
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
