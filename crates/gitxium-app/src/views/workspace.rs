//! One open repository: chooses the views for the current mode and carries out repository commands.

use std::rc::Rc;

use gitxium_i18n::t;
use gpui_kit::component::{WindowExt as _, notification::Notification};
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Styled as _, Subscription, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Sizable as _,
        button::{Button, ButtonVariants as _},
        h_flex,
        resizable::{h_resizable, resizable_panel},
        tab::{Tab, TabBar},
        v_flex,
    },
    div, px,
};

use super::{
    blame::{BlameEvent, BlameView},
    changes::ChangesView,
    commit_box::CommitBox,
    history::HistoryView,
    journal::JournalView,
    luggage::{Luggage, TabView},
    rescue::{RescueEvent, RescueView, Section},
    sequence,
    sidebar::{Page, Sidebar, SidebarEvent},
    simple::{Include, SimpleChanges, TimelineView},
    sync_status, toolbar,
};
use crate::{
    actions::{
        Dismiss, perform, registry,
        target::{Files, Kind, Object, Target},
    },
    closing::{Stop, Work},
    format,
    icons::IconName,
    settings::{AppSettings, settings},
    state::RepoState,
};

/// The files or the commit that commands act on by default are no longer the same.
pub struct SelectionChanged;

struct Professional {
    sidebar: Entity<Sidebar>,
    changes: Entity<ChangesView>,
    history: Entity<HistoryView>,
    _subscriptions: Vec<Subscription>,
}

struct Simple {
    changes: Entity<SimpleChanges>,
    timeline: Entity<TimelineView>,
    _subscriptions: [Subscription; 2],
}

/// A page about one file, shown over the current page until it is closed.
enum FilePage {
    Blame(Entity<BlameView>),
    History(Entity<HistoryView>),
}

pub struct Workspace {
    pub state: Entity<RepoState>,
    pub page: Page,
    // Each mode's views are created on first use: most people only ever use one of them
    professional: Option<Professional>,
    simple: Option<Simple>,
    journal: Entity<JournalView>,
    rescue: Entity<RescueView>,
    file_page: Option<(String, FilePage)>,
    /// What this tab brought from another window and what the views of a mode have not taken yet.
    luggage: Luggage,
    _file_subscriptions: Vec<Subscription>,
}

impl EventEmitter<SelectionChanged> for Workspace {}

impl Workspace {
    pub fn new(
        state: Entity<RepoState>,
        luggage: Luggage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        state.update(cx, |state, _| state.widths = luggage.view.widths);
        cx.observe(&state, |_, _, cx| cx.notify()).detach();
        cx.observe_global_in::<AppSettings>(window, |this, window, cx| {
            this.ensure_mode(window, cx);
            cx.notify();
        })
        .detach();
        let journal = cx.new(|cx| JournalView::new(state.clone(), cx));
        let rescue = cx.new(|cx| RescueView::new(state.clone(), cx));
        cx.subscribe_in(
            &rescue,
            window,
            |this, _, event: &RescueEvent, window, cx| match event {
                RescueEvent::OpenPath(path) => {
                    let target = Target::outside(Object::Project(path.clone()));
                    perform(&registry::OPEN_PROJECT, Some(target), window, cx);
                }
                RescueEvent::Reveal(id) => this.reveal(id, window, cx),
            },
        )
        .detach();
        let mut this = Self {
            state,
            page: luggage.view.page,
            professional: None,
            simple: None,
            journal,
            rescue,
            file_page: None,
            luggage,
            _file_subscriptions: Vec::new(),
        };
        this.ensure_mode(window, cx);
        this.rescue
            .update(cx, |rescue, cx| rescue.set_active(this.page == Page::Rescue, cx));
        this
    }

    /// Where the user is, in terms that survive the views.
    pub fn view(&self, cx: &App) -> TabView {
        let mut view = self.luggage.view.clone();
        view.page = self.page;
        view.widths = self.state.read(cx).widths;
        if let Some(views) = &self.professional {
            views.history.read(cx).describe(&mut view, cx);
        }
        // Both modes list the changes, and the one in use knows which file is meant
        if settings(cx).simple {
            if let Some(simple) = &self.simple {
                simple.changes.read(cx).describe(&mut view, cx);
            }
        } else if let Some(views) = &self.professional {
            views.changes.read(cx).describe(&mut view);
        }
        view
    }

    /// Everything the user would miss in another window. What was never unpacked travels on.
    pub fn pack(&mut self, cx: &mut App) -> Luggage {
        let state = self.state.clone();
        state.update(cx, |state, cx| state.leave_window(cx));
        let simple = self.simple.as_ref();
        let professional = self.professional.as_ref();
        Luggage {
            view: self.view(cx),
            simple: simple
                .map(|views| views.changes.read(cx).pack(cx))
                .or_else(|| self.luggage.simple.take()),
            professional: professional
                .map(|views| views.changes.read(cx).pack(cx))
                .or_else(|| self.luggage.professional.take()),
        }
    }

    /// Saving a version, writing a message or saving the result of a conflict is still going on in one of the views.
    pub fn is_working(&self, cx: &App) -> bool {
        let simple = self.simple.as_ref();
        let professional = self.professional.as_ref();
        simple.is_some_and(|views| views.changes.read(cx).is_working(cx))
            || professional.is_some_and(|views| views.changes.read(cx).is_working(cx))
    }

    /// What would be interrupted or lost if this tab went away now.
    pub fn at_stake(&self, cx: &App) -> Vec<Work> {
        let state = self.state.read(cx);
        let mut all: Vec<Work> = state
            .running
            .iter()
            .filter(|running| !running.op.only_looks())
            .map(|running| {
                let cancel = running.cancel.clone();
                // Only long operations listen to it; the others are over before anyone could stop them
                let stop = running
                    .op
                    .long
                    .then(|| -> Stop { Rc::new(move |_| cancel.cancel()) });
                Work::running(toolbar::op_name(running.op.name, cx), stop)
            })
            .collect();
        for commit_box in self.commit_boxes(cx) {
            all.extend(CommitBox::at_stake(commit_box, cx));
        }
        // What a mode that is not in use has not unpacked is written work all the same
        let packed = [
            self.luggage.simple.as_ref().map(|work| &work.message),
            self.luggage.professional.as_ref().map(|work| &work.message),
        ];
        if packed.into_iter().flatten().any(|draft| draft.is_written()) {
            all.push(Work::unsaved(t!("app.closing.message")));
        }
        let open = state.status().map(|status| status.conflicts.as_slice());
        all.extend(open.unwrap_or_default().iter().filter_map(|file| {
            let draft = state.conflict_drafts.get(&file.path)?;
            let touched = draft.read(cx).touched;
            touched.then(|| Work::unsaved(t!("app.closing.conflict", name = file.path)))
        }));
        if state.unsaved_plan.as_ref().is_some_and(|unsaved| unsaved(cx)) {
            all.push(Work::unsaved(t!("app.closing.plan")));
        }
        all
    }

    fn commit_boxes<'a>(&'a self, cx: &'a App) -> impl Iterator<Item = &'a Entity<CommitBox>> {
        let simple = self.simple.iter().map(|views| &views.changes.read(cx).commit_box);
        let professional = self
            .professional
            .iter()
            .map(|views| &views.changes.read(cx).commit_box);
        simple.chain(professional)
    }

    fn ensure_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if settings(cx).simple {
            if self.simple.is_none() {
                let changes = cx.new(|cx| SimpleChanges::new(self.state.clone(), window, cx));
                let (view, work) = (self.luggage.view.clone(), self.luggage.simple.take());
                changes.update(cx, |changes, cx| changes.unpack(&view, work, window, cx));
                let timeline = cx.new(|cx| TimelineView::new(self.state.clone(), cx));
                let subscriptions = [
                    cx.observe(&changes, |_, _, cx| cx.emit(SelectionChanged)),
                    cx.observe(&timeline, |_, _, cx| cx.emit(SelectionChanged)),
                ];
                self.simple = Some(Simple {
                    changes,
                    timeline,
                    _subscriptions: subscriptions,
                });
            }
        } else if self.professional.is_none() {
            let sidebar = cx.new(|cx| Sidebar::new(self.state.clone(), cx));
            sidebar.update(cx, |sidebar, cx| sidebar.set_page(self.page, cx));
            let changes = cx.new(|cx| ChangesView::new(self.state.clone(), window, cx));
            let history = cx.new(|cx| HistoryView::new(self.state.clone(), None, window, cx));
            let (view, work) = (self.luggage.view.clone(), self.luggage.professional.take());
            changes.update(cx, |changes, cx| changes.unpack(&view, work, window, cx));
            history.update(cx, |history, cx| history.unpack(&view, window, cx));
            let subscriptions = vec![
                cx.subscribe_in(
                    &sidebar,
                    window,
                    |this, _, event: &SidebarEvent, window, cx| match event {
                        SidebarEvent::Open(page) => this.show(*page, window, cx),
                        SidebarEvent::Reveal(id) => this.reveal(id, window, cx),
                    },
                ),
                cx.observe(&changes, |_, _, cx| cx.emit(SelectionChanged)),
                cx.observe(&history, |_, _, cx| cx.emit(SelectionChanged)),
            ];
            self.professional = Some(Professional {
                sidebar,
                changes,
                history,
                _subscriptions: subscriptions,
            });
        }
    }

    pub fn show(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.close_file_page();
        self.rescue
            .update(cx, |rescue, cx| rescue.set_active(page == Page::Rescue, cx));
        if let Some(professional) = &self.professional {
            professional
                .sidebar
                .update(cx, |sidebar, cx| sidebar.set_page(page, cx));
        }
        self.focus(window, cx);
        cx.notify();
    }

    pub fn show_rescue(&mut self, section: Section, window: &mut Window, cx: &mut Context<Self>) {
        self.rescue
            .update(cx, |rescue, cx| rescue.set_section(section, cx));
        self.show(Page::Rescue, window, cx);
    }

    /// Gives the current page the keyboard.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        if self.page == Page::Journal {
            self.journal.update(cx, |journal, cx| journal.focus(window, cx));
        } else if self.page == Page::Rescue {
            self.rescue.update(cx, |rescue, cx| rescue.focus(window, cx));
        } else if settings(cx).simple {
            if let Some(simple) = &self.simple {
                match self.page {
                    Page::Changes => simple.changes.update(cx, |view, cx| view.focus(window, cx)),
                    _ => simple.timeline.update(cx, |view, cx| view.focus(window, cx)),
                }
            }
        } else if let Some(professional) = &self.professional {
            match self.page {
                Page::Changes => professional.changes.update(cx, |view, cx| view.focus(window, cx)),
                _ => professional.history.update(cx, |view, cx| view.focus(window, cx)),
            }
        }
    }

    pub fn reveal_head(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let head = self
            .state
            .read(cx)
            .status()
            .and_then(|status| status.head.clone());
        if let Some(head) = head {
            self.reveal(&head, window, cx);
        }
    }

    pub fn reveal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::History, window, cx);
        if let Some(professional) = &self.professional {
            professional
                .history
                .update(cx, |history, cx| history.reveal(id, cx));
        }
    }

    /// Opens the journal at one entry.
    pub fn reveal_entry(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show(Page::Journal, window, cx);
        self.journal.update(cx, |journal, cx| journal.reveal(id, cx));
    }

    /// Ticks files in simple mode's list.
    pub fn include(&mut self, files: &Files, include: Include, cx: &mut Context<Self>) {
        if let Some(simple) = &self.simple {
            simple
                .changes
                .update(cx, |changes, cx| changes.include(files, include, cx));
        }
    }

    pub fn show_blame(&mut self, files: &Files, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = files.single().map(|file| file.path.clone()) else {
            return;
        };
        let blame = cx.new(|cx| BlameView::new(self.state.clone(), path.clone(), files.line, cx));
        self._file_subscriptions = vec![cx.subscribe_in(
            &blame,
            window,
            |this, _, event: &BlameEvent, window, cx| match event {
                BlameEvent::SelectCommit(id) => this.reveal(id, window, cx),
            },
        )];
        blame.update(cx, |blame, cx| blame.focus(window, cx));
        self.file_page = Some((path, FilePage::Blame(blame)));
        cx.notify();
    }

    pub fn show_file_history(&mut self, files: &Files, window: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = files.single().map(|file| file.path.clone()) else {
            return;
        };
        let history = cx.new(|cx| HistoryView::new(self.state.clone(), Some(path.clone()), window, cx));
        self._file_subscriptions.clear();
        history.update(cx, |history, cx| history.focus(window, cx));
        self.file_page = Some((path, FilePage::History(history)));
        cx.notify();
    }

    fn close_file_page(&mut self) -> bool {
        self._file_subscriptions.clear();
        self.file_page.take().is_some()
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_file_page() {
            self.focus(window, cx);
            cx.notify();
        } else if self.page == Page::Rescue {
            self.show(Page::Journal, window, cx);
        }
    }

    /// Finds within the page on show; it never leads to another one.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let simple = self.simple.as_ref().filter(|_| settings(cx).simple);
        let professional = self.professional.as_ref().filter(|_| !settings(cx).simple);
        match (&self.file_page, self.page) {
            (Some((_, FilePage::History(history))), _) => {
                history.update(cx, |history, cx| history.search(window, cx));
            }
            (None, Page::Changes) => {
                if let Some(views) = simple {
                    views.changes.update(cx, |changes, cx| changes.search(window, cx));
                } else if let Some(views) = professional {
                    views.changes.update(cx, |changes, cx| changes.search(window, cx));
                }
            }
            (None, Page::History) => {
                if let Some(views) = simple {
                    views
                        .timeline
                        .update(cx, |timeline, cx| timeline.search(window, cx));
                } else if let Some(views) = professional {
                    views.history.update(cx, |history, cx| history.search(window, cx));
                }
            }
            (None, Page::Journal) => {
                self.journal.update(cx, |journal, cx| journal.search(window, cx));
            }
            (Some((_, FilePage::Blame(_))), _) | (None, Page::Rescue) => {
                struct NothingToFind;
                let notice = Notification::info(t!("app.find.unavailable"));
                window.push_notification(notice.id::<NothingToFind>(), cx);
            }
        }
    }

    /// Commits from the changes page. Elsewhere it only leads there: a draft from earlier is not on screen,
    /// so nobody could have agreed to it.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let elsewhere = self.page != Page::Changes || self.file_page.is_some();
        if elsewhere {
            self.show(Page::Changes, window, cx);
        }
        if let Some(commit_box) = self.commit_box(cx) {
            commit_box.update(cx, |commit_box, cx| {
                if elsewhere {
                    commit_box.focus(window, cx);
                } else if !commit_box.is_composing(window, cx) {
                    commit_box.commit(window, cx);
                }
            });
        }
    }

    /// The commit box of the current mode, once its page was opened.
    pub fn commit_box(&self, cx: &App) -> Option<Entity<CommitBox>> {
        if settings(cx).simple {
            self.simple
                .as_ref()
                .map(|simple| simple.changes.read(cx).commit_box.clone())
        } else {
            self.professional
                .as_ref()
                .map(|views| views.changes.read(cx).commit_box.clone())
        }
    }

    #[cfg(test)]
    pub fn commit_message(&self, cx: &App) -> String {
        self.commit_box(cx)
            .map(|commit_box| commit_box.read(cx).message(cx))
            .unwrap_or_default()
    }

    /// Texts copied into input fields must follow a language or mode change.
    pub fn relabel(&self, window: &mut Window, cx: &mut Context<Self>) {
        let boxes: Vec<_> = self.commit_boxes(cx).cloned().collect();
        if let Some(professional) = &self.professional {
            professional
                .history
                .update(cx, |history, cx| history.relabel(window, cx));
        }
        for commit_box in boxes {
            commit_box.update(cx, |commit_box, cx| commit_box.relabel(window, cx));
        }
    }

    /// The object a command acts on when it is not started from a menu. `None` when nothing is selected.
    pub fn selection(&self, kind: Kind, _: &Window, cx: &App) -> Option<Object> {
        let object = match self.page {
            Page::Changes if self.file_page.is_none() => {
                if settings(cx).simple {
                    self.simple.as_ref()?.changes.read(cx).selection()
                } else {
                    self.professional.as_ref()?.changes.read(cx).selection()
                }
            }
            Page::History => {
                if settings(cx).simple {
                    self.simple.as_ref()?.timeline.read(cx).selection()
                } else {
                    self.professional.as_ref()?.history.read(cx).selection()
                }
            }
            _ => None,
        };
        object.filter(|object| object.kind() == kind)
    }

    /// "Back" is the only command of the workspace that depends on the focus. All others are in the registry.
    pub fn attach<E: gpui_kit::InteractiveElement>(this: &Entity<Self>, element: E) -> E {
        let workspace = this.clone();
        element.on_action(move |_: &Dismiss, window, cx| {
            workspace.update(cx, |this, cx| this.dismiss(window, cx));
        })
    }

    fn render_file_page(&self, path: &str, page: &FilePage, cx: &mut Context<Self>) -> AnyElement {
        let (title, body) = match page {
            FilePage::Blame(view) => (
                t!("app.blame.title", name = format::split_path(path).1),
                view.clone().into_any_element(),
            ),
            FilePage::History(view) => (
                t!("app.file.history_of", name = format::split_path(path).1),
                view.clone().into_any_element(),
            ),
        };
        v_flex()
            .size_full()
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .px_2()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        Button::new("close-file-page")
                            .small()
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .label(t!("app.common.back"))
                            .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
                    )
                    .child(div().min_w_0().truncate().text_sm().child(title)),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    fn render_simple(&self, simple: &Simple) -> AnyElement {
        match self.page {
            Page::Changes => simple.changes.clone().into_any_element(),
            Page::History => simple.timeline.clone().into_any_element(),
            Page::Journal => self.journal.clone().into_any_element(),
            Page::Rescue => self.rescue.clone().into_any_element(),
        }
    }

    fn render_professional(&self, views: &Professional, cx: &mut Context<Self>) -> AnyElement {
        let main = match (&self.file_page, self.page) {
            (Some((path, page)), _) => self.render_file_page(path, page, cx),
            (None, Page::Changes) => views.changes.clone().into_any_element(),
            (None, Page::History) => views.history.clone().into_any_element(),
            (None, Page::Journal) => self.journal.clone().into_any_element(),
            (None, Page::Rescue) => self.rescue.clone().into_any_element(),
        };
        let repo = self.state.clone();
        let sidebar_width = repo.read(cx).widths.sidebar.unwrap_or(settings(cx).sidebar_width);
        h_resizable("workspace-split")
            .on_resize(move |state, _, cx| {
                if let Some(width) = state.read(cx).sizes().first().copied() {
                    let width = f32::from(width);
                    repo.update(cx, |repo, cx| {
                        repo.set_widths(
                            cx,
                            |widths| widths.sidebar = Some(width),
                            |settings| settings.sidebar_width = width,
                        );
                    });
                }
            })
            .child(
                resizable_panel()
                    .size(px(sidebar_width))
                    .size_range(px(170.)..px(420.))
                    .child(views.sidebar.clone()),
            )
            .child(resizable_panel().size_range(px(500.)..px(10_000.)).child(main))
            .into_any_element()
    }

    fn render_simple_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let pages = [Page::Changes, Page::History, Page::Journal];
        let shown = match self.page {
            Page::Rescue => Page::Journal,
            page => page,
        };
        TabBar::new("simple-pages")
            .segmented()
            .small()
            .selected_index(pages.iter().position(|page| *page == shown).unwrap_or(0))
            .child(Tab::new().label(t!("app.simple.changes")))
            .child(Tab::new().label(t!("app.simple.timeline")))
            .child(Tab::new().label(t!("app.nav.journal")))
            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                if let Some(page) = pages.get(*ix) {
                    this.show(*page, window, cx);
                }
            }))
            .into_any_element()
    }
}

impl Render for Workspace {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let simple = settings(cx).simple;
        let nav = simple.then(|| self.render_simple_nav(cx));
        let body = match (&self.simple, &self.professional) {
            (Some(views), _) if simple => self.render_simple(views),
            (_, Some(views)) if !simple => self.render_professional(views, cx),
            _ => div().into_any_element(),
        };
        v_flex()
            .id("workspace")
            .test_support()
            .size_full()
            .child(toolbar::toolbar(&self.state, nav, cx))
            .children(toolbar::ongoing_banner(&self.state, cx))
            .children(sequence::panel(&self.state, cx))
            .children(sync_status::banner(&self.state, cx))
            .child(div().flex_1().min_h_0().child(body))
            .child(toolbar::status_bar(&self.state, cx))
    }
}
