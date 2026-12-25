//! One terminal tab: its screens, how they share the area and what the tab is called.

use std::{rc::Rc, time::Instant};

use gitxium_i18n::t;
use gitxium_terminal::Session;

use super::layout::Layout;

pub enum Life {
    Starting,
    Running(Rc<Session>),
    /// Its last output can still be read.
    Ended(Rc<Session>, Option<i32>),
    Failed(String),
}

/// One shell with its screen.
pub struct Pane {
    pub id: u64,
    /// As set by the shell, usually the folder or the program.
    pub(super) title: Option<String>,
    pub life: Life,
    pub(super) started: Instant,
}

impl Pane {
    pub(super) fn new(id: u64) -> Self {
        Self {
            id,
            title: None,
            life: Life::Starting,
            started: Instant::now(),
        }
    }

    pub fn session(&self) -> Option<&Rc<Session>> {
        match &self.life {
            Life::Running(session) | Life::Ended(session, _) => Some(session),
            Life::Starting | Life::Failed(_) => None,
        }
    }
}

pub struct Tab {
    pub id: u64,
    number: usize,
    /// Given by the user, and then the shell has no say any more.
    pub(super) given: Option<String>,
    pub layout: Layout,
    /// In the order they were opened.
    pub(super) panes: Vec<Pane>,
    pub(super) active: u64,
    /// The bell rang while nobody looked.
    pub rang: bool,
}

impl Tab {
    pub(super) fn new(id: u64, number: usize, pane: Pane) -> Self {
        Self {
            id,
            number,
            given: None,
            layout: Layout::new(pane.id),
            active: pane.id,
            panes: vec![pane],
            rang: false,
        }
    }

    pub(super) fn number(&self) -> usize {
        self.number
    }

    pub fn name(&self) -> String {
        let title = self.active_pane().and_then(|pane| pane.title.as_ref());
        self.given
            .as_ref()
            .or(title)
            .cloned()
            .unwrap_or_else(|| t!("desktop.terminal.name", number = self.number))
    }

    pub fn panes(&self) -> &[Pane] {
        &self.panes
    }

    pub fn pane(&self, id: u64) -> Option<&Pane> {
        self.panes.iter().find(|pane| pane.id == id)
    }

    /// The one that has or gets the keyboard.
    pub fn active_pane(&self) -> Option<&Pane> {
        self.pane(self.active)
    }

    /// Programs that closing would interrupt.
    pub fn jobs(&self) -> Vec<String> {
        self.panes
            .iter()
            .filter_map(|pane| pane.session()?.job())
            .collect()
    }
}
