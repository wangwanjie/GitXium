//! Professional mode's sidebar: pages, worktrees, branches, remotes, tags, stashes and submodules. Names with slashes
//! form folders, a filter narrows everything down, and several branches or tags can be chosen for one command.

mod listing;

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::Path,
    sync::Arc,
    time::Duration,
};

use gitxium_core::{
    model::{RefInfo, RefKind, Remote, Stash, Worktree},
    submodule::{Submodule, SubmoduleState},
};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _, Hsla,
    InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Render, ScrollStrategy,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, TestSupportExt as _,
    UniformListScrollHandle, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        input::{Input, InputEvent, InputState},
        menu::{ContextMenuExt as _, PopupMenu, ShowContextMenu},
        scroll::Scrollbar,
        spinner::Spinner,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    relative, rems, uniform_list,
};
use serde::{Deserialize, Serialize};

pub use listing::Look as SidebarLook;
use listing::{Look, Source};

use super::{
    common,
    glide::Glide,
    history_row::compare_menu,
    list::{self, RowAnchor},
    unfold::{self, Entrance},
};
use crate::{
    actions::{
        Activate, LIST_CONTEXT, QuickPreview, SelectFirst, SelectLast, SelectNext, SelectPrevious,
        asking_item, item, items, perform, plain_item,
        registry::{self, Command},
        submenu,
        target::{Object, Target},
    },
    commands::{custom_items, folder_name},
    format,
    icons::IconName,
    state::{RepoState, discard},
    surface,
};

/// Branch names longer than this may be cut off at the default width.
const LONG_NAME: usize = 20;
/// How often the times in the list are looked at. They are only drawn again when one of them reads differently.
const AGES_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    #[default]
    Changes,
    History,
    Journal,
    /// Reached from the operations page, so it has no row of its own.
    Rescue,
    /// Pull requests and issues.
    Hosting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Section {
    Recent,
    Worktrees,
    Branches,
    Remotes,
    Tags,
    Stashes,
    Submodules,
}

impl Section {
    fn title(self) -> String {
        match self {
            Self::Recent => t!("repo.sidebar.recent"),
            Self::Branches => t!("app.sidebar.branches"),
            Self::Remotes => t!("app.sidebar.remotes"),
            Self::Tags => t!("app.sidebar.tags"),
            Self::Stashes => t!("app.sidebar.stashes"),
            Self::Worktrees => t!("app.sidebar.worktrees"),
            Self::Submodules => t!("repo.submodule.title"),
        }
    }

    /// The button next to the title.
    fn command(self) -> Option<&'static Command> {
        Some(match self {
            Self::Recent => return None,
            Self::Submodules => &registry::ADD_SUBMODULE,
            Self::Branches => &registry::CREATE_BRANCH,
            Self::Remotes => &registry::ADD_REMOTE,
            Self::Tags => &registry::CREATE_TAG,
            Self::Stashes => &registry::STASH,
            Self::Worktrees => &registry::ADD_WORKTREE,
        })
    }

    /// Commands for everything in the section, in groups.
    fn menu(self) -> &'static [&'static [&'static Command]] {
        match self {
            Self::Branches => BRANCHES_MENU,
            Self::Remotes | Self::Tags => &[FOLD_MENU],
            Self::Submodules => SUBMODULES_MENU,
            _ => &[],
        }
    }
}

const FOLD_MENU: &[&Command] = &[&registry::FOLD_BRANCHES, &registry::UNFOLD_BRANCHES];

const BRANCHES_MENU: &[&[&Command]] = &[
    &[&registry::CREATE_BRANCH, &registry::LOCATE_BRANCH],
    FOLD_MENU,
    &[&registry::PULL_BRANCHES],
    &[&registry::TIDY_BRANCHES, &registry::DELETE_GONE],
];

const SUBMODULES_MENU: &[&[&Command]] = &[
    &[&registry::ADD_SUBMODULE],
    &[
        &registry::UPDATE_SUBMODULES,
        &registry::UPDATE_SUBMODULES_LATEST,
        &registry::FETCH_SUBMODULES,
        &registry::SYNC_SUBMODULES,
    ],
];

enum Row {
    Page(Page),
    Section(Section, usize),
    Ref {
        info: Arc<RefInfo>,
        /// The name below its folder.
        label: String,
        depth: usize,
        /// Listed as recently used, in addition to its place in the tree: when it was checked out.
        recent: Option<i64>,
    },
    Folder {
        /// Tells folders of branches, remotes and tags apart.
        key: String,
        label: String,
        depth: usize,
        open: bool,
        /// Whether the branch that is checked out is inside.
        has_head: bool,
        /// Everything inside, for commands on all of it.
        refs: Arc<[Arc<RefInfo>]>,
    },
    /// With the number of its branches.
    Remote(Remote, usize),
    /// Lists all tags, of which there are this many, or only the latest again.
    MoreTags(usize),
    Stash(Stash),
    Worktree(Worktree),
    Submodule(Submodule),
}

impl Row {
    /// Names the row across rebuilds; also its element id.
    fn key(&self) -> SharedString {
        match self {
            Self::Page(page) => format!("page:{page:?}").into(),
            Self::Section(section, _) => format!("section:{section:?}").into(),
            Self::Ref {
                info,
                recent: Some(_),
                ..
            } => format!("recent:{}", info.full_name).into(),
            Self::Ref { info, .. } => info.full_name.clone().into(),
            Self::Folder { key, .. } => format!("folder:{key}").into(),
            Self::Remote(remote, _) => format!("remote:{}", remote.name).into(),
            Self::MoreTags(_) => "more-tags".into(),
            Self::Stash(stash) => format!("stash:{}", stash.id).into(),
            Self::Worktree(worktree) => format!("worktree:{}", worktree.path.display()).into(),
            Self::Submodule(module) => format!("submodule:{}", module.path).into(),
        }
    }

    /// Whether this is the row with that key. There may be too many rows to put together the key of each one.
    fn is(&self, key: &str) -> bool {
        match self {
            Self::Ref {
                info, recent: None, ..
            } => info.full_name == key,
            _ => self.key() == *key,
        }
    }

    /// Whether both are the same row, before and after the rows were worked out again.
    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Ref { info, recent, .. },
                Self::Ref {
                    info: other,
                    recent: other_recent,
                    ..
                },
            ) => recent.is_some() == other_recent.is_some() && info.full_name == other.full_name,
            (Self::Folder { key, .. }, Self::Folder { key: other, .. }) => key == other,
            (Self::Ref { .. } | Self::Folder { .. }, _) | (_, Self::Ref { .. } | Self::Folder { .. }) => {
                false
            }
            _ => self.key() == other.key(),
        }
    }

    /// Whether a right click on it opens a menu.
    fn has_menu(&self) -> bool {
        match self {
            Self::Page(_) | Self::MoreTags(_) => false,
            Self::Section(section, _) => !section.menu().is_empty(),
            _ => true,
        }
    }
}

fn place_of(rows: &[Row], key: &str) -> Option<usize> {
    rows.iter().position(|row| row.is(key))
}

pub enum SidebarEvent {
    Open(Page),
    /// Show a commit in the history.
    Reveal(String),
}

pub struct Sidebar {
    repo: Entity<RepoState>,
    page: Page,
    look: Look,
    /// Full names of the branches and tags chosen for one command.
    chosen: HashSet<String>,
    /// IDs of the chosen stashes. Never together with branches or tags, which have other commands.
    stashes: HashSet<String>,
    /// Where a range starts.
    pivot: Option<SharedString>,
    /// Created with the first frame, which has a window.
    filter: Option<Entity<InputState>>,
    /// What the rows are made from, or will be when that is done.
    source: Source,
    rows: Arc<Vec<Row>>,
    /// Whether any names form folders. Without them there is nothing to fold, and no buttons for it.
    has_folders: bool,
    /// The row to go to once the rows are worked out.
    wanted: Option<SharedString>,
    /// Something was opened, so the rows that are new with it come in smoothly.
    opening: bool,
    entrance: Entrance,
    glide: Glide,
    /// For the current branch above the list.
    head_glide: Glide,
    /// The times on screen as they read, to know when they are out of date.
    ages: RefCell<Vec<(i64, String)>>,
    _clock: Task<()>,
    rebuilding: Task<()>,
    #[cfg(test)]
    pub rebuilds: usize,
    /// The row the keyboard is on.
    current: Option<SharedString>,
    /// Where it was last found, so that drawing does not search for it.
    current_place: Cell<usize>,
    anchor: RowAnchor,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(repo: Entity<RepoState>, look: SidebarLook, cx: &mut Context<Self>) -> Self {
        cx.observe(&repo, |this, _, cx| this.follow(cx)).detach();
        let source = Source::of(repo.read(cx));
        // The pages and headings are there from the first frame on
        let rows = Arc::new(listing::rows(&Source::default(), &look));
        let mut this = Self {
            repo,
            page: Page::Changes,
            look,
            chosen: HashSet::new(),
            stashes: HashSet::new(),
            pivot: None,
            filter: None,
            source,
            rows,
            has_folders: false,
            wanted: None,
            opening: false,
            entrance: Entrance::default(),
            glide: Glide::default(),
            head_glide: Glide::default(),
            ages: RefCell::default(),
            _clock: Self::keep_time(cx),
            rebuilding: Task::ready(()),
            #[cfg(test)]
            rebuilds: 0,
            current: None,
            current_place: Cell::new(0),
            anchor: RowAnchor::default(),
            focus: cx.focus_handle().tab_stop(true),
            scroll: UniformListScrollHandle::new(),
        };
        this.rebuild(cx);
        this
    }

    fn keep_time(cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(AGES_EVERY).await;
                let goes_on = this.update(cx, |this, cx| {
                    let mut ages = this.ages.borrow().clone().into_iter();
                    if ages.any(|(time, text)| format::age(time) != text) {
                        cx.notify();
                    }
                });
                if goes_on.is_err() {
                    return;
                }
            }
        })
    }

    /// Has the times read as if they had been drawn long ago.
    #[cfg(test)]
    pub fn outdate_ages(&self) {
        for (_, text) in self.ages.borrow_mut().iter_mut() {
            *text = "old".into();
        }
    }

    #[cfg(test)]
    pub fn shown_ages(&self) -> Vec<String> {
        self.ages.borrow().iter().map(|(_, text)| text.clone()).collect()
    }

    #[cfg(test)]
    pub fn entering(&self) -> std::ops::Range<usize> {
        self.entrance.rows()
    }

    #[cfg(test)]
    pub fn highlighted(&self) -> Option<gpui_kit::ElementId> {
        self.glide.target()
    }

    /// What is folded and searched for, to have it again in another window or session.
    pub fn look(&self) -> &SidebarLook {
        &self.look
    }

    pub fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        self.page = page;
        cx.notify();
    }

    /// Most changes of the repository, such as commits arriving one batch after the other, are not listed here.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let source = Source::of(self.repo.read(cx));
        if source.is_same(&self.source) {
            // The number of changed files is
            cx.notify();
            return;
        }
        discard(std::mem::replace(&mut self.source, source), cx);
        self.rebuild(cx);
    }

    /// Starts over when it is asked for again before it is done, because replacing the task ends the one before.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.rebuilds += 1;
        }
        // Whoever remembers what is folded must not have to wait for the rows
        cx.notify();
        let (source, look) = (self.source.clone(), self.look.clone());
        let (current, wanted) = (self.current.clone(), self.wanted.clone());
        let before = self.opening.then(|| self.rows.clone());
        let rows = cx.background_spawn(async move {
            let rows = listing::rows(&source, &look);
            let current = current.and_then(|key| place_of(&rows, &key));
            let wanted = wanted.and_then(|key| place_of(&rows, &key));
            let has_folders = source.has_folders();
            let opened = before.map(|before| listing::opened(&before, &rows));
            (rows, current, wanted, has_folders, opened.unwrap_or_default())
        });
        self.rebuilding = cx.spawn(async move |this, cx| {
            let (rows, current, wanted, has_folders, opened) = rows.await;
            let _ = this.update(cx, |this, cx| {
                discard(std::mem::replace(&mut this.rows, Arc::new(rows)), cx);
                this.has_folders = has_folders;
                this.opening = false;
                this.entrance = Entrance::of(opened);
                this.current_place.set(current.unwrap_or_default());
                this.wanted = None;
                if let Some(ix) = wanted {
                    this.go_to(ix, cx);
                    // With its neighbours around it, not at the very edge
                    this.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                }
                // What is gone cannot stay chosen
                let refs = this.source.refs();
                this.chosen.retain(|name| refs.find(name).is_some());
                let known = this.repo.read(cx).stashes.value.clone().unwrap_or_default();
                this.stashes
                    .retain(|id| known.iter().any(|stash| stash.id == *id));
                cx.notify();
            });
        });
    }

    fn toggle_folder(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.look.toggled.remove(key) {
            self.look.toggled.insert(key.to_owned());
        }
        self.opening = true;
        self.rebuild(cx);
    }

    /// Closes or opens the folders of branches, remotes and tags all at once.
    pub fn fold_all(&mut self, folded: bool, cx: &mut Context<Self>) {
        self.look.fold_all(folded);
        self.opening = true;
        self.rebuild(cx);
    }

    /// Scrolls to the branch that is checked out, whatever hides it, and gives its row the keyboard.
    pub fn locate_head(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(head) = self.source.refs().head().cloned() else {
            return;
        };
        self.look.uncover(&head.name);
        if let Some(filter) = &self.filter {
            filter.update(cx, |filter, cx| filter.set_value("", window, cx));
        }
        self.wanted = Some(head.full_name.clone().into());
        self.focus.focus(window, cx);
        self.rebuild(cx);
    }

    /// Whether the keyboard is somewhere in here.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        let filter = self.filter.as_ref().map(|filter| filter.focus_handle(cx));
        self.focus.contains_focused(window, cx)
            || filter.is_some_and(|filter| filter.contains_focused(window, cx))
    }

    /// The chosen branches and tags, for the menu bar.
    pub fn selection(&self, cx: &App) -> Option<Object> {
        let refs = self.chosen_refs(cx);
        (!refs.is_empty()).then(|| Object::Refs(refs.into()))
    }

    /// Chooses this one alone.
    fn choose_only(&mut self, key: SharedString, info: &RefInfo, cx: &mut Context<Self>) {
        self.chosen = HashSet::from([info.full_name.clone()]);
        self.stashes.clear();
        self.pivot = Some(key);
        cx.notify();
    }

    fn set_query(&mut self, query: &str, cx: &mut Context<Self>) {
        if self.look.query != query {
            self.look.query = query.to_owned();
            self.rebuild(cx);
        }
    }

    /// Adds a branch or tag to the chosen ones, or takes it out again.
    fn choose(&mut self, key: SharedString, info: &RefInfo, cx: &mut Context<Self>) {
        self.stashes.clear();
        if !self.chosen.remove(&info.full_name) {
            self.chosen.insert(info.full_name.clone());
        }
        self.pivot = Some(key);
        cx.notify();
    }

    /// A click on a stash: alone it chooses, with the primary key it adds or takes out, with Shift it takes a range.
    fn choose_stash(&mut self, stash: &Stash, modifiers: Modifiers, cx: &mut Context<Self>) {
        let key = Row::Stash(stash.clone()).key();
        self.chosen.clear();
        if modifiers.shift {
            let rows = self.rows_up_to(&key).iter();
            self.stashes = rows
                .filter_map(|row| match row {
                    Row::Stash(stash) => Some(stash.id.clone()),
                    _ => None,
                })
                .collect();
        } else {
            if !modifiers.secondary(cx) {
                self.stashes.clear();
            }
            if !self.stashes.remove(&stash.id) {
                self.stashes.insert(stash.id.clone());
            }
            self.pivot = Some(key);
        }
        cx.notify();
    }

    /// What the menu of a stash is about: all chosen ones if it is among them, otherwise that one alone.
    fn stashes_at(&self, stash: &Stash, cx: &App) -> Object {
        if self.stashes.len() > 1 && self.stashes.contains(&stash.id) {
            let all = self.repo.read(cx).stashes.value.clone().unwrap_or_default();
            let chosen = all.iter().filter(|stash| self.stashes.contains(&stash.id));
            return Object::Stashes(chosen.cloned().collect());
        }
        Object::Stash(stash.clone())
    }

    /// Chooses everything from the last chosen row to this one.
    fn choose_range(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        self.stashes.clear();
        self.chosen = self
            .rows_up_to(key)
            .iter()
            .filter_map(|row| match row {
                Row::Ref { info, .. } => Some(info.full_name.clone()),
                _ => None,
            })
            .collect();
        cx.notify();
    }

    /// From the last chosen row to this one.
    fn rows_up_to(&self, key: &SharedString) -> &[Row] {
        let place = |wanted: &SharedString| place_of(&self.rows, wanted);
        let Some(end) = place(key) else {
            return &[];
        };
        let start = self
            .pivot
            .as_ref()
            .or(self.current.as_ref())
            .and_then(place)
            .unwrap_or(end);
        &self.rows[start.min(end)..=start.max(end)]
    }

    /// The chosen branches and tags in the order they are listed.
    fn chosen_refs(&self, cx: &App) -> Vec<RefInfo> {
        let refs = self.repo.read(cx).refs.value.clone().unwrap_or_default();
        let mut names: Vec<&String> = self.chosen.iter().collect();
        names.sort_unstable();
        let chosen = names.into_iter().filter_map(|name| refs.find(name));
        chosen.map(|info| RefInfo::clone(info)).collect()
    }

    fn toggle(&mut self, section: Section, cx: &mut Context<Self>) {
        let count = self.rows.iter().find_map(|row| match row {
            Row::Section(other, count) if *other == section => Some(*count),
            _ => None,
        });
        self.look.toggle(section, count.unwrap_or(0));
        self.opening = true;
        self.rebuild(cx);
    }

    /// Lists all tags, or only the latest. The keyboard stays where the list goes on.
    fn toggle_tags(&mut self, cx: &mut Context<Self>) {
        self.look.all_tags ^= true;
        self.opening = true;
        let place = self.rows.iter().position(|row| matches!(row, Row::MoreTags(_)));
        if self.look.all_tags {
            let last = place.and_then(|ix| self.rows.get(ix.checked_sub(1)?));
            self.current = last.map(Row::key);
        } else {
            self.wanted = place.map(|ix| self.rows[ix].key());
        }
        self.rebuild(cx);
    }

    /// Without a row of its own yet, the keyboard starts at the open page.
    fn current_ix(&self) -> usize {
        let current = self.current.as_ref().and_then(|key| {
            let known = self.current_place.get();
            if self.rows.get(known).is_some_and(|row| row.is(key)) {
                return Some(known);
            }
            let place = place_of(&self.rows, key)?;
            self.current_place.set(place);
            Some(place)
        });
        let is_open = |row: &Row| matches!(row, Row::Page(page) if *page == self.page);
        current
            .or_else(|| self.rows.iter().position(is_open))
            .unwrap_or(0)
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let ix = self.current_ix();
        self.go_to(if forward { ix + 1 } else { ix.saturating_sub(1) }, cx);
    }

    fn go_to(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(row) = self.rows.get(ix) {
            self.current = Some(row.key());
            self.current_place.set(ix);
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn open_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.current_ix();
        if self.rows.get(ix).is_some_and(Row::has_menu) {
            self.scroll.scroll_to_item(ix, ScrollStrategy::Nearest);
            self.anchor.open_menu(window, cx);
        }
    }

    /// Does what a click does; rows without a click of their own offer their menu.
    fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.rows.clone();
        match rows.get(self.current_ix()) {
            Some(Row::Page(page)) => cx.emit(SidebarEvent::Open(*page)),
            Some(Row::Section(section, _)) => {
                self.current = Some(Row::Section(*section, 0).key());
                self.toggle(*section, cx);
            }
            Some(Row::Folder { key, .. }) => self.toggle_folder(key, cx),
            Some(Row::MoreTags(_)) => self.toggle_tags(cx),
            Some(row @ Row::Ref { info, .. }) => {
                self.choose_only(row.key(), info, cx);
                cx.emit(SidebarEvent::Reveal(info.target.clone()));
            }
            Some(row) => {
                if let Row::Stash(stash) = row {
                    self.choose_stash(stash, Modifiers::none(), cx);
                }
                self.open_menu(window, cx);
            }
            None => {}
        }
    }

    /// The row the keyboard is on, with a visible ring, and the place where its menu opens.
    fn render_current(&self, element: AnyElement, cx: &App) -> AnyElement {
        div()
            .relative()
            .w_full()
            .child(element)
            .child(self.anchor.mark())
            .child(
                div()
                    .absolute()
                    .size_full()
                    .top_0()
                    .left_0()
                    .rounded(cx.theme().radius)
                    .border_1()
                    .border_color(cx.theme().ring),
            )
            .into_any_element()
    }

    /// A press moves the keyboard to the row, so that it is still there after a menu has closed.
    fn render_other(&self, row: &Row, element: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        let key = row.key();
        div()
            .w_full()
            .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                this.focus.focus(window, cx);
                this.current = Some(key.clone());
                cx.notify();
            }))
            .child(element)
            .into_any_element()
    }

    fn render_page(&self, page: Page, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let selected = self.page == page || (page == Page::Journal && self.page == Page::Rescue);
        let (icon, label) = match page {
            Page::Changes => (IconName::FileDiff, t!("app.nav.changes")),
            Page::History => (IconName::GitCommitHorizontal, t!("app.nav.history")),
            Page::Journal => (IconName::Clock, t!("app.nav.journal")),
            Page::Rescue => (IconName::ArchiveRestore, t!("app.rescue.title")),
            Page::Hosting => (IconName::GitMerge, t!("hosting.title")),
        };
        let count = match page {
            Page::Changes => self.repo.read(cx).change_count(),
            _ => 0,
        };
        let id = SharedString::from(format!("page:{page:?}"));
        let row = if selected {
            // Raised like the open tab above: both lead to the sheet
            row_frame(id, label.clone(), true, cx)
                .bg(surface::raised_fill(cx))
                .shadow(surface::raised(cx))
                .text_color(theme.tab_active_foreground)
                .font_medium()
        } else {
            row_base(id, label.clone(), false, &self.glide, cx)
        };
        row.role(gpui_kit::Role::Tab)
            .child(
                Icon::new(icon)
                    .small()
                    .when(selected, |this| this.text_color(theme.primary)),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when(count > 0, |this| {
                this.child(
                    div()
                        .px_1p5()
                        .rounded_full()
                        .bg(theme.primary)
                        .text_color(theme.primary_foreground)
                        .text_xs()
                        .child(count.to_string()),
                )
            })
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(SidebarEvent::Open(page))))
            .into_any_element()
    }

    fn render_section(
        &self,
        section: Section,
        count: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = self.look.is_open(section, count);
        let repo = self.repo.clone();
        let key = SharedString::from(format!("section:{section:?}"));
        let header = h_flex()
            .id(key.clone())
            .test_support()
            .role(gpui_kit::Role::Button)
            .aria_label(section.title())
            .aria_expanded(open)
            .h(rems(1.87))
            .w_full()
            .mt_1()
            .px_2()
            .gap_1()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .relative()
            .rounded(cx.theme().radius)
            .child(self.glide.row(key.clone().into()))
            .child(unfold::arrow(&key, open, window, cx))
            .child(div().font_semibold().truncate().child(section.title()))
            .child(count_mark(count, cx))
            .child(div().flex_1())
            .children(section.command().map(|command| {
                common::icon_button("add", IconName::Plus, command.label())
                    .xsmall()
                    .on_click(move |_, window, cx| {
                        cx.stop_propagation();
                        perform(command, None, window, cx);
                    })
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle(section, cx)));
        if section.menu().is_empty() {
            return header.into_any_element();
        }
        header
            .context_menu(move |menu, _, cx| {
                let groups = section.menu().iter().enumerate();
                groups.fold(menu.label(section.title()), |menu, (ix, group)| {
                    let menu = if ix > 0 { menu.separator() } else { menu };
                    group
                        .iter()
                        .copied()
                        .fold(menu, |menu, command| menu.item(plain_item(command, &repo, cx)))
                })
            })
            .into_any_element()
    }

    fn render_ref(&self, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let Row::Ref {
            info,
            label,
            depth,
            recent,
        } = row
        else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let (key, view) = (row.key(), cx.entity());
        let (menu_info, clicked, commit) = (info.clone(), info.clone(), info.target.clone());
        let switchable = (info.kind != RefKind::Tag && !info.is_head)
            .then(|| Target::new(&self.repo, Object::of_ref(info)));
        let icon_color = if info.is_head { theme.primary } else { muted };
        let icon = Icon::new(common::marked_icon(info)).text_color(icon_color);
        let is_next = info.kind != RefKind::Tag && self.repo.read(cx).switching_to() == Some(&info.name);
        let tracking = tracking(info);
        let waits = info.kind == RefKind::LocalBranch && self.source.has_waiting(&info.name);
        // The menu key right-clicks as well, so the row under it decides what the menu is about
        let mut label_text = if info.is_head {
            t!("repo.sidebar.current_named", name = info.name)
        } else {
            info.name.clone()
        };
        let mut tooltip = info.name.clone();
        if waits {
            for text in [&mut label_text, &mut tooltip] {
                *text = format!("{text} · {}", t!("branch_sync.waiting.mark"));
            }
        }
        // Short names are fully visible, and a tooltip would cover the row's menu
        let explains = waits || tooltip.chars().count() > LONG_NAME;
        let age = match recent {
            Some(time) => Some((
                *time,
                t!("repo.sidebar.checked_out_at", time = format::date_time(*time)),
            )),
            None if info.kind == RefKind::Tag => {
                let time = info.made();
                Some((time, t!("repo.sidebar.tagged_at", time = format::date_time(time))))
            }
            None => None,
        };
        let worktree = info.worktree.as_deref();
        let place = worktree.map(|path| t!("repo.sidebar.in_worktree", path = path.display()));
        // One tooltip at a time: that of the row says everything, or else each mark has its own
        for detail in place.iter().chain(age.as_ref().map(|(_, detail)| detail)) {
            tooltip = format!("{tooltip}\n{detail}");
        }
        let tooltip: SharedString = tooltip.into();
        let own = |detail: String| (!explains).then_some(detail);
        let place = worktree
            .zip(place)
            .map(|(path, detail)| worktree_mark(path, own(detail), cx));
        let age = age.map(|(time, detail)| self.render_age(time, own(detail), cx));
        let chosen = self.chosen.contains(&info.full_name);
        if info.is_head {
            current_row(key.clone(), label_text, chosen, &self.glide, cx)
        } else {
            row_base(key.clone(), label_text, chosen, &self.glide, cx)
        }
        .pl(indent(*depth))
        .map(|this| {
            if is_next {
                this.child(Spinner::new().xsmall())
            } else {
                this.child(icon.xsmall())
            }
        })
        .child(
            div()
                .id("ref-name")
                .test_support()
                // Its full width counts, so that the marks behind it give way first
                .flex_auto()
                .min_w_0()
                .truncate()
                .when(info.is_head, |this| this.font_semibold())
                .child(label.clone()),
        )
        .children(place)
        .when(waits, |this| {
            this.child(
                Icon::new(IconName::Archive)
                    .xsmall()
                    .flex_none()
                    .text_color(theme.warning),
            )
        })
        .when(!tracking.is_empty(), |this| {
            this.child(div().flex_none().text_xs().text_color(muted).child(tracking))
        })
        .children(age)
        .when(explains, |this| {
            this.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        })
        .on_click(
            cx.listener(move |this, event: &gpui_kit::ClickEvent, window, cx| {
                let modifiers = event.modifiers();
                if modifiers.secondary(cx) {
                    this.choose(key.clone(), &clicked, cx);
                    return;
                }
                if modifiers.shift {
                    this.choose_range(&key, cx);
                    return;
                }
                this.choose_only(key.clone(), &clicked, cx);
                // One click looks, two clicks switch: switching rewrites the working tree
                if event.click_count() == 2 {
                    if let Some(target) = &switchable {
                        perform(&registry::SWITCH, Some(target.clone()), window, cx);
                    }
                } else {
                    cx.emit(SidebarEvent::Reveal(commit.clone()));
                }
            }),
        )
        .context_menu(move |menu, window, cx| {
            let this = view.read(cx);
            let repo = this.repo.clone();
            let several = this.chosen.len() > 1 && this.chosen.contains(&menu_info.full_name);
            if several {
                let refs = this.chosen_refs(cx);
                return refs_menu(menu, &repo, refs.into(), cx);
            }
            ref_menu(menu, &repo, &menu_info, window, cx)
        })
        .into_any_element()
    }

    /// How long ago something was, at the end of a row.
    fn render_age(&self, time: i64, detail: Option<String>, cx: &App) -> AnyElement {
        let text = format::age(time);
        self.ages.borrow_mut().push((time, text.clone()));
        div()
            .id("age")
            .test_support()
            .aria_label(text.clone())
            .flex_none()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(text)
            .when_some(detail, |this, detail| {
                this.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            })
            .into_any_element()
    }

    fn render_more_tags(&self, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let label = if self.look.all_tags {
            t!("repo.sidebar.latest_tags")
        } else {
            t!("repo.sidebar.all_tags", count = count)
        };
        row_base(Row::MoreTags(count).key(), label.clone(), false, &self.glide, cx)
            .role(gpui_kit::Role::Button)
            .pl(indent(0))
            .text_color(cx.theme().primary)
            .child(div().min_w_0().truncate().child(label))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_tags(cx)))
            .into_any_element()
    }

    fn render_folder(&self, row: &Row, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Row::Folder {
            key,
            label,
            depth,
            open,
            has_head,
            refs,
        } = row
        else {
            return div().into_any_element();
        };
        let muted = cx.theme().muted_foreground;
        // Once it is open, the branch itself is there to be seen
        let hides_head = *has_head && !*open;
        let (repo, refs, key) = (self.repo.clone(), refs.clone(), key.clone());
        let label_text = if hides_head {
            t!("repo.sidebar.current_inside", name = label)
        } else {
            label.clone()
        };
        let arrow = unfold::arrow(&key, *open, window, cx).text_color(muted);
        row_base(row.key(), label_text, false, &self.glide, cx)
            .aria_expanded(*open)
            .when(hides_head, |this| lead_to_current(this, cx))
            .pl(indent(*depth))
            .child(arrow)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(hides_head, |this| this.font_semibold())
                    .child(label.clone()),
            )
            .when(hides_head, |this| {
                this.child(Icon::new(IconName::Check).xsmall().text_color(cx.theme().primary))
            })
            .child(count_mark(refs.len(), cx))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(&key, cx)))
            .context_menu(move |menu, _, cx| {
                let refs = refs.iter().map(|info| RefInfo::clone(info));
                let menu = refs_menu(menu, &repo, refs.collect(), cx).separator();
                FOLD_MENU
                    .iter()
                    .fold(menu, |menu, command| menu.item(plain_item(command, &repo, cx)))
            })
            .into_any_element()
    }

    fn render_submodule(&self, module: &Submodule, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let target = Target::new(&self.repo, Object::Submodule(module.clone()));
        let open = target.clone();
        let states = submodule_states(module, cx);
        // It has several lines, which would cover the menu of the row
        let has_menu = self.focus.contains_focused(window, cx) && !self.focus.is_focused(window);
        let tooltip: SharedString = submodule_facts(module, &states).into();
        let place = module.on_branch.clone().or_else(|| {
            module
                .checked_out
                .as_deref()
                .map(|id| format::short_id(id).to_owned())
        });
        let gap = gap(module.ahead, module.behind);
        let spoken = states.iter().map(|(text, _)| text.as_str());
        let spoken: Vec<&str> = [module.path.as_str()].into_iter().chain(spoken).collect();
        row_base(
            format!("submodule:{}", module.path).into(),
            spoken.join(" · "),
            false,
            &self.glide,
            cx,
        )
        .pl_5()
        .child(
            Icon::new(IconName::FolderGit2)
                .xsmall()
                .text_color(theme.muted_foreground),
        )
        .child(
            // The name comes first when space is short; the folder is told by the rest of the row
            div()
                .flex_none()
                .max_w(relative(0.6))
                .truncate()
                .child(format::split_path(&module.path).1.to_owned()),
        )
        .child(
            h_flex()
                .id("facts")
                .flex_1()
                .min_w_0()
                .gap_1p5()
                .justify_end()
                .text_xs()
                .text_color(theme.muted_foreground)
                .children(place.map(|place| div().min_w_0().truncate().child(place)))
                .when(!gap.is_empty(), |this| {
                    this.child(
                        div()
                            .id("gap")
                            .test_support()
                            .aria_label(gap.clone())
                            .flex_none()
                            .child(gap),
                    )
                })
                .children(
                    states
                        .into_iter()
                        .next()
                        .map(|(text, color)| div().flex_none().text_color(color).child(text)),
                )
                .when(!has_menu, |this| {
                    this.tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                }),
        )
        .on_click(move |event, window, cx| {
            if event.click_count() == 2 {
                perform(&registry::OPEN_SUBMODULE, Some(open.clone()), window, cx);
            }
        })
        .context_menu(move |menu, _, cx| submodule_menu(menu, &target, cx))
        .into_any_element()
    }

    /// The branch that is checked out. Stays in place while the list below is scrolled, and leads to its row there.
    fn render_head(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let info = self.source.refs().head()?.clone();
        let theme = cx.theme();
        let tracking = tracking(&info);
        let tooltip: SharedString = format!("{}\n{}", info.name, t!("repo.sidebar.locate_hint")).into();
        let repo = self.repo.clone();
        let label = t!("repo.sidebar.current_named", name = info.name);
        let row = row_base("current-branch".into(), label, false, &self.head_glide, cx)
            .role(gpui_kit::Role::Button)
            .map(|this| lead_to_current(this, cx))
            .child(Icon::new(IconName::Check).xsmall().text_color(theme.primary))
            // The end of a long name tells branches apart, so it comes first
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .font_semibold()
                    .child(common::path_label(&info.name, cx)),
            )
            .when(!tracking.is_empty(), |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(tracking),
                )
            })
            .child(Icon::new(IconName::LocateFixed).small().flex_none())
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .on_click(|_, window, cx| perform(&registry::LOCATE_BRANCH, None, window, cx))
            .context_menu(move |menu, window, cx| ref_menu(menu, &repo, &info, window, cx));
        let highlight = self.head_glide.layer(row_highlight(cx), theme.radius);
        Some(
            div()
                .relative()
                .flex_none()
                .px_2()
                .py_1()
                .child(highlight)
                .child(row)
                .into_any_element(),
        )
    }

    fn fold_button(&self, folded: bool) -> Button {
        let (id, icon, command) = if folded {
            ("sidebar-fold", IconName::FoldVertical, &registry::FOLD_BRANCHES)
        } else {
            (
                "sidebar-unfold",
                IconName::UnfoldVertical,
                &registry::UNFOLD_BRANCHES,
            )
        };
        let has_effect = self.look.folded != folded || !self.look.toggled.is_empty();
        common::icon_button(id, icon, command.label())
            .disabled(!has_effect || !self.look.query.trim().is_empty())
            .on_click(move |_, window, cx| perform(command, None, window, cx))
    }

    /// The filter above the list. Escape clears it.
    fn render_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let label = t!("repo.sidebar.filter");
        let query = &self.look.query;
        let input = self.filter.get_or_insert_with(|| {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(label.clone())
                    .default_value(query.clone())
            });
            cx.subscribe(&input, |this: &mut Self, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = input.read(cx).value().to_string();
                    this.set_query(&query, cx);
                }
            })
            .detach();
            input
        });
        let input = Input::new(input)
            .id("sidebar-filter")
            .small()
            .cleanable(true)
            .aria_label(label);
        h_flex()
            .flex_none()
            .px_2()
            .pt_2()
            .gap_1()
            .child(div().flex_1().min_w_0().child(input))
            .when(self.has_folders, |this| {
                this.child(self.fold_button(true)).child(self.fold_button(false))
            })
            .into_any_element()
    }

    fn render_remote(&self, remote: &Remote, count: usize, cx: &mut Context<Self>) -> AnyElement {
        let target = Target::new(&self.repo, Object::Remote(remote.clone()));
        let tooltip: SharedString = remote.fetch_url.clone().into();
        row_base(
            format!("remote:{}", remote.name).into(),
            remote.name.clone(),
            false,
            &self.glide,
            cx,
        )
        .pl_5()
        .child(
            Icon::new(IconName::Globe)
                .xsmall()
                .text_color(cx.theme().muted_foreground),
        )
        .child(div().flex_1().min_w_0().truncate().child(remote.name.clone()))
        .child(count_mark(count, cx))
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .context_menu(move |menu, _, cx| {
            let menu = add(
                menu.label(target.object.name()),
                &target,
                &[
                    &registry::FETCH_REMOTE,
                    &registry::EDIT_REMOTE,
                    &registry::COPY_REMOTE,
                    &registry::WEB_REMOTE,
                ],
                cx,
            );
            add(menu.separator(), &target, &[&registry::REMOVE_REMOTE], cx)
        })
        .into_any_element()
    }

    fn render_stash(&self, stash: &Stash, cx: &mut Context<Self>) -> AnyElement {
        let (view, clicked, pressed) = (cx.entity(), stash.clone(), stash.clone());
        let tooltip: SharedString =
            format!("{} · {}", stash.message, crate::format::date_time(stash.time)).into();
        row_base(
            format!("stash:{}", stash.id).into(),
            stash.message.clone(),
            self.stashes.contains(&stash.id),
            &self.glide,
            cx,
        )
        .pl_5()
        .child(
            Icon::new(IconName::Archive)
                .xsmall()
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(crate::format::stash_title(&stash.message)),
        )
        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
        .on_click(cx.listener(move |this, event: &gpui_kit::ClickEvent, _, cx| {
            this.choose_stash(&clicked, event.modifiers(), cx);
        }))
        .context_menu(move |menu, _, cx| {
            let this = view.read(cx);
            let target = Target::new(&this.repo, this.stashes_at(&pressed, cx));
            let menu = menu.label(target.object.name());
            if target.object.is_several() {
                return add(menu, &target, &[&registry::DROP_STASH], cx);
            }
            let menu = add(menu, &target, &[&registry::PREVIEW_STASH], cx).separator();
            let menu = add(
                menu,
                &target,
                &[
                    &registry::POP_STASH,
                    &registry::APPLY_STASH,
                    &registry::TAKE_FROM_STASH,
                    &registry::BRANCH_FROM_STASH,
                    &registry::COPY_STASH_MESSAGE,
                    &registry::COPY_STASH,
                ],
                cx,
            );
            add(menu.separator(), &target, &[&registry::DROP_STASH], cx)
        })
        .into_any_element()
    }

    fn render_worktree(&self, worktree: &Worktree, cx: &mut Context<Self>) -> AnyElement {
        let here = worktree.path == self.repo.read(cx).path();
        let name = worktree.branch.clone().unwrap_or_else(|| {
            worktree
                .path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
        });
        let target = Target::new(&self.repo, Object::Worktree(worktree.clone()));
        let open = target.clone();
        let tooltip: SharedString = worktree.path.display().to_string().into();
        let label = if here {
            t!("repo.sidebar.current_named", name = name)
        } else {
            name.clone()
        };
        let key = format!("worktree:{tooltip}").into();
        let color = if here {
            cx.theme().primary
        } else {
            cx.theme().muted_foreground
        };
        let state = if worktree.prunable {
            Some((t!("app.worktree.missing"), cx.theme().warning))
        } else {
            let locked = worktree.locked;
            locked.then(|| (t!("app.worktree.locked"), cx.theme().muted_foreground))
        };
        row_base(key, label, false, &self.glide, cx)
            .when(here, |this| lead_to_current(this, cx))
            .pl_5()
            .child(
                Icon::new(if here {
                    IconName::Check
                } else {
                    IconName::FolderTree
                })
                .xsmall()
                .text_color(color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(here, |this| this.font_semibold())
                    .child(name),
            )
            .children(state.map(|(text, color)| div().flex_none().text_xs().text_color(color).child(text)))
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .when(!here, |this| {
                this.on_click(move |event, window, cx| {
                    if event.click_count() == 2 {
                        perform(&registry::OPEN_WORKTREE, Some(open.clone()), window, cx);
                    }
                })
            })
            .context_menu(move |menu, _, cx| {
                let menu = add(
                    menu.label(target.object.name()),
                    &target,
                    &[
                        &registry::OPEN_WORKTREE,
                        &registry::WORKTREE_TERMINAL,
                        &registry::REVEAL_WORKTREE,
                        &registry::COPY_WORKTREE_PATH,
                    ],
                    cx,
                );
                let lock = match &target.object {
                    Object::Worktree(worktree) if worktree.locked => &registry::UNLOCK_WORKTREE,
                    _ => &registry::LOCK_WORKTREE,
                };
                let menu = add(
                    menu.separator(),
                    &target,
                    &[&registry::MOVE_WORKTREE, lock, &registry::DETACH_WORKTREE],
                    cx,
                );
                add(menu.separator(), &target, &[&registry::REMOVE_WORKTREE], cx)
            })
            .into_any_element()
    }
}

/// What deserves attention about a submodule, the most important first.
fn submodule_states(module: &Submodule, cx: &App) -> Vec<(String, Hsla)> {
    let theme = cx.theme();
    let state = match module.state {
        SubmoduleState::Conflict => Some((t!("app.source.conflicts"), theme.danger)),
        SubmoduleState::NotInitialized => {
            Some((t!("repo.submodule.not_initialized"), theme.muted_foreground))
        }
        SubmoduleState::Moved => Some((t!("repo.submodule.moved"), theme.warning)),
        SubmoduleState::UpToDate => None,
    };
    let dirty = module.dirty.then(|| (t!("repo.submodule.dirty"), theme.warning));
    state.into_iter().chain(dirty).collect()
}

/// Everything there is to know, a line each.
fn submodule_facts(module: &Submodule, states: &[(String, Hsla)]) -> String {
    let states: Vec<&str> = states.iter().map(|(text, _)| text.as_str()).collect();
    let short = |id: &Option<String>| id.as_deref().map(|id| format::short_id(id).to_owned());
    let recorded = short(&module.recorded).map(|id| t!("repo.submodule.at_recorded", id = id));
    let moved = module.checked_out != module.recorded;
    let here = short(&module.checked_out).filter(|_| moved);
    let gap = module.tracked.as_ref().map(|tracked| {
        t!(
            "repo.submodule.gap",
            branch = tracked,
            ahead = module.ahead,
            behind = module.behind
        )
    });
    let lines = [
        Some(module.path.clone()),
        Some(module.url.clone()),
        Some(states.join(" · ")).filter(|text| !text.is_empty()),
        recorded,
        here.map(|id| t!("repo.submodule.at_commit", id = id)),
        module
            .on_branch
            .as_ref()
            .map(|name| t!("repo.submodule.on_branch", name = name)),
        gap,
    ];
    lines.into_iter().flatten().collect::<Vec<_>>().join("\n")
}

fn submodule_menu(menu: PopupMenu, target: &Target, cx: &App) -> PopupMenu {
    let downloaded = matches!(&target.object, Object::Submodule(module) if module.is_downloaded());
    // Setting it up is an update as well, so only one of them has a use
    let get: &[&'static Command] = if downloaded {
        &[&registry::UPDATE_SUBMODULE, &registry::UPDATE_SUBMODULE_LATEST]
    } else {
        &[&registry::INIT_SUBMODULE]
    };
    let menu = menu.label(target.object.name());
    let menu = add(
        menu,
        target,
        &[&registry::OPEN_SUBMODULE, &registry::SUBMODULE_COMMITS],
        cx,
    );
    let menu = add(menu.separator(), target, get, cx);
    let menu = add(
        menu.separator(),
        target,
        &[&registry::EDIT_SUBMODULE, &registry::SYNC_SUBMODULE],
        cx,
    );
    let menu = add(
        menu.separator(),
        target,
        &[
            &registry::COPY_SUBMODULE_PATH,
            &registry::COPY_SUBMODULE_URL,
            &registry::REVEAL_SUBMODULE,
            &registry::SUBMODULE_TERMINAL,
        ],
        cx,
    );
    add(
        menu.separator(),
        target,
        &[&registry::DEINIT_SUBMODULE, &registry::REMOVE_SUBMODULE],
        cx,
    )
}

/// Entries of a section are set in a little, those in folders further.
fn indent(depth: usize) -> gpui_kit::Rems {
    // Beyond this, narrow sidebars would only show the space
    rems(1.25 + 0.75 * depth.min(6) as f32)
}

/// How many entries something has.
fn count_mark(count: usize, cx: &App) -> impl IntoElement + use<> {
    let theme = cx.theme();
    div()
        .id("count")
        .test_support()
        .aria_label(count.to_string())
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(theme.muted_foreground.opacity(0.12))
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(count.to_string())
}

/// Where a branch is checked out. Gives way to the name of the branch until only its icon is left.
fn worktree_mark(path: &Path, detail: Option<String>, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let name = folder_name(path);
    h_flex()
        .id("worktree-mark")
        .test_support()
        .aria_label(name.clone())
        .flex_shrink(1000.)
        .min_w(rems(1.5))
        .px_1p5()
        .gap_1()
        .rounded_full()
        .overflow_hidden()
        .bg(theme.muted_foreground.opacity(0.12))
        .text_xs()
        .text_color(theme.muted_foreground)
        .child(Icon::new(IconName::FolderTree).size_3().flex_none())
        .child(div().min_w_0().truncate().child(name))
        .when_some(detail, |this, detail| {
            this.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
        })
        .into_any_element()
}

/// What the row below the pointer has behind it.
fn row_highlight(cx: &App) -> gpui_kit::Hsla {
    cx.theme().sidebar_accent.opacity(0.6)
}

/// Commands for several branches or tags at once.
fn refs_menu(menu: PopupMenu, repo: &Entity<RepoState>, refs: Arc<[RefInfo]>, cx: &App) -> PopupMenu {
    let target = Target::new(repo, Object::Refs(refs));
    let menu = menu.label(target.object.name());
    let menu = add(
        menu,
        &target,
        &[&registry::REFS_PULL, &registry::REFS_PUSH, &registry::REFS_FETCH],
        cx,
    );
    add(menu.separator(), &target, &[&registry::REFS_DELETE], cx)
}

/// How far a branch is from its upstream; empty when there is nothing to say.
fn tracking(info: &RefInfo) -> String {
    if info.upstream_gone {
        return t!("app.branch.gone");
    }
    gap(info.ahead as usize, info.behind as usize)
}

/// Commits of its own, and commits it does not have yet.
fn gap(ahead: usize, behind: usize) -> String {
    match (ahead, behind) {
        (0, 0) => String::new(),
        (ahead, 0) => format!("↑{ahead}"),
        (0, behind) => format!("↓{behind}"),
        (ahead, behind) => format!("↑{ahead} ↓{behind}"),
    }
}

type RowElement = gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>>;

/// Points out what leads to the current branch: a line at the start and a tint. Weight is left to the label, because the
/// menu of a row would take it over.
fn lead_to_current(row: RowElement, cx: &App) -> RowElement {
    row.relative()
        .bg(cx.theme().primary.opacity(0.10))
        .child(common::current_bar(cx))
}

/// The row of the current branch. Only tinted, because a solid fill drowns out everything around it. The line, the check
/// mark and the weight of the label tell it apart without the color. A stronger tint means that it is selected.
fn current_row(
    id: SharedString,
    label: impl Into<SharedString>,
    selected: bool,
    glide: &Glide,
    cx: &App,
) -> RowElement {
    let tint = |strength| cx.theme().primary.opacity(strength);
    let row = row_frame(id.clone(), label, selected, cx)
        .relative()
        .child(common::current_bar(cx));
    if selected {
        row.bg(tint(0.24))
    } else {
        // The highlight shows through the tint
        row.bg(tint(0.10)).child(glide.row(id.into()))
    }
}

fn row_base(
    id: SharedString,
    label: impl Into<SharedString>,
    selected: bool,
    glide: &Glide,
    cx: &App,
) -> RowElement {
    let theme = cx.theme();
    row_frame(id.clone(), label, selected, cx)
        .when(selected, |this| {
            this.bg(theme.sidebar_accent)
                .text_color(theme.sidebar_accent_foreground)
                .font_medium()
        })
        .when(!selected, |this| this.relative().child(glide.row(id.into())))
}

fn row_frame(id: SharedString, label: impl Into<SharedString>, selected: bool, cx: &App) -> RowElement {
    h_flex()
        .id(id)
        .test_support()
        .role(gpui_kit::Role::ListItem)
        .aria_label(label.into())
        .aria_selected(selected)
        .h(rems(1.87))
        .w_full()
        .px_3()
        .gap_2()
        .rounded(cx.theme().radius)
        .text_sm()
}

fn add(menu: PopupMenu, target: &Target, commands: &[&'static Command], cx: &App) -> PopupMenu {
    commands
        .iter()
        .fold(menu, |menu, command| menu.item(item(command, target, cx)))
}

/// Commands for one branch or tag, in the same order as those of a commit.
fn ref_menu(
    menu: PopupMenu,
    repo: &Entity<RepoState>,
    info: &RefInfo,
    window: &mut Window,
    cx: &mut Context<PopupMenu>,
) -> PopupMenu {
    let target = Target::new(repo, Object::of_ref(info));
    // By default half of the window, which would cut off the end
    let menu = menu
        .max_h(window.viewport_size().height * 0.9)
        .label(info.name.clone());
    let menu = match info.kind {
        RefKind::Tag => add(menu, &target, &[&registry::CHECKOUT_TAG], cx),
        // Nothing of this applies to the branch that is checked out
        _ if info.is_head => menu,
        _ => items(menu, &[&registry::SWITCH, &registry::REF_WORKTREE], &target, cx),
    };
    let menu = add(menu, &target, &[&registry::REF_BRANCH, &registry::REF_TAG], cx)
        .when(info.kind == RefKind::LocalBranch, |menu| {
            add(menu, &target, &[&registry::BRANCH_TERMINAL], cx)
        })
        .separator();
    let menu = add(
        menu,
        &target,
        &[&registry::PREVIEW_REF, &registry::SHOW_REF, &registry::BROWSE_REF],
        cx,
    )
    .when(!info.is_head, |menu| {
        add(menu, &target, &[&registry::COMPARE_REF_HEAD], cx)
    });
    let menu = add(menu, &target, &[&registry::COMPARE_REF_FOLDER], cx);
    let compare = &[&registry::COMPARE_BASE_REF, &registry::COMPARE_REF];
    let menu = compare_menu(menu, compare, &target, window, cx)
        .when(info.kind == RefKind::Tag, |menu| {
            add(menu, &target, &[&registry::TAG_RELEASE_NOTES], cx)
        })
        .separator();
    let menu = if info.is_head {
        // It cannot be merged into itself, so these ask for the other one
        menu.item(asking_item(&registry::INTEGRATE, repo, cx))
            .item(asking_item(&registry::REBASE_ONTO, repo, cx))
    } else {
        add(menu, &target, &[&registry::INTEGRATE, &registry::REBASE_ONTO], cx)
            .when(info.kind == RefKind::LocalBranch, |menu| {
                add(menu, &target, &[&registry::SWITCH_AND_REBASE], cx)
            })
            .item(item(&registry::MISSING_COMMITS, &target, cx))
    };
    let menu = menu.when(is_flow_branch(repo, info, cx), |menu| {
        add(menu, &target, &[&registry::FLOW_FINISH], cx)
    });
    let menu = transfer_menu(menu.separator(), repo, info, cx);
    let menu = match info.kind {
        RefKind::LocalBranch => add(
            menu,
            &target,
            &[&registry::SET_UPSTREAM, &registry::RENAME_BRANCH],
            cx,
        ),
        RefKind::Tag => on_each_remote(menu, repo, info, &registry::PUSH_TAG, cx),
        RefKind::RemoteBranch => menu,
    };
    let copy: &[&'static Command] = if info.kind == RefKind::Tag {
        &[
            &registry::COPY_REF,
            &registry::COPY_REF_COMMIT,
            &registry::COPY_TAG_MESSAGE,
        ]
    } else {
        &[&registry::COPY_REF, &registry::COPY_REF_COMMIT]
    };
    let menu = submenu(
        menu.separator(),
        Some(IconName::Copy),
        t!("app.menu.copy"),
        copy,
        &target,
        window,
        cx,
    );
    let menu = add(menu, &target, &[&registry::WEB_REF, &registry::ARCHIVE_REF], cx).separator();
    let menu = add(menu, &target, &[&registry::DELETE_REF], cx);
    let menu = if info.kind == RefKind::Tag {
        on_each_remote(menu, repo, info, &registry::DELETE_REMOTE_TAG, cx)
    } else {
        menu
    };
    custom_items(menu, &target, cx)
}

/// Pulling, pushing and fetching just this branch. A tag has its own entries, one per remote.
fn transfer_menu(menu: PopupMenu, repo: &Entity<RepoState>, info: &RefInfo, cx: &App) -> PopupMenu {
    let target = Target::new(repo, Object::Refs(Arc::new([info.clone()])));
    match info.kind {
        // The same commands as in the toolbar, which also merge what does not fast-forward
        RefKind::LocalBranch if info.is_head => {
            let menu = [&registry::PULL, &registry::PULL_REBASE, &registry::PUSH]
                .into_iter()
                .fold(menu, |menu, command| menu.item(plain_item(command, repo, cx)));
            add(menu, &target, &[&registry::REFS_FETCH], cx)
        }
        RefKind::LocalBranch => add(
            menu,
            &target,
            &[&registry::REFS_PULL, &registry::REFS_PUSH, &registry::REFS_FETCH],
            cx,
        ),
        RefKind::RemoteBranch => add(menu, &target, &[&registry::REFS_FETCH], cx),
        RefKind::Tag => menu,
    }
}

fn is_flow_branch(repo: &Entity<RepoState>, info: &RefInfo, cx: &App) -> bool {
    let flow = repo.read(cx).flow.value.as_ref();
    let config = flow.and_then(|flow| flow.config.as_ref());
    config.is_some_and(|config| config.parse(&info.name).is_some())
}

/// One entry per remote, so that the destination is always visible before the click.
fn on_each_remote(
    menu: PopupMenu,
    repo: &Entity<RepoState>,
    info: &RefInfo,
    command: &'static Command,
    cx: &App,
) -> PopupMenu {
    let remotes = repo.read(cx).remotes.value.clone().unwrap_or_default();
    if remotes.is_empty() {
        let target = Target::new(repo, Object::of_ref(info));
        return menu.item(item(command, &target, cx));
    }
    remotes.iter().fold(menu, |menu, remote| {
        let object = Object::Ref {
            info: info.clone(),
            remote: Some(remote.name.clone()),
        };
        menu.item(item(command, &Target::new(repo, object), cx))
    })
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        self.anchor.clear();
        self.ages.borrow_mut().clear();
        let current = self
            .focus
            .contains_focused(window, cx)
            .then(|| self.rows.get(self.current_ix()).map(Row::key))
            .flatten();
        let filter = self.render_filter(window, cx);
        let head = self.render_head(cx);
        let list = v_flex()
            .id("sidebar")
            .test_support()
            .flex_1()
            .min_h_0()
            .w_full()
            .relative()
            .key_context(LIST_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| {
                // Away from a button in some row, which would keep Space and Enter
                this.focus.focus(window, cx);
                this.step(true, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| {
                this.focus.focus(window, cx);
                this.go_to(0, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| {
                this.focus.focus(window, cx);
                this.go_to(this.rows.len().saturating_sub(1), cx);
            }))
            .on_action(cx.listener(|this, _: &SelectPrevious, window, cx| {
                // Away from a button in some row, which would keep Space and Enter
                this.focus.focus(window, cx);
                this.step(false, cx);
            }))
            .on_action(cx.listener(|this, _: &Activate, window, cx| {
                if list::owns_key(&this.focus, window, cx) {
                    this.activate(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &QuickPreview, window, cx| {
                let (command, object) = match this.rows.get(this.current_ix()) {
                    Some(Row::Ref { info, .. }) => (&registry::PREVIEW_REF, Object::of_ref(info)),
                    Some(Row::Stash(stash)) => (&registry::PREVIEW_STASH, Object::Stash(stash.clone())),
                    _ => return,
                };
                let target = Target::new(&this.repo, object);
                list::preview(command, Some(target), &this.focus, window, cx);
            }))
            .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                this.focus.focus(window, cx);
                this.open_menu(window, cx);
            }))
            .child(self.glide.layer(row_highlight(cx), cx.theme().radius))
            .child(
                uniform_list("sidebar-rows", self.rows.len(), move |range, window, cx| {
                    view.update(cx, |this, cx| {
                        let rows = this.rows.clone();
                        range
                            .filter_map(|ix| Some((ix, rows.get(ix)?)))
                            .map(|(ix, row)| {
                                let element = match row {
                                    Row::Page(page) => this.render_page(*page, cx),
                                    Row::Section(section, count) => {
                                        this.render_section(*section, *count, window, cx)
                                    }
                                    Row::Ref { .. } => this.render_ref(row, cx),
                                    Row::Folder { .. } => this.render_folder(row, window, cx),
                                    Row::Remote(remote, count) => this.render_remote(remote, *count, cx),
                                    Row::MoreTags(count) => this.render_more_tags(*count, cx),
                                    Row::Stash(stash) => this.render_stash(stash, cx),
                                    Row::Worktree(worktree) => this.render_worktree(worktree, cx),
                                    Row::Submodule(module) => this.render_submodule(module, window, cx),
                                };
                                let element = if current.as_ref() == Some(&row.key()) {
                                    this.render_current(element, cx)
                                } else {
                                    this.render_other(row, element, cx)
                                };
                                this.entrance.apply(ix, element, window, cx)
                            })
                            .collect::<Vec<_>>()
                    })
                })
                .size_full()
                .p_2()
                .track_scroll(&self.scroll),
            )
            .child(Scrollbar::vertical(&self.scroll));
        // Outside the list, whose keys would otherwise take letters away from the text
        v_flex().size_full().child(filter).children(head).child(list)
    }
}
