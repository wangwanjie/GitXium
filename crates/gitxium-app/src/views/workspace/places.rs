//! Going back and forward between the places the user has looked at.

use gpui_kit::{Context, Entity, Window};

use super::{
    super::{
        history::{HistoryPlace, HistoryView},
        journal::JournalPlace,
    },
    FilePage, OpenFile, Page, Workspace,
};
use crate::settings::settings;

/// Each place keeps its views, so the number is a limit on memory too.
const MAX_PLACES: usize = 20;

#[derive(Clone)]
struct Place {
    page: Page,
    file: Option<OpenFile>,
    /// State of the commit list that was on screen, if there was one.
    history: Option<(Entity<HistoryView>, HistoryPlace)>,
    /// The tab of the operations page, if that was on screen.
    journal: Option<JournalPlace>,
}

impl Place {
    fn is_same(&self, other: &Self) -> bool {
        let same_file = match (&self.file, &other.file) {
            (Some(one), Some(other)) => one.view.id() == other.view.id(),
            (None, None) => true,
            _ => false,
        };
        let same_history = match (&self.history, &other.history) {
            (Some((_, one)), Some((_, other))) => one.is_same(other),
            (None, None) => true,
            _ => false,
        };
        self.page == other.page && same_file && same_history && self.journal == other.journal
    }
}

#[derive(Default)]
pub(super) struct Places {
    back: Vec<Place>,
    forward: Vec<Place>,
}

fn push(places: &mut Vec<Place>, place: Place) {
    if places.last().is_some_and(|last| last.is_same(&place)) {
        return;
    }
    places.push(place);
    let extra = places.len().saturating_sub(MAX_PLACES);
    places.drain(..extra);
}

impl Workspace {
    pub(super) fn shown_history(&self) -> Option<Entity<HistoryView>> {
        match (&self.file, self.page) {
            (Some(file), _) => match &file.view {
                FilePage::History(view) => Some(view.clone()),
                _ => None,
            },
            (None, Page::History) => Some(self.professional.as_ref()?.history.clone()),
            _ => None,
        }
    }

    fn place(&self, cx: &Context<Self>) -> Place {
        let history = self.shown_history();
        Place {
            page: self.page,
            journal: (self.page == Page::Journal).then(|| self.journal.read(cx).place(cx)),
            file: self.file.clone(),
            history: history.map(|view| {
                let place = view.read(cx).place(cx);
                (view, place)
            }),
        }
    }

    /// Remembers what is on screen. Has to run before something else is shown.
    pub(super) fn leave(&mut self, cx: &mut Context<Self>) {
        // Simple mode has nothing to come back to: its pages are always one click away
        if !settings(cx).simple {
            let place = self.place(cx);
            push(&mut self.places.back, place);
            self.places.forward.clear();
        }
    }

    /// The same for a step within a commit list, which reports where it was.
    pub(super) fn left(&mut self, view: Entity<HistoryView>, history: HistoryPlace, cx: &mut Context<Self>) {
        let place = Place {
            page: self.page,
            file: self.file.clone(),
            history: Some((view, history)),
            journal: None,
        };
        push(&mut self.places.back, place);
        self.places.forward.clear();
        cx.notify();
    }

    /// The same for the tabs of the operations page.
    pub(super) fn left_journal(&mut self, journal: JournalPlace, cx: &mut Context<Self>) {
        if settings(cx).simple {
            return;
        }
        let place = Place {
            page: self.page,
            file: None,
            history: None,
            journal: Some(journal),
        };
        push(&mut self.places.back, place);
        self.places.forward.clear();
        cx.notify();
    }

    pub(super) fn forget_places(&mut self) {
        self.places = Places::default();
    }

    pub(super) fn can_go(&self, back: bool) -> bool {
        let places = if back {
            &self.places.back
        } else {
            &self.places.forward
        };
        !places.is_empty()
    }

    /// Returns whether there was a place to go to.
    pub(super) fn go(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if settings(cx).simple {
            return false;
        }
        let current = self.place(cx);
        let next = loop {
            let places = if back {
                &mut self.places.back
            } else {
                &mut self.places.forward
            };
            match places.pop() {
                // Already returned to by another way, for example with Esc
                Some(place) if place.is_same(&current) => {}
                Some(place) => break place,
                None => {
                    cx.notify();
                    return false;
                }
            }
        };
        push(
            if back {
                &mut self.places.forward
            } else {
                &mut self.places.back
            },
            current,
        );
        if let Some(place) = next.journal {
            self.journal.update(cx, |journal, cx| journal.restore(place, cx));
        }
        self.set_page(next.page, cx);
        self.file = next.file;
        if let Some((view, place)) = next.history {
            view.update(cx, |view, cx| view.restore(place, window, cx));
        }
        self.focus(window, cx);
        cx.notify();
        true
    }
}
