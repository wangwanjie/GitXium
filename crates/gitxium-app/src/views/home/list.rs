//! The repositories of the home page: favorites, groups and the recent ones that are not arranged.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
};

use gitxium_core::{projects::Glance, worktree::Linked};
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, InteractiveElement as _, IntoElement,
    KeyDownEvent, ListOffset, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, WeakEntity, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        input::{self, Input},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem, ShowContextMenu},
        scroll::Scrollbar,
        tooltip::Tooltip,
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{
    Home, HomeEvent,
    drop::{DraggedGroup, DraggedProjects},
    home_relative,
};
use crate::{
    actions::{
        Activate, Dismiss, ExtendFirst, ExtendLast, ExtendNext, ExtendPrevious, FavoriteProjects,
        ForgetProjects, InvertSelection, LIST_CONTEXT, SelectAllRows, SelectFirst, SelectLast, SelectNext,
        SelectPrevious, item,
        keymap::is_repeat,
        own_item, perform, registry,
        target::{Object, Target},
    },
    commands::{arrange, folder_name, rename_group},
    format,
    icons::IconName,
    library::{Entry, Library},
    overview::Families,
    settings::{RecentRepo, settings},
    surface,
    views::{
        common, list,
        selection::{self, Selection},
        unfold::{self, Entrance},
    },
    windows,
};

/// What can be done with the selected repositories, in the order of their menu. A command that does not take several
/// is left out where several are selected.
const MENU: [&[&registry::Command]; 4] = [
    &[
        &registry::OPEN_PROJECT,
        &registry::PROJECT_TERMINAL,
        &registry::OPEN_IN_NEW_WINDOW,
        &registry::UPDATE_PROJECT,
    ],
    &[
        &registry::FAVORITE_PROJECT,
        &registry::DESCRIBE_PROJECT,
        &registry::GROUP_PROJECT,
        &registry::RAISE_PROJECT,
        &registry::LOWER_PROJECT,
    ],
    &[
        &registry::OPEN_TERMINAL,
        &registry::REVEAL_PROJECT,
        &registry::COPY_PROJECT_PATH,
    ],
    &[&registry::FORGET_PROJECT],
];

/// What makes sense for a worktree, which has its place below its repository.
const FOR_WORKTREES: [&registry::Command; 9] = [
    &registry::OPEN_PROJECT,
    &registry::PROJECT_TERMINAL,
    &registry::OPEN_IN_NEW_WINDOW,
    &registry::UPDATE_PROJECT,
    &registry::FAVORITE_PROJECT,
    &registry::DESCRIBE_PROJECT,
    &registry::OPEN_TERMINAL,
    &registry::REVEAL_PROJECT,
    &registry::COPY_PROJECT_PATH,
];

/// About as high as a row, for the scroll bar.
pub(super) const ROW_HEIGHT: f32 = 56.;
/// How far the content of a group is set in: its icons begin where the name of the group does.
const INDENT: f32 = 1.25;

/// Widths of the columns, in the size of the text. The branch keeps its width in a narrow window, where the name gives
/// way. Once the name has its own, both share what is left. None of it depends on the texts, so the columns are in line.
const NAME_WIDTH: f32 = 20.;
const BRANCH_WIDTH: f32 = 12.;
const MAX_BRANCH_WIDTH: f32 = 36.;
const STATE_WIDTH: f32 = 5.;
const FILTER_WIDTH: f32 = 16.;
/// From the start of a row to the middle of its tile, where the line along the worktrees goes down.
const BRANCH_LINE: f32 = 1.75;

/// Where a row is, which decides what dropping something on it means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Section {
    Favorites,
    Group(String),
    Recent,
}

impl Section {
    fn key(&self) -> String {
        match self {
            Self::Favorites => "favorite".into(),
            Self::Group(name) => format!("group:{name}"),
            Self::Recent => "recent".into(),
        }
    }

    /// Only groups can be closed, so only what is in them is shown one level below.
    fn is_group(&self) -> bool {
        matches!(self, Self::Group(_))
    }

    pub(super) fn title(&self) -> String {
        match self {
            Self::Favorites => t!("desktop.home.favorites"),
            Self::Group(name) => name.clone(),
            Self::Recent => t!("app.home.recent"),
        }
    }

    /// Puts repositories in front of another one of this section, or at its end.
    pub(super) fn take(&self, library: &mut Library, paths: &[PathBuf], before: Option<&Path>) {
        match self {
            Self::Group(name) => library.place(paths, Some(name), before),
            Self::Favorites => library.place_favorites(paths, before),
            // The order there is that of last use
            Self::Recent => {}
        }
    }
}

/// A row on the page. The repository is what counts for the selection, as a favorite may be in a group as well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    pub(super) section: Section,
    pub(super) path: PathBuf,
    /// The repository it is listed below, for a worktree.
    pub(super) main: Option<PathBuf>,
}

impl selection::Row for Place {
    type Id = PathBuf;

    fn id(&self) -> &PathBuf {
        &self.path
    }
}

/// A line of the page. Only those on screen are laid out, so a long list costs no more than a short one.
pub(super) enum Line {
    Head {
        section: Section,
        /// Those that match the filter.
        paths: Vec<PathBuf>,
        total: usize,
        /// Its rows are not listed.
        collapsed: bool,
    },
    Row {
        place: Place,
        /// Position in its section.
        ix: usize,
        row: Row,
        /// How many other worktrees it has.
        worktrees: usize,
        /// They are listed below it.
        unfolded: bool,
    },
    Worktree {
        place: Place,
        worktree: Worktree,
        /// Name of the repository.
        main: String,
    },
    /// Instead of rows.
    Empty { section: Section, filtered: bool },
}

impl Line {
    /// Whether the other line is the same one before something changed.
    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Head { section, .. }, Self::Head { section: other, .. })
            | (Self::Empty { section, .. }, Self::Empty { section: other, .. }) => section == other,
            (Self::Row { place, .. }, Self::Row { place: other, .. })
            | (Self::Worktree { place, .. }, Self::Worktree { place: other, .. }) => place == other,
            _ => false,
        }
    }
}

#[derive(Clone)]
pub(super) struct Row {
    entry: Entry,
    /// From the last time it was open, until something newer is known.
    branch: Option<String>,
    dirty: bool,
}

impl Row {
    pub(super) fn path(&self) -> &Path {
        &self.entry.path
    }

    pub(super) fn name(&self) -> String {
        let alias = self.entry.alias.clone();
        alias.unwrap_or_else(|| folder_name(&self.entry.path))
    }

    /// Everything it can be searched by, in lower case.
    fn text(&self) -> String {
        format!(
            "{} {} {} {}",
            self.name(),
            self.entry.path.display(),
            self.entry.note.as_deref().unwrap_or_default(),
            self.entry.group.as_deref().unwrap_or_default()
        )
        .to_lowercase()
    }
}

/// Another worktree of a repository on the page.
#[derive(Clone)]
pub(super) struct Worktree {
    /// As it is listed. The user may have given it a name or made it a favorite.
    entry: Entry,
    linked: Linked,
}

impl Worktree {
    fn name(&self) -> String {
        let alias = self.entry.alias.clone();
        alias.unwrap_or_else(|| folder_name(&self.entry.path))
    }

    /// Without the path, which contains the name of the repository more often than not.
    fn text(&self) -> String {
        let branch = self.linked.branch.as_deref().unwrap_or_default();
        format!("{} {branch}", self.name()).to_lowercase()
    }
}

/// A repository with its other worktrees.
struct Listed {
    row: Row,
    worktrees: Vec<Worktree>,
}

impl Listed {
    /// Whether the repository is searched for, and which of its worktrees are. Those have to have one of the words
    /// themselves, or all of them would be found with the repository.
    fn search(&self, words: &[String]) -> (bool, Vec<Worktree>) {
        let own = self.row.text();
        let found = self.worktrees.iter().filter(|worktree| {
            let text = worktree.text();
            let has = |word: &String| text.contains(word.as_str());
            words.iter().any(has) && words.iter().all(|word| has(word) || own.contains(word.as_str()))
        });
        let is_found = words.iter().all(|word| own.contains(word.as_str()));
        (is_found, found.cloned().collect())
    }
}

/// Puts worktrees below their repositories. One that is on the page itself moves there, unless it is a favorite and
/// its repository is none: favorites are listed in addition to their other place anyway.
fn nest(sections: Vec<(Section, Vec<Row>)>, families: &Families) -> Vec<(Section, Vec<Listed>)> {
    let own = |row: &Row| families.get(&row.entry.path).map(|family| family.own.as_path());
    let all: HashSet<&Path> = sections
        .iter()
        .flat_map(|(_, rows)| rows)
        .filter_map(own)
        .collect();
    let known: HashMap<&Path, &Entry> = sections
        .iter()
        .flat_map(|(_, rows)| rows)
        .filter_map(|row| Some((own(row)?, &row.entry)))
        .collect();
    let nested = sections.iter().map(|(section, rows)| {
        let here: HashSet<&Path>;
        let mains = if *section == Section::Favorites {
            here = rows.iter().filter_map(own).collect();
            &here
        } else {
            &all
        };
        let listed = rows.iter().filter_map(|row| {
            let Some(family) = families.get(&row.entry.path) else {
                return Some(Listed {
                    row: row.clone(),
                    worktrees: Vec::new(),
                });
            };
            if family.is_linked() {
                return (!mains.contains(family.main.as_path())).then(|| Listed {
                    row: row.clone(),
                    worktrees: Vec::new(),
                });
            }
            let worktrees = family.linked.iter().map(|linked| {
                let entry = known.get(linked.path.as_path());
                Worktree {
                    entry: entry.map_or_else(|| Entry::at(&linked.path), |entry| (*entry).clone()),
                    linked: linked.clone(),
                }
            });
            Some(Listed {
                row: row.clone(),
                worktrees: worktrees.collect(),
            })
        });
        (section.clone(), listed.collect())
    });
    nested.collect()
}

/// All sections with their rows. A favorite that is in a group is in both places.
pub(super) fn sections(library: &Library, recent: &[RecentRepo]) -> Vec<(Section, Vec<Row>)> {
    let row = |entry: &Entry| {
        let last = recent.iter().find(|recent| recent.path == entry.path);
        Row {
            entry: entry.clone(),
            branch: last.and_then(|last| last.branch.clone()),
            dirty: last.is_some_and(|last| last.dirty),
        }
    };
    let favorites = library.entries.iter().filter(|entry| entry.favorite);
    let mut all = vec![(Section::Favorites, favorites.map(row).collect())];
    all.extend(library.groups.iter().map(|group| {
        let rows = library.of_group(Some(&group.name)).map(row).collect();
        (Section::Group(group.name.clone()), rows)
    }));
    let is_arranged = |entry: &Entry| entry.favorite || entry.group.is_some();
    let mut rest: Vec<Row> = recent
        .iter()
        .map(|recent| {
            let entry = library.find(&recent.path).cloned();
            row(&entry.unwrap_or_else(|| Entry::at(&recent.path)))
        })
        .filter(|row| !is_arranged(&row.entry))
        .collect();
    // Named or annotated, but not opened for a long time
    let forgotten = library
        .entries
        .iter()
        .filter(|entry| !is_arranged(entry) && recent.iter().all(|recent| recent.path != entry.path));
    rest.extend(forgotten.map(row));
    all.push((Section::Recent, rest));
    all
}

impl Home {
    /// Asks how the listed repositories stand. For when the page comes into view. Worktrees are asked about once they
    /// are drawn.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        if let Some(recap) = &self.recap {
            recap.update(cx, |recap, cx| recap.look(cx));
        }
        let settings = settings(cx);
        let sections = sections(&settings.desktop.library, &settings.recent);
        let mut seen = HashSet::new();
        let rows = sections.iter().flat_map(|(_, rows)| rows);
        let all: Vec<PathBuf> = rows
            .map(|row| row.entry.path.clone())
            .filter(|path| seen.insert(path.clone()))
            .collect();
        let mut seen = HashSet::new();
        let repositories: Vec<PathBuf> = nest(sections, &self.families)
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .map(|listed| listed.row.entry.path)
            .filter(|path| seen.insert(path.clone()))
            .collect();
        self.overviews.update(cx, |overviews, cx| {
            overviews.read_families(all, cx);
            overviews.refresh(repositories, cx);
        });
        cx.notify();
    }

    fn words(&self, cx: &App) -> Vec<String> {
        let query = self.filter.read(cx).value().to_lowercase();
        query.split_whitespace().map(str::to_owned).collect()
    }

    /// Works out the lines again after the filter or the settings changed, and lets go of selected repositories that are
    /// not on the page any more.
    pub(super) fn rebuild(&mut self, cx: &mut Context<Self>) {
        let words = self.words(cx);
        let filtered = !words.is_empty();
        let settings = settings(cx);
        let library = &settings.desktop.library;
        self.families = self.overviews.read(cx).families().clone();
        let all = nest(sections(library, &settings.recent), &self.families);
        let nothing = all.iter().all(|(_, rows)| rows.is_empty());
        let listed = all.iter().flat_map(|(_, rows)| rows);
        self.count = listed
            .map(|listed| listed.row.path())
            .collect::<HashSet<_>>()
            .len();
        self.found = None;
        let mut lines = Vec::new();
        for (section, rows) in all {
            let total = rows.len();
            let rows: Vec<(Row, usize, Vec<Worktree>)> = rows
                .into_iter()
                .filter_map(|listed| {
                    let count = listed.worktrees.len();
                    let is_folded = library.folded.contains(listed.row.path());
                    if !filtered {
                        let shown = if is_folded { Vec::new() } else { listed.worktrees };
                        return Some((listed.row, count, shown));
                    }
                    let (is_found, found) = listed.search(&words);
                    let first = if is_found { None } else { found.first() };
                    if !is_found && first.is_none() {
                        return None;
                    }
                    if self.found.is_none() {
                        let path = first.map_or(listed.row.path(), |worktree| &worktree.entry.path);
                        self.found = Some(path.to_owned());
                    }
                    let shown = if found.is_empty() && !is_folded {
                        listed.worktrees
                    } else {
                        found
                    };
                    Some((listed.row, count, shown))
                })
                .collect();
            let hidden = match section {
                // An empty group is still a place to drop something on
                Section::Group(_) => filtered && rows.is_empty(),
                Section::Favorites => rows.is_empty(),
                Section::Recent => rows.is_empty() && !nothing,
            };
            if hidden {
                continue;
            }
            let collapsed =
                !filtered && matches!(&section, Section::Group(name) if library.is_collapsed(name));
            lines.push(Line::Head {
                section: section.clone(),
                paths: rows.iter().map(|(row, ..)| row.entry.path.clone()).collect(),
                total,
                collapsed,
            });
            if collapsed {
                continue;
            }
            if rows.is_empty() {
                lines.push(Line::Empty { section, filtered });
                continue;
            }
            for (ix, (row, worktrees, shown)) in rows.into_iter().enumerate() {
                let (path, main) = (row.entry.path.clone(), row.name());
                lines.push(Line::Row {
                    place: Place {
                        section: section.clone(),
                        path: path.clone(),
                        main: None,
                    },
                    ix,
                    row,
                    worktrees,
                    unfolded: !shown.is_empty(),
                });
                lines.extend(shown.into_iter().map(|worktree| Line::Worktree {
                    place: Place {
                        section: section.clone(),
                        path: worktree.entry.path.clone(),
                        main: Some(path.clone()),
                    },
                    worktree,
                    main: main.clone(),
                }));
            }
        }
        self.places = lines
            .iter()
            .filter_map(|line| match line {
                Line::Row { place, .. } | Line::Worktree { place, .. } => Some(place.clone()),
                _ => None,
            })
            .collect();
        self.show_lines(lines);
        self.selected.prune(&self.places);
        self.selection_changed(cx);
    }

    /// Exchanges the lines. The one at the top of the window stays there if it is still on the page.
    fn show_lines(&mut self, lines: Vec<Line>) {
        let opened = if std::mem::take(&mut self.opening) {
            unfold::added(self.lines.len(), lines.len(), |ix, new| {
                self.lines[ix].is_same(&lines[new])
            })
        } else {
            0..0
        };
        self.entrance = Entrance::of(opened);
        let mut top = self.scroll.logical_scroll_top();
        // At the very top the page stays there, or a first favorite would appear out of sight
        let is_scrolled = top.item_ix > 0 || top.offset_in_item > px(0.);
        if is_scrolled
            && let Some(line) = self.lines.get(top.item_ix)
            && let Some(ix) = lines.iter().position(|new| new.is_same(line))
        {
            top.item_ix = ix;
        }
        // Keeps the scroll bar steady until each line has been measured
        self.scroll.reset_with_uniform_height(lines.len(), px(ROW_HEIGHT));
        self.scroll.scroll_to(top);
        self.lines = lines.into();
    }

    /// What a command acts on that is not started from a menu.
    pub fn selection(&self) -> Option<Object> {
        Object::of_projects(self.selected_paths.to_vec())
    }

    /// Gives the keyboard to the filter, from which the arrow leads to the rows and Enter opens what was found.
    pub fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_recap(window, cx);
        self.filter.update(cx, |filter, cx| filter.focus(window, cx));
    }

    /// Opens the first repository that was searched for. Without a search nothing is meant yet.
    pub(super) fn open_found(&self, cx: &mut Context<Self>) {
        if self.filter.read(cx).value().trim().is_empty() {
            return;
        }
        if let Some(found) = &self.found {
            cx.emit(HomeEvent::Open(found.clone()));
        }
    }

    fn line_of(&self, place: &Place) -> Option<&Line> {
        self.lines.iter().find(|line| match line {
            Line::Row { place: other, .. } | Line::Worktree { place: other, .. } => other == place,
            _ => false,
        })
    }

    /// Lists the worktrees of a repository, or only the repository. Remembered for the next time.
    pub(super) fn fold_worktrees(&mut self, path: &Path, folded: bool, cx: &mut Context<Self>) {
        self.opening = !folded;
        arrange(cx, |library| library.set_folded(path, folded));
    }

    /// The arrow keys open and close the worktrees of a repository, and lead from one of them back to it.
    fn step_sideways(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(place) = self.selected.cursor().cloned() else {
            return false;
        };
        let line = self.line_of(&place);
        if let (Some(Line::Worktree { .. }), Some(main), false) = (line, &place.main, forward) {
            let main = Place {
                path: main.clone(),
                main: None,
                ..place.clone()
            };
            self.select(|selected, _| selected.select(main), cx);
            self.reveal_cursor();
            return true;
        }
        let Some(Line::Row {
            worktrees: 1..,
            unfolded,
            ..
        }) = line
        else {
            return false;
        };
        match (forward, *unfolded) {
            (true, true) => self.step(true, false, window, cx),
            (false, false) => return false,
            (forward, _) => self.fold_worktrees(&place.path, !forward, cx),
        }
        true
    }

    /// Gives the keyboard to the list.
    pub fn focus_list(&self, window: &mut Window, cx: &mut Context<Self>) {
        match &self.recap {
            Some(recap) => recap.update(cx, |recap, cx| recap.focus(window, cx)),
            None => self.focus.focus(window, cx),
        }
    }

    /// Changes the selection with the rows on the page at hand.
    pub(super) fn select(
        &mut self,
        edit: impl FnOnce(&mut Selection<Place>, &[Place]),
        cx: &mut Context<Self>,
    ) {
        edit(&mut self.selected, &self.places);
        self.selection_changed(cx);
    }

    fn selection_changed(&mut self, cx: &mut Context<Self>) {
        let mut seen = HashSet::new();
        let paths = self.places.iter().map(|place| &place.path);
        let paths = paths.filter(|path| self.selected.contains(path) && seen.insert(*path));
        let paths: Rc<[PathBuf]> = paths.cloned().collect();
        // Worktrees have no place of their own to be moved or taken off
        let own = self.places.iter().filter(|place| place.main.is_none());
        let own: HashSet<&PathBuf> = own.map(|place| &place.path).collect();
        self.selected_repositories = paths.iter().filter(|path| own.contains(path)).cloned().collect();
        if self.selected_paths != paths {
            self.selected_paths = paths;
            cx.emit(HomeEvent::Selected);
        }
        cx.notify();
    }

    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selected.clear() {
            self.selection_changed(cx);
        }
    }

    fn click_row(&mut self, place: Place, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        // The page behind it clears the selection
        cx.stop_propagation();
        self.focus.focus(window, cx);
        let modifiers = event.modifiers();
        let opens = event.click_count() == 2 && !modifiers.modified();
        let path = place.path.clone();
        let places = &self.places;
        self.selected.click(place, modifiers, || places.clone(), cx);
        self.selection_changed(cx);
        if opens {
            cx.emit(HomeEvent::Open(path));
        }
    }

    fn step(&mut self, forward: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Away from a button in some row, which would keep Enter
        self.focus.focus(window, cx);
        self.select(|selected, places| selected.step(forward, extend, places), cx);
        self.reveal_cursor();
    }

    fn jump(&mut self, last: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.select(|selected, places| selected.jump(last, extend, places), cx);
        self.reveal_cursor();
    }

    fn reveal_cursor(&self) {
        let cursor = self.selected.cursor();
        let is_cursor = |line: &Line| match line {
            Line::Row { place, .. } | Line::Worktree { place, .. } => Some(place) == cursor,
            _ => false,
        };
        let Some(ix) = self.lines.iter().position(is_cursor) else {
            return;
        };
        if self.scroll.bounds_for_item(ix).is_some() {
            self.scroll.scroll_to_reveal_item(ix);
        } else {
            // Too far away to be measured already
            self.scroll.scroll_to(ListOffset {
                item_ix: ix,
                offset_in_item: px(0.),
            });
        }
    }

    /// Commands for all selected repositories.
    fn menu(&self, menu: PopupMenu, owner: WeakEntity<Self>, cx: &App) -> PopupMenu {
        let Some(object) = self.selection() else {
            return menu;
        };
        let several = object.is_several();
        let menu = if several { menu.label(object.name()) } else { menu };
        let target = Target::outside(object);
        let library = &settings(cx).desktop.library;
        // The recent ones are in the order of their last use
        let is_arranged = target.object.projects().iter().all(|path| {
            let entry = library.find(path);
            entry.is_some_and(|entry| entry.favorite || entry.group.is_some())
        });
        let has_worktree = self.selected_repositories.len() < self.selected_paths.len();
        let is_offered = |command: &registry::Command| {
            if has_worktree && !FOR_WORKTREES.contains(&command) {
                return false;
            }
            let moves = *command == registry::RAISE_PROJECT || *command == registry::LOWER_PROJECT;
            (!several || command.takes_several()) && (!moves || is_arranged)
        };
        let menu = MENU.iter().enumerate().fold(menu, |menu, (ix, commands)| {
            let mut offered = commands.iter().filter(|command| is_offered(command)).peekable();
            let menu = if ix > 0 && offered.peek().is_some() {
                menu.separator()
            } else {
                menu
            };
            offered.fold(menu, |menu, command| menu.item(item(command, &target, cx)))
        });
        let line = self.selected.cursor().and_then(|place| self.line_of(place));
        let Some(Line::Row {
            place,
            worktrees: count @ 1..,
            unfolded,
            ..
        }) = line.filter(|_| !several && self.words(cx).is_empty())
        else {
            return menu;
        };
        let (path, folded) = (place.path.clone(), *unfolded);
        menu.separator().item(own_item(
            worktrees_label(*count, *unfolded),
            &Ok(()),
            move |_, cx| {
                let _ = owner.update(cx, |this, cx| this.fold_worktrees(&path, folded, cx));
            },
        ))
    }

    /// Opens or closes all groups. A search shows them open whatever they are, so there is nothing to see then.
    fn fold_button(&self, collapse: bool, cx: &mut Context<Self>) -> Button {
        let groups = &settings(cx).desktop.library.groups;
        let has_effect = groups.iter().any(|group| group.collapsed != collapse);
        let (id, icon, label) = if collapse {
            (
                "home-collapse-all",
                IconName::FoldVertical,
                t!("desktop.home.collapse_all"),
            )
        } else {
            (
                "home-expand-all",
                IconName::UnfoldVertical,
                t!("desktop.home.expand_all"),
            )
        };
        common::icon_button(id, icon, label)
            .small()
            .disabled(!has_effect || !self.words(cx).is_empty())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.opening = !collapse;
                arrange(cx, |library| library.set_all_collapsed(collapse));
            }))
    }

    /// Stays above the repositories while they are scrolled.
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_running = self.updating.is_running();
        let has_groups = !settings(cx).desktop.library.groups.is_empty();
        let count = self.count;
        h_flex()
            .flex_none()
            .px_6()
            .pt_4()
            .pb_2()
            .gap_2()
            .child(
                div()
                    .flex_none()
                    .text_lg()
                    .font_semibold()
                    .child(t!("desktop.home.list")),
            )
            .when(count > 0, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px_1p5()
                        .rounded_full()
                        .bg(cx.theme().muted)
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(count.to_string()),
                )
            })
            .child(div().flex_1())
            .child(
                h_flex()
                    // Only the empty space of the page clears the selection
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .min_w_0()
                    .gap_1()
                    .when(is_running, |this| {
                        this.child(
                            Button::new("stop-updating")
                                .small()
                                .label(t!("desktop.update.stop"))
                                .on_click(cx.listener(|this, _, _, cx| this.stop_updating(cx))),
                        )
                    })
                    .when(has_groups, |this| {
                        this.child(self.fold_button(false, cx))
                            .child(self.fold_button(true, cx))
                    })
                    .child(
                        div()
                            .w(rems(FILTER_WIDTH))
                            .min_w_0()
                            // One line has no other use for the key, and the rows are right below
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                                let key = &event.keystroke;
                                if key.key == "down" && !key.modifiers.modified() {
                                    cx.stop_propagation();
                                    this.step(true, false, window, cx);
                                }
                            }))
                            .child(
                                Input::new(&self.filter)
                                    .id("home-filter")
                                    .aria_label(t!("desktop.home.filter"))
                                    .small()
                                    .prefix(
                                        Icon::new(IconName::Search)
                                            .xsmall()
                                            .text_color(cx.theme().muted_foreground),
                                    )
                                    .cleanable(true),
                            ),
                    ),
            )
            .into_any_element()
    }

    /// The repositories with their header, which have the keyboard. Text typed into the filter is left alone by the keys of lists.
    pub(super) fn render_list(&self, notice: Option<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let is_unused = self.places.is_empty()
            && self.words(cx).is_empty()
            && settings(cx).desktop.library.groups.is_empty();
        let content = if is_unused {
            common::empty(
                IconName::FolderGit2,
                t!("desktop.home.no_repositories"),
                t!("app.home.no_recent"),
                cx,
            )
        } else {
            gpui_kit::list(self.scroll.clone(), move |ix, window, cx| {
                view.update(cx, |this, cx| this.render_line(ix, window, cx))
            })
            .size_full()
            .into_any_element()
        };
        v_flex()
            .id("home-list")
            .test_support()
            .size_full()
            .when(self.is_page_drop_target(), |this| {
                this.bg(cx.theme().primary.opacity(0.08))
            })
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .role(gpui_kit::Role::List)
            .aria_label(t!("desktop.home.list"))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| this.step(true, false, window, cx)))
            .on_action(cx.listener(|this, _: &SelectFirst, window, cx| this.jump(false, false, window, cx)))
            .on_action(cx.listener(|this, _: &SelectLast, window, cx| this.jump(true, false, window, cx)))
            .on_action(
                cx.listener(|this, _: &SelectPrevious, window, cx| this.step(false, false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ExtendNext, window, cx| this.step(true, true, window, cx)))
            .on_action(cx.listener(|this, _: &ExtendFirst, window, cx| this.jump(false, true, window, cx)))
            .on_action(cx.listener(|this, _: &ExtendLast, window, cx| this.jump(true, true, window, cx)))
            .on_action(cx.listener(|this, _: &ExtendPrevious, window, cx| this.step(false, true, window, cx)))
            .on_action(cx.listener(|this, _: &SelectAllRows, _, cx| {
                this.select(|selected, places| selected.select_all(places), cx);
            }))
            // The entry of the Edit menu
            .on_action(cx.listener(|this, _: &input::SelectAll, _, cx| {
                this.select(|selected, places| selected.select_all(places), cx);
            }))
            .on_action(cx.listener(|this, _: &InvertSelection, _, cx| {
                if !is_repeat(&registry::LIST_INVERT, cx) {
                    this.select(|selected, places| selected.invert(places), cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ForgetProjects, window, cx| {
                // Nothing is selected afterwards, so holding the key does not take off more
                if let Some(object) = Object::of_projects(this.selected_repositories.to_vec()) {
                    perform(
                        &registry::FORGET_PROJECT,
                        Some(Target::outside(object)),
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &FavoriteProjects, window, cx| {
                if !is_repeat(&registry::FAVORITE_PROJECT, cx)
                    && let Some(object) = this.selection()
                {
                    perform(
                        &registry::FAVORITE_PROJECT,
                        Some(Target::outside(object)),
                        window,
                        cx,
                    );
                }
            }))
            .on_action(cx.listener(|this, _: &Activate, window, cx| {
                if list::owns_key(&this.focus, window, cx)
                    && let Some(object) = this.selection()
                {
                    perform(&registry::OPEN_PROJECT, Some(Target::outside(object)), window, cx);
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                let forward = match key.key.as_str() {
                    "left" => false,
                    "right" => true,
                    _ => return,
                };
                let is_meant = this.focus.is_focused(window) && !key.modifiers.modified();
                if is_meant && this.step_sideways(forward, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                if this.selected.is_empty() {
                    cx.propagate();
                } else {
                    this.clear_selection(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ShowContextMenu, window, cx| {
                let current = this.selected.cursor();
                if current.is_some_and(|place| this.selected.contains(&place.path)) {
                    this.reveal_cursor();
                    this.anchor.open_menu(window, cx);
                }
            }))
            .child(self.render_header(cx))
            .children(notice.map(|notice| div().flex_none().px_6().py_2().child(notice)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(self.glide.layer(cx.theme().list_hover, cx.theme().radius))
                    .child(content)
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .into_any_element()
    }

    fn render_line(&self, ix: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let lines = self.lines.clone();
        let content = match lines.get(ix) {
            Some(Line::Head {
                section,
                paths,
                total,
                collapsed,
            }) => {
                let head = self.render_head(section, paths, *total, *collapsed, window, cx);
                div().when(ix > 0, |this| this.pt_4()).child(head)
            }
            Some(Line::Row {
                place,
                ix: number,
                row,
                worktrees,
                unfolded,
            }) => {
                let mark = (*worktrees > 0)
                    .then(|| self.render_worktree_count(place, *worktrees, *unfolded, window, cx));
                div()
                    .relative()
                    .pt_1()
                    .when(self.is_drop_target(&place.section), |this| {
                        this.bg(cx.theme().drop_target)
                    })
                    .when(place.section.is_group(), |this| this.pl(rems(INDENT)))
                    .child(self.render_row(place, *number, row, mark, cx))
                    .children(self.render_drop_mark(ix, cx))
            }
            Some(Line::Worktree {
                place,
                worktree,
                main,
            }) => {
                if !worktree.linked.missing {
                    let overviews = self.overviews.clone();
                    overviews.update(cx, |overviews, cx| overviews.show(&place.path, cx));
                }
                let indent = if place.section.is_group() { INDENT } else { 0. };
                div()
                    .relative()
                    .when(self.is_drop_target(&place.section), |this| {
                        this.bg(cx.theme().drop_target)
                    })
                    .pl(rems(indent))
                    .child(self.render_worktree(place, worktree, main, cx))
                    // Drawn piece by piece, without a gap from one worktree to the next
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(rems(indent + BRANCH_LINE))
                            .w(px(1.))
                            .bg(cx.theme().border),
                    )
                    .children(self.render_drop_mark(ix, cx))
            }
            Some(Line::Empty { section, filtered }) => {
                let hint = match section {
                    Section::Group(_) => t!("desktop.home.empty_group"),
                    _ if *filtered => t!("desktop.home.nothing_found"),
                    _ => t!("app.home.no_recent"),
                };
                div()
                    .px_3()
                    .when(section.is_group(), |this| this.ml(rems(INDENT)))
                    .when(self.is_drop_target(section), |this| {
                        this.bg(cx.theme().drop_target)
                    })
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint)
            }
            None => return div().into_any_element(),
        };
        let is_last = ix + 1 == lines.len();
        // The rows carry their own padding for the hover color
        let line = div()
            .w_full()
            .px_3()
            .when(is_last, |this| this.pb_6())
            .child(content)
            .into_any_element();
        self.entrance.apply(ix, line, window, cx)
    }

    fn render_head(
        &self,
        section: &Section,
        paths: &[PathBuf],
        total: usize,
        collapsed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = SharedString::from(format!("head:{}", section.key()));
        let arrow = unfold::arrow(&key, !collapsed, window, cx);
        let theme = cx.theme();
        let title: SharedString = section.title().into();
        let highlight = theme.drop_target;
        let head = h_flex()
            .id(key.clone())
            .test_support()
            .aria_label(title.clone())
            .group("section-head")
            .h_7()
            .px_3()
            .gap_2()
            .rounded(theme.radius)
            .text_sm()
            .font_semibold()
            .text_color(theme.muted_foreground)
            .when(self.is_drop_target(section), |this| this.bg(highlight));
        let update = (*section != Section::Recent && !paths.is_empty()).then(|| {
            let paths = paths.to_vec();
            common::icon_button(
                "update-group",
                IconName::ArrowDownToLine,
                t!("desktop.home.update_group"),
            )
            .xsmall()
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.update_these(paths.clone(), window, cx);
            }))
        });
        let count = div().text_xs().font_normal().child(total.to_string());
        let Section::Group(name) = section else {
            return head
                .child(title)
                .child(count)
                .child(div().flex_1())
                .children(update)
                .into_any_element();
        };
        let (toggled, moved, menu) = (name.clone(), name.clone(), name.clone());
        let shadow = title.clone();
        head.relative()
            .child(self.glide.row(key.into()))
            .child(arrow)
            .child(div().min_w_0().truncate().child(title))
            .child(count)
            .child(div().flex_1())
            .children(update)
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.opening = collapsed;
                arrange(cx, |library| library.toggle_group(&toggled));
            }))
            .on_drag(DraggedGroup(name.clone()), move |_, _, _, cx| {
                cx.new(|_| common::DragImage(shadow.clone()))
            })
            .drag_over::<DraggedGroup>(move |style, _, _, _| style.bg(highlight))
            .on_drop(move |dragged: &DraggedGroup, _, cx| {
                arrange(cx, |library| library.move_group(&dragged.0, Some(&moved)));
            })
            .context_menu(move |popup, _, _| {
                let (renamed, removed) = (menu.clone(), menu.clone());
                let entry = |label: String| PopupMenuItem::new(label);
                popup
                    .item(
                        entry(t!("desktop.home.rename_group")).on_click(move |_, window, cx| {
                            rename_group(renamed.clone(), window, cx);
                        }),
                    )
                    .item(entry(t!("desktop.home.remove_group")).on_click(move |_, _, cx| {
                        arrange(cx, |library| library.remove_group(&removed));
                    }))
                    .separator()
                    .item(entry(t!("desktop.home.expand_all")).on_click(|_, _, cx| {
                        arrange(cx, |library| library.set_all_collapsed(false));
                    }))
                    .item(entry(t!("desktop.home.collapse_all")).on_click(|_, _, cx| {
                        arrange(cx, |library| library.set_all_collapsed(true));
                    }))
            })
            .into_any_element()
    }

    /// How many worktrees a repository has, which opens and closes the list of them.
    fn render_worktree_count(
        &self,
        place: &Place,
        count: usize,
        unfolded: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = format!("{}:{}", place.section.key(), place.path.display());
        let arrow = unfold::arrow(&key, unfolded, window, cx);
        let label: SharedString = worktrees_label(count, unfolded).into();
        let theme = cx.theme();
        let (path, hover) = (place.path.clone(), theme.muted_foreground.opacity(0.22));
        h_flex()
            .id("worktrees")
            .test_support()
            .role(gpui_kit::Role::Button)
            .aria_label(label.clone())
            .aria_expanded(unfolded)
            .flex_none()
            .px_1p5()
            .gap_1()
            .rounded_full()
            .bg(theme.muted_foreground.opacity(0.12))
            .hover(|this| this.bg(hover))
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(Icon::new(IconName::FolderTree).size_3())
            .child(count.to_string())
            .child(arrow)
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.focus.focus(window, cx);
                this.fold_worktrees(&path, unfolded, cx);
            }))
            .into_any_element()
    }

    fn render_worktree(
        &self,
        place: &Place,
        worktree: &Worktree,
        main: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (path, linked) = (&place.path, &worktree.linked);
        let glance = self.overviews.read(cx).of(path).flatten();
        let unreadable = matches!(self.overviews.read(cx).of(path), Some(None));
        let outcome = self.updating.of(path);
        let attention = outcome.is_some_and(|outcome| outcome.needs_attention());
        let second: SharedString = match (outcome, &worktree.entry.note) {
            (Some(outcome), _) => outcome.text().into(),
            (None, Some(note)) => note.clone().into(),
            (None, None) => home_relative(path),
        };
        let name: SharedString = worktree.name().into();
        let branch = match (glance, &linked.detached) {
            (Some(glance), _) if glance.branch.is_some() => glance.branch.clone(),
            (_, Some(id)) => Some(t!("app.worktree.detached", id = format::short_id(id))),
            _ => linked.branch.clone(),
        };
        let mut badges = Vec::new();
        let mut distance = glance.map_or((0, 0), |glance| (glance.ahead, glance.behind));
        if linked.missing {
            badges.push(badge(t!("app.worktree.missing"), theme.warning));
        } else if unreadable {
            badges.push(badge(t!("desktop.home.missing"), theme.danger));
        } else if let Some(glance) = glance {
            badges = self.render_badges(glance, cx);
            if badges.is_empty() && glance.ahead > 0 {
                badges.push(badge(
                    t!("desktop.home.to_push", count = glance.ahead),
                    theme.primary,
                ));
                // Said once is enough
                distance.0 = 0;
            } else if badges.is_empty() {
                badges.push(badge(t!("desktop.home.clean"), theme.success));
            }
        }
        let favorite = worktree.entry.favorite;
        let key = format!("worktree:{}:{}", place.section.key(), path.display());
        let muted = theme.muted_foreground;
        let row = self
            .row_frame(SharedString::from(key).into(), place, name.clone(), cx)
            .aria_label(t!("desktop.home.worktree_of", name = name, main = main))
            .py_1()
            // As wide as the tile of a repository, so that the columns are in line
            .child(div().size_8().flex_none())
            .child(
                h_flex()
                    .flex_grow(1.)
                    .flex_shrink(1.)
                    .flex_basis(rems(NAME_WIDTH))
                    .min_w_0()
                    .gap_2()
                    .child(
                        Icon::new(IconName::FolderTree)
                            .small()
                            .flex_none()
                            .text_color(muted),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(name_line(
                                name,
                                linked.locked,
                                is_open(path, &linked.path, cx),
                                cx,
                            ))
                            .child(second_line(second, attention, cx)),
                    ),
            )
            .child(render_branch(branch, distance, cx))
            .child(state_column(badges))
            .children(row_buttons(path, favorite, cx))
            .child(div().flex_none().size_5());
        Self::with_menu(row, cx)
    }

    /// What all rows do: they are selected, opened, and have a menu.
    fn row_frame(
        &self,
        id: gpui_kit::ElementId,
        place: &Place,
        label: SharedString,
        cx: &mut Context<Self>,
    ) -> RowElement {
        let is_selected = self.selected.contains(&place.path);
        let is_current = self.selected.cursor() == Some(place);
        let (clicked, pressed) = (place.clone(), place.clone());
        h_flex()
            .id(id.clone())
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(label)
            .aria_selected(is_selected)
            .relative()
            .px_3()
            .gap_3()
            .rounded(cx.theme().radius)
            .when(is_selected, |this| this.bg(common::selection(cx)))
            .when(!is_selected, |this| this.child(self.glide.row(id)))
            .when(is_current, |this| this.child(self.anchor.mark()))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.click_row(clicked.clone(), event, window, cx);
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, _, window, cx| {
                    // The menu gives the focus back to where it was before
                    this.focus.focus(window, cx);
                    if !this.selected.contains(&pressed.path) {
                        this.select(|selected, _| selected.select(pressed.clone()), cx);
                    }
                }),
            )
    }

    /// Comes last, as nothing else can be said about a row with a menu.
    fn with_menu(row: RowElement, cx: &Context<Self>) -> AnyElement {
        let owner = cx.entity().downgrade();
        row.context_menu(move |menu, _, cx| match owner.upgrade() {
            Some(this) => this.read(cx).menu(menu, owner.clone(), cx),
            None => menu,
        })
        .into_any_element()
    }

    fn render_row(
        &self,
        place: &Place,
        ix: usize,
        row: &Row,
        worktrees: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let Place { section, path, .. } = place.clone();
        let known = self.overviews.read(cx).of(&path);
        let glance = known.flatten();
        let missing = matches!(known, Some(None));
        let branch = match glance {
            Some(glance) => glance.branch.clone(),
            None => row.branch.clone(),
        };
        let outcome = self
            .updating
            .of(&path)
            .map(|outcome| (outcome.text(), outcome.needs_attention()));
        let name: SharedString = row.name().into();
        let second: SharedString = match (&row.entry.note, &outcome) {
            (_, Some((text, _))) => text.clone().into(),
            (Some(note), None) => note.clone().into(),
            (None, None) => home_relative(&path),
        };
        let attention = outcome.is_some_and(|(_, attention)| attention);
        let (favorite, arranged) = (row.entry.favorite, section != Section::Recent);
        let forget = Target::outside(Object::Project(path.clone()));
        let is_selected = self.selected.contains(&path);
        let selected = &self.selected_repositories;
        let (dragged, shadow) = if is_selected && selected.len() > 1 {
            let count = t!("desktop.home.selected", count = selected.len());
            (selected.clone(), count.into())
        } else {
            (Rc::from([path.clone()]), name.clone())
        };
        // Rows of the recent list keep the names they always had
        let id = match section {
            Section::Recent => ("recent", ix).into(),
            _ => gpui_kit::ElementId::from(SharedString::from(format!(
                "{}:{}",
                section.key(),
                path.display()
            ))),
        };
        let mut badges = Vec::new();
        if missing {
            badges.push(badge(t!("desktop.home.missing"), theme.danger));
        }
        match glance {
            Some(glance) => badges.extend(self.render_badges(glance, cx)),
            None if row.dirty => badges.push(badge(t!("app.home.unsaved"), theme.warning)),
            None => {}
        }
        let distance = glance.map_or((0, 0), |glance| (glance.ahead, glance.behind));
        let family = self.families.get(&path);
        let is_open = is_open(&path, family.map_or(&path, |family| &family.own), cx);
        let row = self
            .row_frame(id, place, name.clone(), cx)
            .py_2()
            .child(tile(&name, missing, cx))
            .child(
                v_flex()
                    .flex_grow(1.)
                    .flex_shrink(1.)
                    .flex_basis(rems(NAME_WIDTH))
                    .min_w_0()
                    .child(name_line(name, false, is_open, cx).children(worktrees))
                    .child(second_line(second, attention, cx)),
            )
            .child(render_branch(branch, distance, cx))
            .child(state_column(badges))
            .children(row_buttons(&path, favorite, cx))
            // Taking an arranged one off the page loses more, so that is only in its menu. The place stays free, so that
            // the columns of all sections are in line
            .child(div().flex_none().size_5().when(!arranged, |this| {
                this.child(
                    common::icon_button("forget", IconName::Close, t!("app.home.forget"))
                        .xsmall()
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            perform(&registry::FORGET_PROJECT, Some(forget.clone()), window, cx);
                        }),
                )
            }))
            .on_drag(DraggedProjects(dragged), move |_, _, _, cx| {
                cx.new(|_| common::DragImage(shadow.clone()))
            });
        Self::with_menu(row, cx)
    }

    fn render_badges(&self, glance: &Glance, cx: &App) -> Vec<AnyElement> {
        let theme = cx.theme();
        let mut badges = Vec::new();
        if glance.conflicts > 0 {
            badges.push(badge(
                t!("desktop.home.conflicts", count = glance.conflicts),
                theme.danger,
            ));
        } else if glance.ongoing.is_some() {
            badges.push(badge(t!("desktop.home.ongoing"), theme.warning));
        }
        if glance.changes > 0 {
            badges.push(badge(
                t!("desktop.home.changes", count = glance.changes),
                theme.warning,
            ));
        }
        badges
    }
}

type RowElement = gpui_kit::base::ObservedElement<gpui_kit::Stateful<gpui_kit::Div>>;

fn worktrees_label(count: usize, unfolded: bool) -> String {
    if unfolded {
        t!("desktop.home.hide_worktrees", count = count)
    } else {
        t!("desktop.home.show_worktrees", count = count)
    }
}

/// Whether a tab of any window shows the repository. `real` is its folder with links resolved.
fn is_open(path: &Path, real: &Path, cx: &App) -> bool {
    let mut tabs = windows::all(cx).iter().flat_map(|window| &window.tabs);
    tabs.any(|tab| tab.path == path || tab.key == path || tab.key == real)
}

/// The name with what holds for the folder whatever is in it.
fn name_line(name: SharedString, locked: bool, is_open: bool, cx: &App) -> gpui_kit::Div {
    let theme = cx.theme();
    let color = theme.muted_foreground;
    h_flex()
        .gap_1p5()
        .child(div().min_w_0().text_sm().truncate().font_medium().child(name))
        .when(is_open, |this| {
            this.child(badge(t!("desktop.home.open_now"), color))
        })
        .when(locked, |this| this.child(badge(t!("app.worktree.locked"), color)))
}

fn second_line(text: SharedString, attention: bool, cx: &App) -> AnyElement {
    div()
        .id("second-line")
        .test_support()
        .aria_label(text.clone())
        .truncate()
        .text_xs()
        .text_color(if attention {
            cx.theme().warning
        } else {
            cx.theme().muted_foreground
        })
        .child(text)
        .into_any_element()
}

fn state_column(badges: Vec<AnyElement>) -> AnyElement {
    h_flex()
        .flex_none()
        .min_w(rems(STATE_WIDTH))
        .gap_1()
        .justify_end()
        .children(badges)
        .into_any_element()
}

/// The buttons every row has, for a terminal and the favorites.
fn row_buttons(path: &Path, favorite: bool, cx: &App) -> [AnyElement; 2] {
    let target = Target::outside(Object::Project(path.to_owned()));
    let star = target.clone();
    let terminal = common::icon_button(
        "row-terminal",
        IconName::SquareTerminal,
        registry::PROJECT_TERMINAL.label(),
    )
    .xsmall()
    .on_click(move |_, window, cx| {
        cx.stop_propagation();
        perform(&registry::PROJECT_TERMINAL, Some(target.clone()), window, cx);
    });
    let icon = if favorite {
        IconName::StarFill
    } else {
        IconName::Star
    };
    let favorite = common::icon_button("favorite", icon, t!("desktop.home.favorite"))
        .xsmall()
        .when(favorite, |this| this.text_color(cx.theme().warning))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            perform(&registry::FAVORITE_PROJECT, Some(star.clone()), window, cx);
        });
    [terminal.into_any_element(), favorite.into_any_element()]
}

/// The branch in a column of its own, with how far it is from the one it tracks.
fn render_branch(branch: Option<String>, (ahead, behind): (u32, u32), cx: &App) -> AnyElement {
    let distance = |id: &'static str, sign: &str, count: u32, label: String| {
        let label = SharedString::from(label);
        div()
            .id(id)
            .test_support()
            .aria_label(label.clone())
            .flex_none()
            .text_color(cx.theme().primary)
            .child(format!("{sign}{count}"))
            .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
    };
    h_flex()
        .flex_grow(1.)
        .flex_shrink(0.)
        .flex_basis(rems(BRANCH_WIDTH))
        .min_w_0()
        .max_w(rems(MAX_BRANCH_WIDTH))
        .gap_1p5()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .when_some(branch, |this, branch| {
            let name = SharedString::from(branch);
            this.child(Icon::new(IconName::GitBranch).xsmall().flex_none())
                .child(
                    div()
                        .id("branch-name")
                        .test_support()
                        .aria_label(name.clone())
                        .min_w_0()
                        .truncate()
                        .child(name.clone())
                        .tooltip(move |window, cx| Tooltip::new(name.clone()).build(window, cx)),
                )
        })
        .when(ahead > 0, |this| {
            let label = t!("desktop.home.ahead", count = ahead);
            this.child(distance("ahead", "↑", ahead, label))
        })
        .when(behind > 0, |this| {
            let label = t!("desktop.home.behind", count = behind);
            this.child(distance("behind", "↓", behind, label))
        })
        .into_any_element()
}

/// Up to two letters that stand for a repository: the first ones of its words, or of its only word.
fn initials(name: &str) -> String {
    let mut words = name
        .split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty());
    let Some(first) = words.next() else {
        return "?".into();
    };
    let mut letters = first.chars();
    let start = letters.next();
    // Characters of other scripts are wide, and one says as much as two letters
    let is_wide = start.is_some_and(|letter| !letter.is_ascii());
    let second = match words.next() {
        _ if is_wide => None,
        Some(word) => word.chars().next(),
        None => letters.next(),
    };
    start
        .into_iter()
        .chain(second.filter(char::is_ascii))
        .flat_map(char::to_uppercase)
        .collect()
}

/// Makes a repository easy to find again: its letters on a color that stays the same.
fn tile(name: &str, missing: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let color = if missing {
        theme.muted_foreground
    } else {
        common::name_color(name, cx)
    };
    h_flex()
        .size_8()
        .flex_none()
        .justify_center()
        .rounded(theme.radius)
        .bg(surface::lit(color, cx))
        .text_xs()
        .font_semibold()
        .text_color(common::on_color(cx))
        .child(initials(name))
        .into_any_element()
}

fn badge(text: String, color: gpui_kit::Hsla) -> AnyElement {
    div()
        .id(SharedString::from(format!("badge:{text}")))
        .test_support()
        .aria_label(text.clone())
        .flex_none()
        .px_1p5()
        .rounded_full()
        .bg(color.opacity(0.12))
        .text_xs()
        .text_color(color)
        .child(text)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::initials;

    #[test]
    fn letters_stand_for_a_repository() {
        assert_eq!(initials("weather-station"), "WS");
        assert_eq!(initials("KGMusiciOS8"), "KG");
        assert_eq!(initials(".config"), "CO");
        assert_eq!(initials("a"), "A");
        assert_eq!(initials("天气 station"), "天");
        assert_eq!(initials("web-天气"), "W");
        assert_eq!(initials("--"), "?");
        assert_eq!(initials(""), "?");
    }
}
