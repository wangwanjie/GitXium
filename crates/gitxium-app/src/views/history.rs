//! Commit history: graph, search, details and diffs, for the whole repository or one file.

mod bar;
pub mod columns;
mod filter;
mod jump;
mod panes;
mod paths;
mod people;
pub mod scope;
mod search;
mod selection;

use std::{
    rc::Rc,
    time::{Duration, Instant},
};

use gitxium_core::{
    graph::{GraphBuilder, GraphRow},
    history::HistoryQuery,
    model::DiffSource,
    runner::Cancel,
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Pixels, Point, Render, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _, UniformListScrollHandle,
    Window,
    component::{
        ActiveTheme as _, h_flex,
        input::{InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenuItem, ShowContextMenu},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems, uniform_list,
};

use search::{Found, Matches, Search};

use super::{
    commit_detail::{CommitDetailEvent, CommitDetailView},
    common,
    diff_pane::{DiffPane, DiffPaneEvent, DiffTarget},
    glide::Glide,
    graph,
    history_row::{commit_menu, fitted, render_columns, render_row},
    list::{self, RowAnchor},
    luggage::TabView,
    preview::{Items, PreviewList},
};
use crate::{
    actions::{
        Activate, Dismiss, ExtendFirst, ExtendLast, ExtendNext, ExtendPrevious, LIST_CONTEXT, QuickPreview,
        SelectFirst, SelectLast, SelectNext, SelectPrevious, own_item, registry,
        target::{Kind, Object},
    },
    commands,
    icons::IconName,
    scrolling::{self, ScrollGutter as _},
    settings::{AppSettings, settings},
    state::{
        CommitList, HistoryRow, Load, RepoEvent, RepoState, ScopeRefs,
        filter::FilterForm,
        history::layout,
        history_layout::{Column, DetailPlace},
        repo::SLOW_AFTER,
    },
};

/// Rows loaded past the viewport before a refreshed list may replace the shown one.
const READ_AHEAD: usize = 200;

/// What the user was looking at, to come back to later.
/// Diffs asked for faster than this, as with an arrow key held down, are read once the last one has been chosen.
const HURRY: Duration = Duration::from_millis(120);

#[derive(Clone)]
pub struct HistoryPlace {
    text: SharedString,
    form: FilterForm,
    in_content: bool,
    regex: bool,
    found: Option<Found>,
    selected: Option<String>,
    /// Commit and path of the diff that covered the list.
    open_file: Option<(String, String)>,
    /// The same for a diff next to the list, which is no place of its own.
    beside: Option<(String, String)>,
    offset: Point<Pixels>,
}

impl HistoryPlace {
    /// Same search and same commit; a different scroll position alone is no other place.
    pub fn is_same(&self, other: &Self) -> bool {
        self.text == other.text
            && self.form == other.form
            && self.in_content == other.in_content
            && self.regex == other.regex
            && self.selected == other.selected
            && self.open_file == other.open_file
    }
}

pub enum HistoryEvent {
    /// Another commit or a file was opened; contains what was shown before.
    Moved(Box<HistoryPlace>),
    /// The row for uncommitted changes was opened.
    OpenChanges,
}

pub struct HistoryView {
    repo: Entity<RepoState>,
    /// Set for a file's history; the whole repository uses the shared list instead.
    path: Option<String>,
    file_history: Load<CommitList>,
    /// Whether a file's history continues under its earlier names.
    follow: bool,
    /// The refs changed while the view was not on screen.
    outdated: bool,
    input: Entity<InputState>,
    search: Search,
    /// Rows that match the search; `None` means no search.
    matches: Option<Matches>,
    /// Where to scroll once a restored search is complete.
    restore_offset: Option<Point<Pixels>>,
    selected: Option<String>,
    selected_ix: Option<usize>,
    /// The keyboard is on the row for uncommitted changes, above all commits.
    on_changes: bool,
    shape: columns::Shape,
    /// The selection comes from another window or session, and the commit may be gone.
    returning: bool,
    marks: selection::Marks,
    /// First visible commit, used to keep the viewport in place when commits appear above it.
    anchor: Option<(String, usize)>,
    detail: Entity<CommitDetailView>,
    diff: Entity<DiffPane>,
    /// Where the details were when the page was last drawn.
    place: DetailPlace,
    /// Without details on the page a diff covers the list; whether one was opened.
    opened: bool,
    /// A diff is to cover the list as soon as the files of the selected commit are known.
    opening: bool,
    /// Whether a file of the selected commit was chosen for the diff next to the list.
    followed: bool,
    /// Whether the diff asked for next is needed at once.
    at_once: bool,
    /// Counts the diffs asked for, so that only the last one is read.
    diff_turn: u64,
    diff_asked: Option<Instant>,
    panes: panes::Panes,
    focus: FocusHandle,
    row_anchor: RowAnchor,
    glide: Glide,
    measured: bar::Measured,
    crowd: people::Crowd,
    paths: paths::Paths,
    jump: jump::Jump,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<HistoryEvent> for HistoryView {}

impl HistoryView {
    pub fn new(
        repo: Entity<RepoState>,
        path: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(t!("history_bar.search.hint"))
                .clean_on_escape()
        });
        let detail = cx.new(|cx| CommitDetailView::new(repo.clone(), cx));
        let diff = cx.new(|cx| DiffPane::new(repo.clone(), cx).walks().fills());
        let place = settings(cx).history.detail;
        let subscriptions = vec![
            cx.observe(&repo, |_, _, cx| cx.notify()),
            // Its files decide about the diff
            cx.observe(&detail, |_, _, cx| cx.notify()),
            cx.subscribe(&diff, |this, _, event: &DiffPaneEvent, cx| match event {
                DiffPaneEvent::Leave { forward } => {
                    let detail = this.detail.read(cx);
                    if detail.ready().is_some() && detail.has_neighbour(*forward) {
                        this.diff.update(cx, |diff, _| diff.arrive(*forward));
                        this.at_once = true;
                        this.detail
                            .update(cx, |detail, cx| detail.step_file(*forward, cx));
                    }
                }
                DiffPaneEvent::Looked => cx.notify(),
                // Only staged lines on the page of changes can be committed
                DiffPaneEvent::Commit(_) => {}
            }),
            cx.observe_global::<AppSettings>(|_, cx| cx.notify()),
            cx.subscribe_in(
                &repo,
                window,
                |this, _, event: &RepoEvent, window, cx| match event {
                    RepoEvent::History if this.path.is_none() => {
                        this.on_rows_changed(cx);
                        this.go_on_jumping(window, cx);
                    }
                    RepoEvent::Refs if this.path.is_some() => {
                        // Loaded when it is drawn, which never happens for one kept for going back
                        this.outdated = true;
                        cx.notify();
                    }
                    _ => {}
                },
            ),
            cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| match event {
                // Searching contents reads every diff, so it waits for Enter
                InputEvent::Change if !this.search.in_content => this.run_search(false, cx),
                InputEvent::PressEnter { .. } => this.run_search(true, cx),
                InputEvent::Change if this.input.read(cx).value().is_empty() => {
                    this.run_search(false, cx);
                }
                _ => {}
            }),
            cx.subscribe_in(
                &detail,
                window,
                |this, _, event: &CommitDetailEvent, window, cx| match event {
                    // The files on screen are still those of the commit before, whose diff would stay
                    CommitDetailEvent::OpenFile { .. } if this.detail.read(cx).ready().is_none() => {}
                    CommitDetailEvent::OpenFile { commit, path } => {
                        // Going through the files of a commit is one step, not many. Next to the list it is none
                        if this.place == DetailPlace::Hidden && !this.opened {
                            cx.emit(HistoryEvent::Moved(Box::new(this.place(cx))));
                        }
                        this.open_file(commit.clone(), path.clone(), cx);
                    }
                    CommitDetailEvent::SelectCommit(id) => {
                        cx.emit(HistoryEvent::Moved(Box::new(this.place(cx))));
                        this.reveal(id, window, cx);
                    }
                    CommitDetailEvent::EnterDiff => this.diff.update(cx, |diff, cx| diff.focus(window, cx)),
                },
            ),
        ];
        let mut this = Self {
            repo,
            path,
            file_history: Load::default(),
            follow: true,
            outdated: false,
            input,
            search: Search::default(),
            matches: None,
            restore_offset: None,
            selected: None,
            selected_ix: None,
            on_changes: false,
            shape: columns::Shape::default(),
            returning: false,
            marks: selection::Marks::default(),
            anchor: None,
            detail,
            diff,
            place,
            opened: false,
            opening: false,
            followed: false,
            at_once: false,
            diff_turn: 0,
            diff_asked: None,
            panes: panes::Panes::new(place),
            focus: cx.focus_handle().tab_stop(true),
            row_anchor: RowAnchor::default(),
            glide: Glide::default(),
            measured: bar::Measured::default(),
            crowd: people::Crowd::default(),
            paths: paths::Paths::new(window, cx),
            jump: jump::Jump::new(window, cx),
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        };
        if this.path.is_some() {
            this.load_file_history(cx);
        } else {
            this.on_rows_changed(cx);
        }
        this
    }

    /// What commands act on. An open file does not replace the commits as the choice for commands about commits.
    pub fn selection(&self, kind: Kind, cx: &App) -> Option<Object> {
        match kind {
            Kind::Files => self.detail.read(cx).selection(),
            _ => self.selected_commits(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    /// From the search field into the list: to the selected commit if it is among the results, otherwise the first.
    fn enter_results(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.row_count(cx) == 0 {
            return;
        }
        self.focus.focus(window, cx);
        if self.selected_ix.and_then(|ix| self.row_of_commit(ix)).is_none() {
            self.marks.clear();
            self.select_row(0, cx);
        }
        cx.notify();
    }

    pub fn describe(&self, view: &mut TabView, cx: &App) {
        view.commit = self.selected.clone();
        view.search = self.input.read(cx).value().to_string();
        view.search_content = self.search.in_content;
        view.search_regex = self.search.regex;
        view.conditions = self.search.form.clone();
        let diff = self.diff.read(cx);
        let is_shown = self.place != DetailPlace::Hidden || self.opened;
        let target = diff.target().filter(|_| is_shown);
        view.commit_file = target.map(|target| target.path.clone());
        view.history_diff = diff.look(cx);
    }

    pub fn unpack(&mut self, view: &TabView, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value(view.search.clone(), window, cx));
        self.search.in_content = view.search_content;
        self.search.regex = view.search_regex;
        self.search.form = view.conditions.clone();
        self.diff
            .update(cx, |diff, cx| diff.unpack(&view.history_diff, cx));
        self.confirm_typed(cx);
        if !view.search.trim().is_empty() || !view.conditions.is_empty() {
            // Nothing is shown until the search has an answer, instead of commits that do not belong to it
            self.matches = Some(search::Matches::default());
        }
        if let Some(commit) = &view.commit {
            self.selected = Some(commit.clone());
            self.selected_ix = None;
            self.returning = true;
            self.show_detail(cx);
            if let Some(path) = &view.commit_file {
                self.open_file(commit.clone(), path.clone(), cx);
            }
        }
        self.on_rows_changed(cx);
    }

    /// Finds in the diff that covers the list or has the keyboard, otherwise in the list.
    pub fn search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.covers() || self.diff.read(cx).has_focus(window, cx) {
            self.diff.update(cx, |diff, cx| diff.search(window, cx));
        } else {
            self.input.update(cx, |input, cx| input.focus(window, cx));
        }
    }

    /// Texts copied into inputs must follow a language change.
    pub fn relabel(&self, window: &mut Window, cx: &mut App) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(t!("history_bar.search.hint"), window, cx);
        });
        self.relabel_bar(window, cx);
    }

    fn list<'a>(&'a self, cx: &'a App) -> &'a Load<CommitList> {
        if self.path.is_some() {
            &self.file_history
        } else {
            &self.repo.read(cx).history
        }
    }

    fn rows<'a>(&'a self, cx: &'a App) -> Option<&'a CommitList> {
        self.list(cx).value.as_ref()
    }

    fn row_count(&self, cx: &App) -> usize {
        match &self.matches {
            Some(matches) => matches.rows.len(),
            None => self.rows(cx).map_or(0, CommitList::len),
        }
    }

    /// Position in the commit list of a visible row.
    fn commit_ix(&self, row: usize) -> Option<usize> {
        match &self.matches {
            Some(matches) => matches.rows.get(row).copied(),
            None => Some(row),
        }
    }

    fn row_of_commit(&self, commit_ix: usize) -> Option<usize> {
        match &self.matches {
            Some(matches) => matches.rows.binary_search(&commit_ix).ok(),
            None => Some(commit_ix),
        }
    }

    #[cfg(test)]
    pub fn pointed_file(&self, cx: &App) -> Option<gpui_kit::ElementId> {
        self.detail.read(cx).pointed_file()
    }

    pub fn diff(&self) -> &Entity<DiffPane> {
        &self.diff
    }

    /// The files of the commit whose diff covers the list, or the commits of the list.
    pub fn preview(&self, cx: &App) -> Option<PreviewList> {
        if self.covers() {
            return self.detail.read(cx).preview();
        }
        let (list, rows) = (
            self.rows(cx)?.clone(),
            self.matches.as_ref().map(|matches| matches.rows.clone()),
        );
        Some(PreviewList::Commits(Items {
            count: self.row_count(cx),
            ix: self.row_of_commit(self.selected_ix?)?,
            get: Rc::new(move |row| {
                let ix = rows.as_ref().map_or(Some(row), |rows| rows.get(row).copied())?;
                list.id(ix)
            }),
        }))
    }

    /// The files of the selected commit, starting at one of them.
    pub fn preview_file(&self, commit: &str, path: &str, cx: &App) -> Option<PreviewList> {
        self.detail.read(cx).preview_of(commit, path)
    }

    fn load_file_history(&mut self, cx: &mut Context<Self>) {
        let generation = self.file_history.begin();
        let query = HistoryQuery {
            path: self.path.clone(),
            revisions: vec!["HEAD".into()],
            no_follow: !self.follow,
            ..HistoryQuery::default()
        };
        let repo = self.repo.read(cx).repo.clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut list = CommitList::default();
                    let mut builder = GraphBuilder::new();
                    repo.history(&query, &Cancel::new(), &mut |commits| {
                        list.push(layout(&mut builder, None, commits));
                        true
                    })?;
                    Ok(list)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.file_history.finish(generation, result) {
                    this.on_rows_changed(cx);
                }
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SLOW_AFTER).await;
            let _ = this.update(cx, |this, cx| {
                if this.file_history.mark_slow(generation) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Restores selection and viewport after the list grew or was replaced.
    fn on_rows_changed(&mut self, cx: &mut Context<Self>) {
        let Some(list) = self.rows(cx).cloned() else {
            return;
        };
        self.count_people(cx);
        let before = self.selected_ix;
        // Lists mostly grow at the end, so the old position usually still holds
        self.selected_ix = self.selected.as_ref().and_then(|id| {
            let known = self.selected_ix.filter(|ix| list.id(*ix).as_ref() == Some(id));
            known.or_else(|| list.position(id))
        });
        self.marks.shift(before, self.selected_ix, &list);
        if self.returning {
            if let Some(ix) = self.selected_ix {
                self.returning = false;
                if self.matches.is_none() {
                    self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                }
            } else if !self.list(cx).is_loading() {
                self.returning = false;
                self.selected = None;
                self.close_diff(cx);
            }
        }
        if self.selected.is_none()
            && let Some(first) = list.id(0)
        {
            self.selected = Some(first);
            self.selected_ix = Some(0);
            self.show_detail(cx);
        }
        if self.matches.is_some() {
            self.run_search(false, cx);
        } else if let Some((id, before)) = &self.anchor
            && *before > 0
            && list.id(*before).as_ref() != Some(id)
            && let Some(after) = list.position(id)
        {
            self.scroll.scroll_to_item_strict(after, ScrollStrategy::Top);
        }
        cx.notify();
    }

    fn select_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(ix) = self.commit_ix(row) else {
            return;
        };
        let Some(id) = self.rows(cx).and_then(|list| list.id(ix)) else {
            return;
        };
        self.selected_ix = Some(ix);
        self.on_changes = false;
        self.selected = Some(id);
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        self.show_detail(cx);
        cx.notify();
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.covers() {
            self.detail.update(cx, |detail, cx| detail.step_file(forward, cx));
            return;
        }
        let count = self.row_count(cx);
        if count == 0 {
            return;
        }
        let row = match self.selected_ix.and_then(|ix| self.row_of_commit(ix)) {
            Some(row) if self.on_changes => row,
            Some(row) if forward => (row + 1).min(count - 1),
            Some(0) if self.has_changes_row(cx) => {
                self.marks.clear();
                self.on_changes = true;
                cx.notify();
                return;
            }
            Some(row) => row.saturating_sub(1),
            None => 0,
        };
        self.marks.clear();
        self.select_row(row, cx);
    }

    /// Goes to the first or last row, or file while a diff covers the list.
    fn jump(&mut self, last: bool, cx: &mut Context<Self>) {
        if self.covers() {
            self.detail.update(cx, |detail, cx| detail.jump_file(last, cx));
            return;
        }
        let count = self.row_count(cx);
        if count == 0 {
            return;
        }
        self.marks.clear();
        self.select_row(if last { count - 1 } else { 0 }, cx);
        // The uncommitted changes are above the first commit
        self.on_changes = !last && self.has_changes_row(cx);
    }

    /// Selects and scrolls to a commit, leaving search and diff if they hide it.
    pub fn reveal(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.close_diff(cx);
        self.marks.clear();
        let ix = self.rows(cx).and_then(|list| list.position(id));
        self.selected = Some(id.to_owned());
        self.selected_ix = ix;
        self.show_detail(cx);
        if let Some(ix) = ix {
            if self.row_of_commit(ix).is_none() {
                self.clear_search(window, cx);
            }
            if let Some(row) = self.row_of_commit(ix) {
                self.scroll.scroll_to_item(row, ScrollStrategy::Center);
            }
        } else if self.path.is_none() && self.repo.read(cx).scope().refs != ScopeRefs::All {
            // It may only be missing because other branches were chosen
            self.clear_search(window, cx);
            self.returning = true;
            self.repo.update(cx, |repo, cx| {
                let scope = repo.scope().with_refs(ScopeRefs::All);
                repo.set_scope(scope, cx);
            });
        }
        cx.notify();
    }

    /// Whether there is a row for uncommitted changes. A search is about commits only.
    fn has_changes_row(&self, cx: &App) -> bool {
        self.path.is_none() && self.matches.is_none() && self.repo.read(cx).change_count() > 0
    }

    fn render_changes_row(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.has_changes_row(cx) {
            return None;
        }
        let theme = cx.theme();
        let label: SharedString = t!(
            "app.columns.uncommitted",
            count = self.repo.read(cx).change_count()
        )
        .into();
        let has_graph = self
            .shape
            .columns()
            .iter()
            .any(|known| known.column == Column::Graph);
        Some(
            h_flex()
                .id("uncommitted")
                .test_support()
                .role(gpui_kit::Role::ListItem)
                .aria_label(label.clone())
                .aria_selected(self.on_changes)
                .flex_none()
                .h(rems(settings(cx).history.row_height()))
                .w_full()
                .px_4()
                .gap_2()
                .text_sm()
                .border_b_1()
                .border_color(theme.border.opacity(0.6))
                .when(self.on_changes, |this| this.bg(common::selection(cx)))
                .when(!self.on_changes, |this| {
                    this.hover(|this| this.bg(theme.list_hover))
                })
                .children(self.shape.columns().iter().map(|known| {
                    let cell = fitted(h_flex(), known).h_full().gap_2();
                    match known.column {
                        Column::Graph => cell.child(graph::uncommitted(cx)).into_any_element(),
                        Column::Subject => cell
                            .id("uncommitted-label")
                            .test_support()
                            .when(!has_graph, |this| this.child(graph::uncommitted(cx)))
                            .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(t!("app.columns.open_changes")),
                            )
                            .into_any_element(),
                        _ => cell.into_any_element(),
                    }
                }))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(HistoryEvent::OpenChanges)))
                .into_any_element(),
        )
    }

    /// Whether a diff is shown in place of the list.
    pub(super) fn covers(&self) -> bool {
        self.place == DetailPlace::Hidden && self.opened
    }

    /// Shows the details of the selected commit. The diff next to the list follows once its files are known.
    fn show_detail(&mut self, cx: &mut Context<Self>) {
        self.followed = false;
        self.opening = false;
        self.detail
            .update(cx, |detail, cx| detail.show(self.selected.clone(), cx));
    }

    /// Chooses the file whose diff is shown next to the list. Runs when the page is drawn, so that nothing is read for
    /// a page nobody looks at.
    fn follow(&mut self, cx: &mut Context<Self>) {
        if self.place == DetailPlace::Hidden {
            // The files on hand may still be those of the commit before
            if self.opening && self.detail.read(cx).ready().is_some() {
                self.opening = false;
                self.detail.update(cx, |detail, cx| detail.step_file(true, cx));
            }
            return;
        }
        if self.followed {
            return;
        }
        let detail = self.detail.read(cx);
        if detail.has_failed() {
            self.followed = true;
            self.show_diff(None, cx);
            return;
        }
        let Some(ready) = detail.ready() else {
            return;
        };
        let file = detail.file_to_open(self.path.as_deref());
        let commit = ready.id.clone();
        match file {
            Some(path) => self.open_file(commit, path, cx),
            None => {
                self.followed = true;
                self.show_diff(None, cx);
            }
        }
    }

    fn open_file(&mut self, commit: String, path: String, cx: &mut Context<Self>) {
        self.followed = true;
        self.opened = self.place == DetailPlace::Hidden;
        self.detail
            .update(cx, |detail, cx| detail.set_open_file(Some(path.clone()), cx));
        self.show_diff(
            Some(DiffTarget {
                source: DiffSource::Commit { id: commit },
                path,
            }),
            cx,
        );
        cx.notify();
    }

    /// The first diff comes at once. While others are asked for in quick succession only the last one is read.
    fn show_diff(&mut self, target: Option<DiffTarget>, cx: &mut Context<Self>) {
        self.diff_turn += 1;
        let (turn, now) = (self.diff_turn, cx.background_executor().now());
        let before = self.diff_asked.replace(now);
        let is_hurried = before.is_some_and(|before| now.duration_since(before) < HURRY);
        let at_once = std::mem::take(&mut self.at_once) || self.covers() || target.is_none();
        if at_once || !is_hurried {
            self.diff.update(cx, |diff, cx| diff.show(target, cx));
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HURRY).await;
            let _ = this.update(cx, |this, cx| {
                if this.diff_turn == turn {
                    this.diff.update(cx, |diff, cx| diff.show(target, cx));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Uncovers the list. Returns whether there was a diff to close.
    pub fn close_diff(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.covers() {
            return false;
        }
        self.opened = false;
        self.detail
            .update(cx, |detail, cx| detail.set_open_file(None, cx));
        self.show_diff(None, cx);
        cx.notify();
        true
    }

    fn toggle_content_search(&mut self, cx: &mut Context<Self>) {
        self.search.in_content ^= true;
        self.run_search(false, cx);
    }

    pub fn place(&self, cx: &App) -> HistoryPlace {
        let shown = self
            .diff
            .read(cx)
            .target()
            .and_then(|target| match &target.source {
                DiffSource::Commit { id } => Some((id.clone(), target.path.clone())),
                _ => None,
            });
        // A diff that is still on its way out, or of the commit before, is not what the user looks at
        let is_current = shown.as_ref().map(|(id, _)| id) == self.selected.as_ref();
        let (open_file, beside) = match self.place {
            DetailPlace::Hidden => (shown.filter(|_| self.opened), None),
            _ => (None, shown.filter(|_| is_current)),
        };
        HistoryPlace {
            text: self.input.read(cx).value().clone(),
            form: self.search.form.clone(),
            in_content: self.search.in_content,
            regex: self.search.regex,
            found: self.found(),
            selected: self.selected.clone(),
            open_file,
            beside,
            offset: self.scroll.0.borrow().base_handle.offset(),
        }
    }

    /// Goes back to what was shown: search, selection, open file and scroll position.
    pub fn restore(&mut self, place: HistoryPlace, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value(place.text.clone(), window, cx));
        self.marks.clear();
        self.search.form = place.form;
        self.search.in_content = place.in_content;
        self.search.regex = place.regex;
        self.confirm_typed(cx);
        self.selected = place.selected;
        self.selected_ix = match (&self.selected, self.rows(cx)) {
            (Some(id), Some(list)) => list.position(id),
            _ => None,
        };
        self.show_detail(cx);
        let open_file = match self.place {
            DetailPlace::Hidden => place.open_file,
            _ => place.open_file.or(place.beside),
        };
        match open_file {
            Some((commit, path)) => self.open_file(commit, path, cx),
            None => {
                self.close_diff(cx);
            }
        }
        // After a move to another window the list may still have to be read
        self.returning = self.selected.is_some() && self.rows(cx).is_none();
        self.anchor = None;
        self.restore_offset = Some(place.offset);
        self.show_found(place.found, cx);
        self.scroll_to_offset(place.offset);
        if self.matches.is_none() {
            self.restore_offset = None;
        }
        cx.notify();
    }

    fn scroll_to_offset(&self, offset: Point<Pixels>) {
        let mut scroll = self.scroll.0.borrow_mut();
        scroll.deferred_scroll_to_item = None;
        scroll.base_handle.set_offset(offset);
    }

    /// Remembers what is on screen so a refresh can keep it there.
    fn track_viewport(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.matches.is_some() {
            return;
        }
        let offset = -self.scroll.0.borrow().base_handle.offset().y;
        let row_height = rems(settings(cx).history.row_height()).to_pixels(window.rem_size());
        let top = (offset / row_height).max(0.) as usize;
        let id = self.rows(cx).and_then(|list| list.id(top));
        if self.anchor.as_ref().map(|(_, ix)| *ix) != Some(top) {
            self.anchor = id.map(|id| (id, top));
        }
        if self.path.is_none() {
            let kept = self.selected_ix.max(self.marks.last()).unwrap_or(0);
            let needed = top.max(kept) + READ_AHEAD;
            self.repo.update(cx, |repo, _| repo.history_needed = needed);
        }
    }

    fn render_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let list = self.list(cx);
        let Some(rows) = list.value.clone() else {
            if let Some(error) = &list.error {
                let error = error.clone();
                let owner = cx.entity().downgrade();
                return common::error(
                    "history-error",
                    &error,
                    move |_, cx| {
                        let _ = owner.update(cx, |this, cx| {
                            if this.path.is_some() {
                                this.load_file_history(cx);
                            } else {
                                this.repo.update(cx, |repo, cx| repo.refresh_everything(cx));
                            }
                        });
                    },
                    window,
                    cx,
                );
            }
            return if list.is_slow() {
                common::loading_rows(cx)
            } else {
                div().into_any_element()
            };
        };
        if rows.is_empty() {
            return common::empty(
                IconName::GitCommitHorizontal,
                t!("app.history.empty_title"),
                t!("app.history.empty_hint"),
                cx,
            );
        }
        let count = self.row_count(cx);
        if count == 0 && self.matches.is_some() {
            return self.render_no_match(window, cx);
        }
        let matches = self.matches.as_ref().map(|matches| matches.rows.clone());
        let show_graph = self.has_graph();
        let refs = self.repo.read(cx).refs.value.clone().unwrap_or_default();
        let head = self.repo.read(cx).status().and_then(|status| status.head.clone());
        let look = &settings(cx).history;
        let (columns, height) = (self.shape.columns().to_vec(), look.row_height());
        // With only the current branch on screen nothing could stand out
        let dim = look.dim && self.path.is_none() && self.repo.read(cx).scope().refs != ScopeRefs::Current;
        let on_changes = self.on_changes;
        let owner = cx.entity().downgrade();
        let (repo, anchor, current) = (self.repo.clone(), self.row_anchor.clone(), self.selected_ix);
        let path = self.path.clone();
        let glide = self.glide.clone();
        let list = uniform_list("history", count, move |range, _, cx| {
            let commit_ix = |row: usize| matches.as_ref().map_or(Some(row), |rows| rows.get(row).copied());
            let visible: Vec<(usize, usize, HistoryRow)> = range
                .filter_map(|row| {
                    let ix = commit_ix(row)?;
                    Some((row, ix, rows.get(ix)?))
                })
                .collect();
            let graphs: Vec<Option<GraphRow>> = visible
                .iter()
                .map(|(_, ix, _)| rows.graph(*ix).filter(|_| show_graph))
                .collect();
            let lanes = graphs.iter().flatten().map(|row| row.width).max().unwrap_or(1);
            // Going to a commit far away is only known here
            columns::make_room(lanes, &owner, cx);
            let selected: Vec<bool> = owner
                .read_with(cx, |this, _| {
                    let selected = |ix: usize| !on_changes && this.is_selected(ix);
                    visible.iter().map(|(_, ix, _)| selected(*ix)).collect()
                })
                .unwrap_or_default();
            visible
                .into_iter()
                .zip(graphs)
                .zip(selected)
                .map(|(((row, ix, item), graph), selected)| {
                    let is_head = head.as_ref() == Some(&item.commit.id);
                    let owner = owner.clone();
                    let (press_owner, menu_owner) = (owner.clone(), owner.clone());
                    let (repo, id, path) = (repo.clone(), item.commit.id.clone(), path.clone());
                    let dimmed = dim && !item.in_head;
                    let lane = graph.as_ref().map(|row| graph::lane_color(row.color, cx));
                    let graph = graph.map(|row| graph::cell(row, is_head).into_any_element());
                    render_row(&item, &refs, selected, dimmed, height, cx)
                        .relative()
                        .when(!selected, |this| {
                            this.child(glide.row(SharedString::from(item.commit.id.clone()).into()))
                        })
                        .child(render_columns(
                            &item,
                            &refs,
                            &columns,
                            graph,
                            lane,
                            dimmed && !selected,
                            cx,
                        ))
                        .when(current == Some(ix), |this| this.child(anchor.mark()))
                        .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                            let modifiers = event.modifiers;
                            let _ = owner.update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                this.click_row(row, modifiers, cx);
                            });
                        })
                        .on_mouse_down(MouseButton::Right, move |_, window, cx| {
                            let _ = press_owner.update(cx, |this, cx| {
                                this.focus.focus(window, cx);
                                // A click inside the selection is meant for all of it
                                if !this.marks.contains(ix) {
                                    this.marks.clear();
                                    this.select_row(row, cx);
                                }
                            });
                        })
                        .context_menu(move |menu, window, cx| {
                            let selection = menu_owner.read_with(cx, |this, _| this.selection_menu(ix));
                            match selection.ok().flatten() {
                                Some(fill) => fill(menu, cx),
                                None => {
                                    let menu = match &path {
                                        Some(path) => menu.item(open_version(&repo, &id, path)).separator(),
                                        None => menu,
                                    };
                                    commit_menu(menu, &repo, &id, window, cx)
                                }
                            }
                        })
                        .into_any_element()
                })
                .collect()
        })
        .size_full()
        .px_2()
        .track_scroll(&self.scroll);
        div()
            .size_full()
            .relative()
            .child(self.glide.layer(cx.theme().list_hover, cx.theme().radius))
            .child(list)
            .into_any_element()
    }
}

/// In the history of a file: the file as this commit left it.
fn open_version(repo: &Entity<RepoState>, commit: &str, path: &str) -> PopupMenuItem {
    let (repo, commit, path) = (repo.clone(), commit.to_owned(), path.to_owned());
    own_item(registry::OPEN_VERSION.label(), &Ok(()), move |window, cx| {
        commands::open_version_of(&repo, commit.clone(), path.clone(), window, cx);
    })
}

impl Render for HistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.outdated) {
            self.load_file_history(cx);
        }
        self.sync_place(window, cx);
        self.sync_path(window, cx);
        self.follow(cx);
        self.track_viewport(window, cx);
        self.row_anchor.clear();
        let body = if self.covers() {
            v_flex()
                .size_full()
                .child(
                    h_flex()
                        .h_8()
                        .flex_none()
                        .px_2()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .child(
                            common::icon_button("close-diff", IconName::ArrowLeft, t!("app.history.back"))
                                .label(t!("app.history.back"))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_diff(cx);
                                    this.focus.focus(window, cx);
                                })),
                        ),
                )
                .child(div().flex_1().min_h_0().child(self.diff.clone()))
                .into_any_element()
        } else {
            let header = self.render_header(window, cx);
            let list = v_flex()
                .size_full()
                .children(self.render_selection(cx))
                .child(scrolling::above(&self.scroll, header))
                .children(
                    self.render_changes_row(cx)
                        .map(|row| scrolling::above(&self.scroll, row)),
                )
                .child(
                    div()
                        .id("history-list")
                        .test_support()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .role(gpui_kit::Role::List)
                        .aria_label(t!("app.nav.history"))
                        .child(self.render_list(window, cx))
                        .scroll_gutter(&self.scroll),
                )
                .into_any_element();
            v_flex()
                .size_full()
                .child(self.render_search(window, cx))
                .child(self.render_panes(list, window, cx))
                .into_any_element()
        };
        div()
            .id("history-view")
            .test_support()
            .size_full()
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                if this.is_beside_diff(window, cx) {
                    this.detail.update(cx, |detail, cx| detail.step_file(true, cx));
                    return;
                }
                // Away from a button in some row, which would keep Space and Enter
                this.focus.focus(window, cx);
                this.step(true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                if this.is_beside_diff(window, cx) {
                    this.detail.update(cx, |detail, cx| detail.jump_file(false, cx));
                    return;
                }
                this.focus.focus(window, cx);
                this.jump(false, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                if this.is_beside_diff(window, cx) {
                    this.detail.update(cx, |detail, cx| detail.jump_file(true, cx));
                    return;
                }
                this.focus.focus(window, cx);
                this.jump(true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                if this.is_beside_diff(window, cx) {
                    this.detail.update(cx, |detail, cx| detail.step_file(false, cx));
                    return;
                }
                // Away from a button in some row, which would keep Space and Enter
                this.focus.focus(window, cx);
                this.step(false, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendNext, window, cx| {
                this.focus.focus(window, cx);
                this.extend(true, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendFirst, window, cx| {
                this.focus.focus(window, cx);
                this.extend_to_end(false, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendLast, window, cx| {
                this.focus.focus(window, cx);
                this.extend_to_end(true, cx);
            }))
            .on_action(cx.listener(|this, _: &ExtendPrevious, window, cx| {
                this.focus.focus(window, cx);
                this.extend(false, cx);
            }))
            .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                list::preview(&registry::PREVIEW, None, &this.focus, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                let row = this.selected_ix.and_then(|ix| this.row_of_commit(ix));
                if let Some(row) = row.filter(|_| !this.covers()) {
                    this.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
                    this.row_anchor.open_menu(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Activate, window, cx| {
                if !list::owns_key(&this.focus, window, cx) || this.covers() {
                    return;
                }
                if this.on_changes && this.has_changes_row(cx) {
                    cx.emit(HistoryEvent::OpenChanges);
                } else if this.place != DetailPlace::Hidden {
                    // The diff is on screen already, so the key leads on to the files
                    this.detail
                        .update(cx, |detail, cx| detail.focus_files(window, cx));
                } else {
                    this.opening = true;
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &Dismiss, window, cx| {
                if this.close_diff(cx) || this.is_aside(window, cx) {
                    // From the files or the diff back to the list
                    this.focus.focus(window, cx);
                } else if this.marks.clear() {
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }))
            .child(body)
    }
}

impl HistoryView {
    /// Whether the keyboard is in a diff next to the list, where the keys go from file to file.
    fn is_beside_diff(&self, window: &Window, cx: &App) -> bool {
        self.place != DetailPlace::Hidden && self.diff.read(cx).has_focus(window, cx)
    }
}
