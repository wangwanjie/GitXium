//! What the user did in a period, across the repositories of the home page: their commits to pick from, and the report
//! made of them. Takes the place of the list of repositories.

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
};

use futures::StreamExt as _;
use gitxium_core::{
    model::Oid,
    recap::{
        Entry, Outcome, Period, Place, Preferences, Recap, RepoRecap, Request, Span, gather,
        text::{self, Arrange, Format, Labels, Style},
    },
    runner::Cancel,
};
use gitxium_i18n::{t, translate};
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FocusHandle,
    InteractiveElement as _, IntoElement, ListAlignment, ListState, MouseButton, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _, StyledExt as _, WindowExt as _,
        button::{Button, ButtonVariants as _},
        checkbox::Checkbox,
        h_flex,
        menu::{DropdownMenu as _, PopupMenuItem},
        notification::Notification,
        scroll::{ScrollableElement as _, Scrollbar},
        spinner::Spinner,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};
use jiff::ZonedDateTime;

use super::{
    Home, HomeEvent,
    list::{Section, sections},
};
use crate::{
    actions::{
        Activate, Dismiss, LIST_CONTEXT, QuickPreview, SelectFirst, SelectLast, SelectNext, SelectPrevious,
        registry,
    },
    ai,
    commands::project_name,
    dialogs::{self, Field, Prompt},
    format,
    icons::IconName,
    settings::{AppSettings, settings, update_settings},
    views::{common, explain, list},
};

/// About as high as a commit, for the scroll bar.
const ROW_HEIGHT: f32 = 30.;
const OVERDRAW: f32 = 200.;

pub enum RecapEvent {
    Close,
    /// Shows a commit in its repository.
    Open(PathBuf, Oid),
}

#[derive(Debug, Clone, PartialEq)]
enum Choice {
    Span(Span),
    Custom(Period),
}

/// The period as the user chose it. "Today" is another day when it is read again tomorrow.
fn period_of(choice: &Choice, cx: &App) -> Option<Period> {
    match choice {
        Choice::Span(span) => Period::of(*span, &now(cx)).ok(),
        Choice::Custom(period) => Some(period.clone()),
    }
}

#[cfg(not(test))]
fn now(_: &App) -> ZonedDateTime {
    ZonedDateTime::now()
}

/// What the clock says, instead of the one of this computer.
#[cfg(test)]
pub struct Clock(pub ZonedDateTime);

#[cfg(test)]
impl gpui_kit::Global for Clock {}

#[cfg(test)]
fn now(cx: &App) -> ZonedDateTime {
    cx.try_global::<Clock>()
        .map_or_else(ZonedDateTime::now, |clock| clock.0.clone())
}

/// What the commits depend on. Anything else only changes how they are shown.
#[derive(Debug, Clone, PartialEq)]
struct Basis {
    places: Vec<Place>,
    emails: Vec<String>,
    merges: bool,
}

/// A row of the page. Only those on screen are laid out.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    /// Index of the repository.
    Repo(usize),
    Day(String),
    /// Index of the repository, and the commit.
    Commit(usize, Arc<Entry>),
    SkippedHead,
    Skipped(usize),
}

#[derive(Default)]
struct Shown {
    recap: Option<Arc<Recap>>,
    lines: Vec<Line>,
}

/// Groups that a page of thousands of commits is laid out from. Runs in the background.
fn arrange(period: Period, outcomes: &[Arc<Outcome>]) -> Shown {
    let recap = Recap::assemble(period, outcomes.iter().map(|outcome| &**outcome));
    let one_day = recap.period.is_one_day();
    let mut lines = vec![];
    for (ix, repo) in recap.repositories.iter().enumerate() {
        if repo.days.is_empty() && repo.unfinished.is_empty() {
            continue;
        }
        lines.push(Line::Repo(ix));
        for day in &repo.days {
            if !one_day {
                lines.push(Line::Day(day.date.clone()));
            }
            let commits = day.commits.iter().cloned().map(Arc::new);
            lines.extend(commits.map(|commit| Line::Commit(ix, commit)));
        }
    }
    if !recap.skipped.is_empty() {
        lines.push(Line::SkippedHead);
        lines.extend((0..recap.skipped.len()).map(Line::Skipped));
    }
    Shown {
        recap: Some(Arc::new(recap)),
        lines,
    }
}

struct Reading {
    done: usize,
    total: usize,
    cancel: Cancel,
    _task: Task<()>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

pub struct RecapPage {
    choice: Choice,
    /// The days that `outcomes` are about. Another day may have begun since.
    period: Option<Period>,
    basis: Basis,
    /// By folder.
    outcomes: HashMap<PathBuf, Arc<Outcome>>,
    reading: Option<Reading>,
    shown: Shown,
    /// The newest request to arrange what was read; an older one is dropped with its task.
    arranging: Option<Task<()>>,
    /// Commits that do not go into the report.
    left_out: HashSet<Oid>,
    /// How many do, out of how many.
    counts: (usize, usize),
    /// Index in the lines, for the keyboard.
    cursor: Option<usize>,
    scroll: ListState,
    focus: FocusHandle,
}

impl EventEmitter<RecapEvent> for RecapPage {}

/// The sections of the home page with their repositories. One that is in several is listed in the first.
fn groups(cx: &App) -> Vec<(Section, Vec<Place>)> {
    let settings = settings(cx);
    let mut seen = HashSet::new();
    sections(&settings.desktop.library, &settings.recent)
        .into_iter()
        .map(|(section, rows)| {
            let rows = rows.iter().filter(|row| seen.insert(row.path().to_owned()));
            let places = rows.map(|row| Place {
                path: row.path().to_owned(),
                name: project_name(row.path(), cx),
            });
            (section, places.collect::<Vec<_>>())
        })
        .filter(|(_, places)| !places.is_empty())
        .collect()
}

fn basis(cx: &App) -> Basis {
    let known = &settings(cx).recap;
    let places = groups(cx).into_iter().flat_map(|(_, places)| places);
    Basis {
        places: places
            .filter(|place| !known.left_out.contains(&place.path))
            .collect(),
        emails: known.emails.clone(),
        merges: known.merges,
    }
}

fn change(cx: &mut App, edit: impl FnOnce(&mut Preferences)) {
    update_settings(cx, |settings| edit(&mut settings.recap));
}

pub fn labels() -> Labels {
    Labels::read(|key| translate(key, &[]))
}

impl Home {
    pub fn open_recap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recap.is_none() {
            let page = cx.new(RecapPage::new);
            cx.subscribe_in(
                &page,
                window,
                |this, _, event: &RecapEvent, window, cx| match event {
                    RecapEvent::Close => this.close_recap(window, cx),
                    RecapEvent::Open(path, id) => cx.emit(HomeEvent::OpenCommit(path.clone(), id.clone())),
                },
            )
            .detach();
            self.recap = Some(page);
            cx.notify();
        }
        self.focus_list(window, cx);
    }

    pub(super) fn close_recap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.recap.take().is_some() {
            self.focus_list(window, cx);
            cx.notify();
        }
    }
}

impl RecapPage {
    fn new(cx: &mut Context<Self>) -> Self {
        cx.observe_global::<AppSettings>(Self::settings_changed).detach();
        let mut this = Self {
            choice: Choice::Span(Span::Today),
            period: None,
            basis: basis(cx),
            outcomes: HashMap::new(),
            reading: None,
            shown: Shown::default(),
            arranging: None,
            left_out: HashSet::new(),
            counts: (0, 0),
            cursor: None,
            scroll: ListState::new(0, ListAlignment::Top, px(OVERDRAW)),
            focus: cx.focus_handle().tab_stop(true),
        };
        this.read_again(cx);
        this
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// For when the page comes into view.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        if self.is_outdated(cx) {
            self.read_again(cx);
        } else if self.reading.is_none() {
            // There may be new commits. What is known stays on screen until then
            self.read(self.basis.places.clone(), cx);
        }
    }

    /// Whether the chosen days are others by now.
    fn is_outdated(&self, cx: &App) -> bool {
        period_of(&self.choice, cx) != self.period
    }

    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        let basis = basis(cx);
        if basis != self.basis {
            let same_question = basis.emails == self.basis.emails && basis.merges == self.basis.merges;
            self.basis = basis;
            if same_question && !self.is_outdated(cx) {
                // Only other repositories: what is known of the rest stays on screen
                self.read_missing(cx);
            } else {
                self.read_again(cx);
            }
        }
        cx.notify();
    }

    fn choose(&mut self, choice: Choice, cx: &mut Context<Self>) {
        self.choice = choice;
        self.read_again(cx);
    }

    /// Forgets what is known, for another period or because the repositories may have changed.
    fn read_again(&mut self, cx: &mut Context<Self>) {
        self.period = period_of(&self.choice, cx);
        self.outcomes.clear();
        self.shown = Shown::default();
        self.cursor = None;
        self.scroll.reset(0);
        self.read_missing(cx);
    }

    fn read_missing(&mut self, cx: &mut Context<Self>) {
        let missing = self.basis.places.iter();
        let missing = missing.filter(|place| !self.outcomes.contains_key(&place.path));
        self.read(missing.cloned().collect(), cx);
    }

    fn read(&mut self, places: Vec<Place>, cx: &mut Context<Self>) {
        self.reading = None;
        cx.notify();
        let Some(period) = self.period.clone() else {
            return;
        };
        let request = Request {
            places,
            period,
            emails: self.basis.emails.clone(),
            merges: self.basis.merges,
        };
        self.arrange_again(cx);
        if request.places.is_empty() {
            return;
        }
        let cancel = Cancel::new();
        let (sender, mut receiver) = futures::channel::mpsc::unbounded();
        let (total, stop) = (request.places.len(), cancel.clone());
        let work = cx.background_spawn(async move {
            // Cancelled is the only way it fails, and then nobody waits for it
            let _ = gather(&request, &stop, &mut |ix, outcome| {
                let path = request.places[ix].path.clone();
                let _ = sender.unbounded_send((path, Arc::new(outcome.clone())));
            });
        });
        let task = cx.spawn(async move |this, cx| {
            while let Some(first) = receiver.next().await {
                let mut found = vec![first];
                // Those that are ready at the same time are shown together
                while let Ok(next) = receiver.try_recv() {
                    found.push(next);
                }
                let _ = this.update(cx, |this, cx| {
                    if let Some(reading) = &mut this.reading {
                        reading.done += found.len();
                    }
                    this.outcomes.extend(found);
                    this.arrange_again(cx);
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(60))
                    .await;
            }
            work.await;
            let _ = this.update(cx, |this, cx| {
                this.reading = None;
                cx.notify();
            });
        });
        self.reading = Some(Reading {
            done: 0,
            total,
            cancel,
            _task: task,
        });
    }

    /// Shows what is known by now.
    fn arrange_again(&mut self, cx: &mut Context<Self>) {
        let Some(period) = self.period.clone() else {
            return;
        };
        let places = self.basis.places.iter();
        let outcomes: Vec<_> = places
            .filter_map(|place| self.outcomes.get(&place.path).cloned())
            .collect();
        let left_out = self.left_out.clone();
        let work = cx.background_spawn(async move {
            let shown = arrange(period, &outcomes);
            let counts = count(&shown, &left_out);
            (shown, counts)
        });
        self.arranging = Some(cx.spawn(async move |this, cx| {
            let (shown, counts) = work.await;
            let _ = this.update(cx, |this, cx| {
                this.show(shown);
                this.counts = counts;
                cx.notify();
            });
        }));
    }

    fn show(&mut self, shown: Shown) {
        let current = self.cursor.and_then(|ix| self.shown.lines.get(ix)).cloned();
        self.cursor = current.and_then(|line| {
            let Line::Commit(_, commit) = line else {
                return None;
            };
            let is_same = |line: &Line| matches!(line, Line::Commit(_, other) if other.id == commit.id);
            shown.lines.iter().position(is_same)
        });
        if self.shown.lines != shown.lines {
            let top = self.scroll.logical_scroll_top();
            self.scroll
                .reset_with_uniform_height(shown.lines.len(), px(ROW_HEIGHT));
            self.scroll.scroll_to(top);
        }
        self.shown = shown;
    }

    fn include(&mut self, ids: impl IntoIterator<Item = Oid>, wanted: bool, cx: &mut Context<Self>) {
        for id in ids {
            if wanted {
                self.left_out.remove(&id);
            } else {
                self.left_out.insert(id);
            }
        }
        self.counts = count(&self.shown, &self.left_out);
        cx.notify();
    }

    fn repo(&self, ix: usize) -> Option<&RepoRecap> {
        self.shown.recap.as_ref()?.repositories.get(ix)
    }

    // ---- The keyboard ----

    fn commit_at(&self, ix: usize) -> Option<(usize, &Arc<Entry>)> {
        match self.shown.lines.get(ix)? {
            Line::Commit(repo, commit) => Some((*repo, commit)),
            _ => None,
        }
    }

    fn go_to(&mut self, mut lines: impl Iterator<Item = usize>, cx: &mut Context<Self>) {
        if let Some(ix) = lines.find(|ix| self.commit_at(*ix).is_some()) {
            self.cursor = Some(ix);
            self.scroll.scroll_to_reveal_item(ix);
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.shown.lines.len();
        match self.cursor {
            Some(ix) if !forward => self.go_to((0..ix).rev(), cx),
            Some(ix) => self.go_to(ix + 1..count, cx),
            None => self.go_to(0..count, cx),
        }
    }

    fn toggle_current(&mut self, cx: &mut Context<Self>) {
        let current = self.cursor.and_then(|ix| self.commit_at(ix));
        if let Some(id) = current.map(|(_, commit)| commit.id.clone()) {
            let wanted = self.left_out.contains(&id);
            self.include([id], wanted, cx);
        }
    }

    fn open_line(&mut self, ix: usize, cx: &mut Context<Self>) {
        let target = self.commit_at(ix).and_then(|(repo, commit)| {
            let path = self.repo(repo)?.path.clone();
            Some((path, commit.id.clone()))
        });
        if let Some((path, id)) = target {
            self.cursor = Some(ix);
            cx.emit(RecapEvent::Open(path, id));
            cx.notify();
        }
    }

    // ---- The report ----

    fn style(format: Format, cx: &App) -> Style {
        let known = &settings(cx).recap;
        Style {
            arrange: known.arrange,
            unfinished: !known.without_unfinished,
            ..Style::new(format)
        }
    }

    /// Writes the report in the background and hands it over with the names of the repositories that are in it.
    fn write(
        &self,
        format: Format,
        window: &Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, String, Vec<String>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(recap) = self.shown.recap.clone() else {
            return;
        };
        let (left_out, style) = (self.left_out.clone(), Self::style(format, cx));
        let work = cx.background_spawn(async move {
            let recap = (*recap).clone().without(&left_out);
            let repos = recap.repositories.iter().filter(|repo| !repo.days.is_empty());
            let names = repos.map(|repo| repo.name.clone()).collect();
            (text::recap(&recap, &labels(), style), names)
        });
        cx.spawn_in(window, async move |this, cx| {
            let (text, names) = work.await;
            let _ = this.update_in(cx, |this, window, cx| then(this, text, names, window, cx));
        })
        .detach();
    }

    fn copy(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        self.write(format, window, cx, |_, text, _, window, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            window.push_notification(Notification::success(t!("recap.copied")), cx);
        });
    }

    /// Shows what a model would get. Nothing is sent before the user agrees to it.
    fn summarize(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !explain::is_ready(window, cx) {
            return;
        }
        self.write(Format::Markdown, window, cx, |_, text, names, window, cx| {
            let settings = settings(cx).ai.clone();
            // Looks through the whole text for secrets
            let question = cx.background_spawn(async move { ai::recap_question(&settings, names, &text) });
            cx.spawn_in(window, async move |_, cx| {
                let question = question.await;
                let _ = cx.update(|window, cx| explain::show(question, window, cx));
            })
            .detach();
        });
    }
}

fn count(shown: &Shown, left_out: &HashSet<Oid>) -> (usize, usize) {
    let commits = shown.lines.iter().filter_map(|line| match line {
        Line::Commit(_, commit) => Some(!left_out.contains(&commit.id)),
        _ => None,
    });
    commits.fold((0, 0), |(chosen, all), wanted| {
        (chosen + usize::from(wanted), all + 1)
    })
}

/// Asks for the first and the last day. `problem` explains why the last answer was refused.
fn ask_period(page: Entity<RecapPage>, days: [String; 2], refused: bool, window: &mut Window, cx: &mut App) {
    let [first, last] = days;
    let mut note = t!("recap.period.note");
    if refused {
        note = format!("{}\n{note}", t!("recap.period.invalid"));
    }
    let field = |label: String, value: String| {
        Field::new(label)
            .value(value)
            .placeholder(t!("app.filter.date_hint"))
    };
    dialogs::prompt(
        Prompt {
            title: t!("recap.period.title"),
            note: Some(note),
            fields: vec![
                field(t!("recap.period.from"), first),
                field(t!("recap.period.to"), last),
            ],
            toggles: vec![],
            submit: t!("recap.period.show"),
        },
        window,
        cx,
        move |answers, window, cx| {
            let days = [answers.text(0).to_owned(), answers.text(1).to_owned()];
            match Period::typed(&days[0], &days[1]) {
                Ok(period) => page.update(cx, |page, cx| page.choose(Choice::Custom(period), cx)),
                Err(_) => ask_period(page.clone(), days, true, window, cx),
            }
        },
    );
}

fn ask_emails(window: &mut Window, cx: &mut App) {
    let known = settings(cx).recap.emails.join(", ");
    dialogs::prompt(
        Prompt {
            title: t!("recap.emails_title"),
            note: Some(t!("recap.emails_note")),
            fields: vec![
                Field::new(t!("recap.emails_field"))
                    .value(known)
                    .placeholder("name@example.com")
                    .optional(),
            ],
            toggles: vec![],
            submit: t!("app.common.save"),
        },
        window,
        cx,
        |answers, _, cx| {
            // Whatever people put between addresses, in any script
            let parts = answers
                .text(0)
                .split(|c: char| c.is_whitespace() || ",;，；、".contains(c));
            let mut emails: Vec<String> = vec![];
            for email in parts.filter(|part| !part.is_empty()) {
                if !emails.iter().any(|known| known.eq_ignore_ascii_case(email)) {
                    emails.push(email.to_owned());
                }
            }
            change(cx, |known| known.emails = emails);
        },
    );
}

/// The repositories to report on, by the groups of the home page. Each tick counts at once.
struct Repositories;

impl Render for Repositories {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let left_out: HashSet<PathBuf> = settings(cx).recap.left_out.iter().cloned().collect();
        let tick = |paths: Vec<PathBuf>, wanted: bool, cx: &mut App| {
            change(cx, |known| {
                known.left_out.retain(|path| !paths.contains(path));
                if !wanted {
                    known.left_out.extend(paths);
                }
            });
        };
        let groups = groups(cx).into_iter().enumerate().map(|(ix, (section, places))| {
            let paths: Vec<PathBuf> = places.iter().map(|place| place.path.clone()).collect();
            let all = paths.iter().all(|path| !left_out.contains(path));
            let rows = places.into_iter().enumerate().map(|(row, place)| {
                let path = place.path;
                Checkbox::new(SharedString::from(format!("recap-repo:{ix}:{row}")))
                    .checked(!left_out.contains(&path))
                    .label(place.name)
                    .on_click(move |wanted: &bool, _, cx| tick(vec![path.clone()], *wanted, cx))
            });
            v_flex()
                .gap_1p5()
                .child(
                    Checkbox::new(("recap-group", ix))
                        .checked(all)
                        .label(section.title())
                        .font_medium()
                        .on_click(move |wanted: &bool, _, cx| tick(paths.clone(), *wanted, cx)),
                )
                .child(v_flex().pl_6().gap_1p5().children(rows))
        });
        v_flex()
            .gap_4()
            .child(
                v_flex()
                    .max_h(rems(24.))
                    .gap_4()
                    .text_sm()
                    .overflow_y_scrollbar()
                    .children(groups),
            )
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("recap-all")
                            .label(t!("recap.repositories.choose_all"))
                            .disabled(left_out.is_empty())
                            .on_click(|_, _, cx| change(cx, |known| known.left_out.clear())),
                    )
                    .child(
                        Button::new("recap-chosen")
                            .primary()
                            .label(t!("app.common.close"))
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    ),
            )
    }
}

fn choose_repositories(window: &mut Window, cx: &mut App) {
    let view = cx.new(|cx| {
        cx.observe_global::<AppSettings>(|_, cx| cx.notify()).detach();
        Repositories
    });
    window.open_dialog(cx, move |dialog, window, _| {
        dialog
            .entrance(crate::motion::DIALOG)
            .w(rems(28.).to_pixels(window.rem_size()))
            .title(t!("recap.repositories.title"))
            .child(view.clone())
    });
}

fn span_name(span: Span) -> (&'static str, String) {
    match span {
        Span::Today => ("recap-today", t!("recap.period.today")),
        Span::Yesterday => ("recap-yesterday", t!("recap.period.yesterday")),
        Span::ThisWeek => ("recap-this-week", t!("recap.period.this_week")),
        Span::LastWeek => ("recap-last-week", t!("recap.period.last_week")),
    }
}

impl RecapPage {
    fn render_options(cx: &App) -> impl IntoElement {
        let known = settings(cx).recap.clone();
        common::icon_button("recap-options", IconName::Settings2, t!("recap.options")).dropdown_menu(
            move |menu, _, _| {
                let item = |label: String, checked: bool, edit: fn(&mut Preferences)| {
                    PopupMenuItem::new(label)
                        .checked(checked)
                        .on_click(move |_, _, cx| change(cx, edit))
                };
                menu.item(item(
                    t!("recap.by_kind"),
                    known.arrange == Arrange::Sections,
                    |known| known.arrange = Arrange::Sections,
                ))
                .item(item(
                    t!("recap.by_day"),
                    known.arrange == Arrange::Days,
                    |known| known.arrange = Arrange::Days,
                ))
                .separator()
                .item(item(
                    t!("recap.with_unfinished"),
                    !known.without_unfinished,
                    |known| known.without_unfinished ^= true,
                ))
                .item(item(t!("recap.with_merges"), known.merges, |known| {
                    known.merges ^= true
                }))
                .separator()
                .item(PopupMenuItem::new(t!("recap.emails")).on_click(|_, window, cx| ask_emails(window, cx)))
            },
        )
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let period = self.period.as_ref().map(Period::title);
        let spans = Span::ALL.into_iter().map(|span| {
            let (id, label) = span_name(span);
            Button::new(id)
                .small()
                .ghost()
                .label(label)
                .selected(self.choice == Choice::Span(span))
                .on_click(cx.listener(move |this, _, _, cx| this.choose(Choice::Span(span), cx)))
        });
        let spans: Vec<_> = spans.collect();
        let total: usize = groups(cx).iter().map(|(_, places)| places.len()).sum();
        let chosen = self.basis.places.len();
        let repositories = if chosen == total {
            t!("recap.repositories.all", count = total)
        } else {
            t!("recap.repositories.some", count = chosen, total = total)
        };
        v_flex()
            .flex_none()
            .px_4()
            .pt_4()
            .pb_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        common::icon_button("recap-back", IconName::ArrowLeft, t!("recap.back"))
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(RecapEvent::Close))),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_lg()
                            .font_semibold()
                            .child(t!("recap.title")),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(muted)
                            .children(period),
                    )
                    .child(div().flex_1())
                    .child(Self::render_options(cx))
                    .child(
                        common::icon_button("recap-refresh", IconName::RefreshCw, t!("recap.refresh"))
                            .on_click(cx.listener(|this, _, _, cx| this.read_again(cx))),
                    ),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_1()
                    .children(spans)
                    .child(
                        Button::new("recap-custom")
                            .small()
                            .ghost()
                            .label(t!("recap.period.custom"))
                            .selected(matches!(self.choice, Choice::Custom(_)))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let days = period_of(&this.choice, cx)
                                    .map_or_else(Default::default, |period| [period.first(), period.last()]);
                                ask_period(cx.entity(), days, false, window, cx);
                            })),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("recap-repositories")
                            .small()
                            .ghost()
                            .icon(IconName::FolderGit2)
                            .label(repositories)
                            .on_click(|_, window, cx| choose_repositories(window, cx)),
                    ),
            )
            .into_any_element()
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let content = match self.shown.lines.get(ix) {
            Some(Line::Repo(repo)) => self.render_repo(*repo, ix, cx),
            Some(Line::Day(date)) => div()
                .pl_9()
                .pt_1p5()
                .text_xs()
                .text_color(muted)
                .child(date.clone())
                .into_any_element(),
            Some(Line::Commit(repo, commit)) => self.render_commit(*repo, commit, ix, cx),
            Some(Line::SkippedHead) => {
                let count = self.shown.recap.as_ref().map_or(0, |recap| recap.skipped.len());
                div()
                    .px_3()
                    .pt_4()
                    .text_sm()
                    .font_semibold()
                    .text_color(theme.warning)
                    .child(t!("recap.skipped", count = count))
                    .into_any_element()
            }
            Some(Line::Skipped(at)) => {
                let recap = self.shown.recap.as_ref();
                let skipped = recap.and_then(|recap| recap.skipped.get(*at));
                let reason = skipped
                    .map(|skipped| gitxium_i18n::error_title(&format::error_code(skipped.code)))
                    .unwrap_or_default();
                h_flex()
                    .id(("recap-skipped", *at))
                    .test_support()
                    .px_3()
                    .py_1()
                    .gap_2()
                    .text_sm()
                    .children(skipped.map(|skipped| div().flex_none().child(skipped.name.clone())))
                    .children(skipped.map(|skipped| {
                        div()
                            .min_w_0()
                            .truncate()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("{reason} · {}", skipped.path.display()))
                    }))
                    .into_any_element()
            }
            None => return div().into_any_element(),
        };
        let is_last = ix + 1 == self.shown.lines.len();
        div()
            .w_full()
            .px_3()
            .when(is_last, |this| this.pb_4())
            .child(content)
            .into_any_element()
    }

    fn render_repo(&self, repo: usize, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(found) = self.repo(repo) else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        let has_commits = !found.days.is_empty();
        let all = has_commits && found.commits().all(|commit| !self.left_out.contains(&commit.id));
        let left = labels().unfinished(&found.unfinished);
        let name = found.name.clone();
        h_flex()
            .id(SharedString::from(format!("recap-repository:{name}")))
            .test_support()
            .px_3()
            .pb_1()
            .when(line > 0, |this| this.pt_4())
            .gap_2()
            .child(
                Checkbox::new("include")
                    .checked(all)
                    .disabled(!has_commits)
                    .accessibility_label(t!("recap.include_repository", name = name))
                    .on_click(cx.listener(move |this, wanted: &bool, _, cx| {
                        let ids: Vec<Oid> = this
                            .repo(repo)
                            .into_iter()
                            .flat_map(RepoRecap::commits)
                            .map(|commit| commit.id.clone())
                            .collect();
                        this.include(ids, *wanted, cx);
                    })),
            )
            .child(div().min_w_0().truncate().text_sm().font_semibold().child(name))
            .child(div().flex_1())
            .child(
                div()
                    .id("unfinished")
                    .test_support()
                    .aria_label(SharedString::from(left.clone()))
                    .flex_none()
                    .text_xs()
                    .text_color(muted)
                    .child(left),
            )
            .into_any_element()
    }

    fn render_commit(&self, repo: usize, commit: &Entry, line: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let subject: SharedString = match commit.subject.as_str() {
            "" => t!("app.history.no_subject").into(),
            subject => subject.to_owned().into(),
        };
        let wanted = !self.left_out.contains(&commit.id);
        let is_current = self.cursor == Some(line);
        let id = commit.id.clone();
        // The day is in the heading above
        let time = format::date_time(commit.time);
        let time = time.split(' ').next_back().unwrap_or_default().to_owned();
        let name = self.repo(repo).map(|repo| repo.name.clone()).unwrap_or_default();
        h_flex()
            .id(SharedString::from(format!(
                "recap-commit:{name}:{}",
                commit.subject
            )))
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(subject.clone())
            .aria_selected(is_current)
            .px_3()
            .py_1()
            .gap_2()
            .rounded(theme.radius)
            .text_sm()
            .cursor_pointer()
            .when(is_current, |this| this.bg(common::selection(cx)))
            .when(!is_current, |this| this.hover(|this| this.bg(theme.list_hover)))
            .child(
                // A click beside the box must not open the repository
                div()
                    .flex_none()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Checkbox::new("include")
                            .checked(wanted)
                            .accessibility_label(t!("recap.include", subject = subject))
                            .on_click(cx.listener(move |this, wanted: &bool, _, cx| {
                                cx.stop_propagation();
                                this.include([id.clone()], *wanted, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(!wanted, |this| this.text_color(theme.muted_foreground))
                    .child(subject),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child(time),
            )
            .child(
                div()
                    .flex_none()
                    .text_xs()
                    .font_family(theme.mono_font_family.clone())
                    .text_color(theme.muted_foreground)
                    .child(format::short_id(&commit.id).to_owned()),
            )
            .tooltip(|window, cx| Tooltip::new(t!("recap.open_commit")).build(window, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.open_line(line, cx);
            }))
            .into_any_element()
    }

    /// Why there is no commit to show.
    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let emails_button = || {
            Button::new("recap-emails")
                .label(t!("recap.emails"))
                .on_click(|_, window, cx| ask_emails(window, cx))
        };
        let Some(recap) = self.shown.recap.as_ref() else {
            return div().into_any_element();
        };
        if groups(cx).is_empty() {
            let open = Button::new("recap-open")
                .label(registry::OPEN.label())
                .on_click(|_, window, cx| crate::actions::perform(&registry::OPEN, None, window, cx));
            return common::empty_with(
                IconName::FolderGit2,
                t!("recap.empty.no_repositories"),
                t!("recap.empty.no_repositories_hint"),
                Some(open),
                cx,
            );
        }
        if self.basis.places.is_empty() {
            return common::empty(
                IconName::FolderGit2,
                t!("recap.empty.none_chosen"),
                t!("recap.empty.none_chosen_hint"),
                cx,
            );
        }
        if recap.lacks_identity() {
            return common::empty_with(
                IconName::User,
                t!("recap.empty.no_identity"),
                t!("recap.empty.no_identity_hint"),
                Some(emails_button()),
                cx,
            );
        }
        let mut emails: Vec<&str> = vec![];
        for email in recap.repositories.iter().flat_map(|repo| &repo.emails) {
            if !emails.contains(&email.as_str()) {
                emails.push(email);
            }
        }
        if emails.is_empty() {
            return common::empty(
                IconName::ClipboardList,
                t!("recap.empty.nowhere"),
                String::new(),
                cx,
            );
        }
        common::empty_with(
            IconName::ClipboardList,
            t!("recap.empty.title"),
            t!("recap.empty.hint", emails = emails.join(", ")),
            Some(emails_button()),
            cx,
        )
    }

    fn render_footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let (chosen, total) = self.counts;
        let state = match &self.reading {
            Some(reading) => h_flex()
                .gap_2()
                .child(Spinner::new().small())
                .child(t!("recap.reading", done = reading.done, total = reading.total))
                .child(
                    Button::new("recap-stop")
                        .xsmall()
                        .ghost()
                        .label(t!("recap.stop"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.reading = None;
                            cx.notify();
                        })),
                ),
            None => h_flex().child(t!("recap.chosen", count = chosen, total = total)),
        };
        let nothing = chosen == 0;
        h_flex()
            .flex_none()
            .flex_wrap()
            .px_4()
            .py_2()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .flex_1()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(state),
            )
            .when(ai::is_ready(&settings(cx).ai), |this| {
                this.child(
                    Button::new("recap-summarize")
                        .small()
                        .ghost()
                        .icon(IconName::Sparkles)
                        .label(t!("recap.summarize"))
                        .disabled(nothing)
                        .on_click(cx.listener(|this, _, window, cx| this.summarize(window, cx))),
                )
            })
            .child(
                Button::new("recap-copy-text")
                    .small()
                    .label(t!("recap.copy_text"))
                    .disabled(nothing)
                    .on_click(cx.listener(|this, _, window, cx| this.copy(Format::Plain, window, cx))),
            )
            .child(
                Button::new("recap-copy-markdown")
                    .small()
                    .primary()
                    .label(t!("recap.copy_markdown"))
                    .disabled(nothing)
                    .on_click(cx.listener(|this, _, window, cx| this.copy(Format::Markdown, window, cx))),
            )
            .into_any_element()
    }
}

impl Render for RecapPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let nothing = self.shown.lines.is_empty();
        let content = if nothing && self.reading.is_some() {
            div().into_any_element()
        } else if self.counts.1 == 0 && self.reading.is_none() {
            // Unfinished work and what could not be read is still worth showing below
            v_flex()
                .size_full()
                .child(div().flex_1().min_h_0().child(self.render_empty(cx)))
                .when(!nothing, |this| {
                    let lines = 0..self.shown.lines.len().min(50);
                    this.child(
                        v_flex()
                            .flex_none()
                            .max_h(rems(16.))
                            .overflow_y_scrollbar()
                            .children(lines.map(|ix| self.render_line(ix, cx)).collect::<Vec<_>>()),
                    )
                })
                .into_any_element()
        } else {
            div()
                .relative()
                .size_full()
                .child(
                    gpui_kit::list(self.scroll.clone(), move |ix, _, cx| {
                        view.update(cx, |this, cx| this.render_line(ix, cx))
                    })
                    .size_full(),
                )
                .child(Scrollbar::vertical(&self.scroll))
                .into_any_element()
        };
        v_flex()
            .id("recap")
            .test_support()
            .size_full()
            // The page behind it has a selection of its own to clear
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(self.render_header(cx))
            .child(
                div()
                    .id("recap-list")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .track_focus(&self.focus)
                    .key_context(LIST_CONTEXT)
                    .role(gpui_kit::Role::List)
                    .aria_label(t!("recap.title"))
                    .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(true, cx)))
                    .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(false, cx)))
                    .on_action(cx.listener(|this, _: &SelectFirst, _, cx| {
                        this.go_to(0..this.shown.lines.len(), cx);
                    }))
                    .on_action(cx.listener(|this, _: &SelectLast, _, cx| {
                        this.go_to((0..this.shown.lines.len()).rev(), cx);
                    }))
                    .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                        if list::flips(&registry::PREVIEW, &this.focus, window, cx) {
                            this.toggle_current(cx);
                        }
                    }))
                    .on_action(cx.listener(|this, _: &Activate, window, cx| {
                        if list::owns_key(&this.focus, window, cx)
                            && let Some(ix) = this.cursor
                        {
                            this.open_line(ix, cx);
                        }
                    }))
                    .on_action(cx.listener(|_, _: &Dismiss, _, cx| cx.emit(RecapEvent::Close)))
                    .child(content),
            )
            .child(self.render_footer(cx))
    }
}
