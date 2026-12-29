//! Going back and forward between the places the user has looked at.

use std::rc::Rc;

use gpui_kit::{App, Context, Entity, Window};

use super::{
    super::{
        history::{HistoryPlace, HistoryView},
        journal::JournalPlace,
    },
    FilePage, FileSpec, OpenFile, Page, Subject, Workspace,
};
use crate::settings::settings;

/// Each place keeps its views, so the number is a limit on memory too.
const MAX_PLACES: usize = 20;

/// A page about a file, whose view is only made again when somebody goes there after a move to another window.
#[derive(Clone)]
enum FileAt {
    Open(OpenFile),
    Packed(Rc<FileSpec>),
}

impl FileAt {
    /// Stays the same for as long as the page exists, whichever views show it.
    fn spec(&self) -> &Rc<FileSpec> {
        match self {
            Self::Open(file) => &file.spec,
            Self::Packed(spec) => spec,
        }
    }
}

#[derive(Clone)]
struct Place {
    page: Page,
    file: Option<FileAt>,
    /// State of the commit list that was on screen, if there was one. Without a view it is the one of this place.
    history: Option<(Option<Entity<HistoryView>>, HistoryPlace)>,
    /// The tab of the operations page, if that was on screen.
    journal: Option<JournalPlace>,
}

impl Place {
    fn is_same(&self, other: &Self) -> bool {
        let same_file = match (&self.file, &other.file) {
            (Some(one), Some(other)) => Rc::ptr_eq(one.spec(), other.spec()),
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

/// The places of a tab on its way to another window, without anything that belongs to the old one.
#[derive(Default)]
pub struct Trail {
    places: Places,
    /// The page about a file that is in front, and where its commit list is.
    file: Option<(Rc<FileSpec>, Option<HistoryPlace>)>,
}

fn push(places: &mut Vec<Place>, place: Place) {
    if places.last().is_some_and(|last| last.is_same(&place)) {
        return;
    }
    places.push(place);
    let extra = places.len().saturating_sub(MAX_PLACES);
    places.drain(..extra);
}

impl OpenFile {
    /// What the page shows now, which may differ from what it was opened with.
    pub(super) fn current_spec(&self, cx: &App) -> Rc<FileSpec> {
        match &self.view {
            // The user may have swapped its sides
            FilePage::Compare(view) => {
                let (from, to) = view.read(cx).ends();
                Rc::new(FileSpec {
                    path: self.spec.path.clone(),
                    subject: Subject::Compare(from, to),
                })
            }
            // Another branch may have been chosen
            FilePage::Reflog(view) => Rc::new(FileSpec {
                path: self.spec.path.clone(),
                subject: Subject::Reflog(view.read(cx).name().to_owned()),
            }),
            _ => self.spec.clone(),
        }
    }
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
            file: self.file.clone().map(FileAt::Open),
            history: history.map(|view| {
                let place = view.read(cx).place(cx);
                (Some(view), place)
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
            file: self.file.clone().map(FileAt::Open),
            history: Some((Some(view), history)),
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
        self.file = next.file.map(|file| match file {
            FileAt::Open(file) => file,
            FileAt::Packed(spec) => self.unpack_file(spec, window, cx),
        });
        if let Some((view, place)) = next.history
            && let Some(view) = view.or_else(|| self.shown_history())
        {
            view.update(cx, |view, cx| view.restore(place, window, cx));
        }
        self.focus(window, cx);
        cx.notify();
        true
    }

    /// Makes the view of a page again, for all places that lead to it.
    fn unpack_file(&mut self, spec: Rc<FileSpec>, window: &mut Window, cx: &mut Context<Self>) -> OpenFile {
        let file = self.build_file(spec, window, cx);
        let places = self.places.back.iter_mut().chain(&mut self.places.forward);
        for at in places.filter_map(|place| place.file.as_mut()) {
            if Rc::ptr_eq(at.spec(), &file.spec) {
                *at = FileAt::Open(file.clone());
            }
        }
        file
    }

    pub(super) fn pack_trail(&self, cx: &App) -> Trail {
        // Every place of a page keeps pointing to the same description, also when that has to be a new one
        let mut turned: Vec<(Rc<FileSpec>, Rc<FileSpec>)> = Vec::new();
        let mut pack = |file: &OpenFile| {
            if let Some((_, spec)) = turned.iter().find(|(old, _)| Rc::ptr_eq(old, &file.spec)) {
                return spec.clone();
            }
            let spec = file.current_spec(cx);
            turned.push((file.spec.clone(), spec.clone()));
            spec
        };
        let front = self.file.as_ref().map(|file| {
            let history = match &file.view {
                FilePage::History(view) => Some(view.read(cx).place(cx)),
                _ => None,
            };
            (pack(file), history)
        });
        let mut pack_all = |places: &[Place]| -> Vec<Place> {
            let places = places.iter().cloned();
            places
                .map(|place| Place {
                    file: place.file.map(|file| match file {
                        FileAt::Open(file) => FileAt::Packed(pack(&file)),
                        packed => packed,
                    }),
                    history: place.history.map(|(_, history)| (None, history)),
                    ..place
                })
                .collect()
        };
        Trail {
            places: Places {
                back: pack_all(&self.places.back),
                forward: pack_all(&self.places.forward),
            },
            file: front,
        }
    }

    /// Professional mode only: the other one has no places. After a restart there is no trail, only the page about a
    /// file that was open last.
    pub(super) fn unpack_trail(
        &mut self,
        trail: Trail,
        over: Option<FileSpec>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.places = trail.places;
        let file = trail.file.or_else(|| Some((Rc::new(over?), None)));
        if let Some((spec, history)) = file {
            let file = self.unpack_file(spec, window, cx);
            if let (FilePage::History(view), Some(place)) = (&file.view, history) {
                view.update(cx, |view, cx| view.restore(place, window, cx));
            }
            self.file = Some(file);
        }
    }
}
