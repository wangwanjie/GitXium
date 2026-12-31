//! The repositories of the home page: favorites, groups and the recent ones that are not arranged.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
};

use gitxium_core::projects::Glance;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, InteractiveElement as _, IntoElement,
    KeyDownEvent, ListOffset, MouseButton, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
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
        perform, registry,
        target::{Object, Target},
    },
    commands::{arrange, folder_name, rename_group},
    icons::IconName,
    library::{Entry, Library},
    settings::{RecentRepo, settings},
    surface,
    views::{
        common, list,
        selection::{self, Selection},
    },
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
            (Self::Row { place, .. }, Self::Row { place: other, .. }) => place == other,
            _ => false,
        }
    }
}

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

    fn matches(&self, words: &[String]) -> bool {
        let text = format!(
            "{} {} {} {}",
            self.name(),
            self.entry.path.display(),
            self.entry.note.as_deref().unwrap_or_default(),
            self.entry.group.as_deref().unwrap_or_default()
        )
        .to_lowercase();
        words.iter().all(|word| text.contains(word.as_str()))
    }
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
    fn paths(&self, cx: &App) -> Vec<PathBuf> {
        let settings = settings(cx);
        let mut seen = HashSet::new();
        sections(&settings.desktop.library, &settings.recent)
            .into_iter()
            .flat_map(|(_, rows)| rows)
            .map(|row| row.entry.path)
            .filter(|path| seen.insert(path.clone()))
            .collect()
    }

    /// Asks how the listed repositories stand. For when the page comes into view.
    pub fn look(&mut self, cx: &mut Context<Self>) {
        let paths = self.paths(cx);
        self.overviews
            .update(cx, |overviews, cx| overviews.refresh(paths, cx));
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
        let all = sections(library, &settings.recent);
        let nothing = all.iter().all(|(_, rows)| rows.is_empty());
        let mut lines = Vec::new();
        for (section, mut rows) in all {
            let total = rows.len();
            rows.retain(|row| row.matches(&words));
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
                paths: rows.iter().map(|row| row.entry.path.clone()).collect(),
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
            lines.extend(rows.into_iter().enumerate().map(|(ix, row)| Line::Row {
                place: Place {
                    section: section.clone(),
                    path: row.entry.path.clone(),
                },
                ix,
                row,
            }));
        }
        self.places = lines
            .iter()
            .filter_map(|line| match line {
                Line::Row { place, .. } => Some(place.clone()),
                _ => None,
            })
            .collect();
        self.show_lines(lines);
        self.selected.prune(&self.places);
        self.selection_changed(cx);
    }

    /// Exchanges the lines. The one at the top of the window stays there if it is still on the page.
    fn show_lines(&mut self, lines: Vec<Line>) {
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
        if let Some(first) = self.places.first() {
            cx.emit(HomeEvent::Open(first.path.clone()));
        }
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
        let is_cursor = |line: &Line| matches!(line, Line::Row { place, .. } if Some(place) == cursor);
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
    fn menu(&self, menu: PopupMenu, cx: &App) -> PopupMenu {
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
        let is_offered = |command: &registry::Command| {
            let moves = *command == registry::RAISE_PROJECT || *command == registry::LOWER_PROJECT;
            (!several || command.takes_several()) && (!moves || is_arranged)
        };
        MENU.iter().enumerate().fold(menu, |menu, (ix, commands)| {
            let menu = if ix > 0 { menu.separator() } else { menu };
            let offered = commands.iter().filter(|command| is_offered(command));
            offered.fold(menu, |menu, command| menu.item(item(command, &target, cx)))
        })
    }

    /// Opens or closes all groups. A search shows them open whatever they are, so there is nothing to see then.
    fn fold_button(&self, collapse: bool, cx: &App) -> Button {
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
            .on_click(move |_, _, cx| arrange(cx, |library| library.set_all_collapsed(collapse)))
    }

    /// Stays above the repositories while they are scrolled.
    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_running = self.updating.is_running();
        let has_groups = !settings(cx).desktop.library.groups.is_empty();
        let count = self.paths(cx).len();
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
            gpui_kit::list(self.scroll.clone(), move |ix, _, cx| {
                view.update(cx, |this, cx| this.render_line(ix, cx))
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
                if let Some(object) = this.selection() {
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
                    .child(content)
                    .child(Scrollbar::vertical(&self.scroll)),
            )
            .into_any_element()
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let lines = self.lines.clone();
        let content = match lines.get(ix) {
            Some(Line::Head {
                section,
                paths,
                total,
                collapsed,
            }) => {
                let head = self.render_head(section, paths, *total, *collapsed, cx);
                div().when(ix > 0, |this| this.pt_4()).child(head)
            }
            Some(Line::Row {
                place,
                ix: number,
                row,
            }) => div()
                .relative()
                .pt_1()
                .when(self.is_drop_target(&place.section), |this| {
                    this.bg(cx.theme().drop_target)
                })
                .when(place.section.is_group(), |this| this.pl(rems(INDENT)))
                .child(self.render_row(place, *number, row, cx))
                .children(self.render_drop_mark(ix, cx)),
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
        div()
            .w_full()
            .px_3()
            .when(is_last, |this| this.pb_6())
            .child(content)
            .into_any_element()
    }

    fn render_head(
        &self,
        section: &Section,
        paths: &[PathBuf],
        total: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let title: SharedString = section.title().into();
        let highlight = theme.drop_target;
        let head = h_flex()
            .id(SharedString::from(format!("head:{}", section.key())))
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
        head.hover(|this| this.bg(cx.theme().list_hover))
            .child(
                Icon::new(if collapsed {
                    IconName::ChevronRight
                } else {
                    IconName::ChevronDown
                })
                .xsmall(),
            )
            .child(div().min_w_0().truncate().child(title))
            .child(count)
            .child(div().flex_1())
            .children(update)
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                arrange(cx, |library| library.toggle_group(&toggled));
            })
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

    fn render_row(&self, place: &Place, ix: usize, row: &Row, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let Place { section, path } = place.clone();
        let target = Target::outside(Object::Project(path.clone()));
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
        let (shell, star, forget) = (target.clone(), target.clone(), target);
        let is_selected = self.selected.contains(&path);
        let is_current = self.selected.cursor() == Some(place);
        let (dragged, shadow) = if is_selected && self.selected_paths.len() > 1 {
            let count = t!("desktop.home.selected", count = self.selected_paths.len());
            (self.selected_paths.clone(), count.into())
        } else {
            (Rc::from([path.clone()]), name.clone())
        };
        let (clicked, pressed) = (place.clone(), place.clone());
        let owner = cx.entity().downgrade();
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
        h_flex()
            .id(id)
            .test_support()
            .role(gpui_kit::Role::ListItem)
            .aria_label(name.clone())
            .aria_selected(is_selected)
            .relative()
            .px_3()
            .py_2()
            .gap_3()
            .rounded(theme.radius)
            .when(is_selected, |this| this.bg(common::selection(cx)))
            .when(!is_selected, |this| this.hover(|this| this.bg(theme.list_hover)))
            .when(is_current, |this| this.child(self.anchor.mark()))
            .child(tile(&name, missing, cx))
            .child(
                v_flex()
                    .flex_grow(1.)
                    .flex_shrink(1.)
                    .flex_basis(rems(NAME_WIDTH))
                    .min_w_0()
                    .child(div().text_sm().truncate().font_medium().child(name))
                    .child(
                        div()
                            .id("second-line")
                            .test_support()
                            .aria_label(second.clone())
                            .truncate()
                            .text_xs()
                            .text_color(if attention {
                                theme.warning
                            } else {
                                theme.muted_foreground
                            })
                            .child(second),
                    ),
            )
            .child(render_branch(branch, glance, cx))
            .child(
                h_flex()
                    .flex_none()
                    .min_w(rems(STATE_WIDTH))
                    .gap_1()
                    .justify_end()
                    .children(badges),
            )
            .child(
                common::icon_button(
                    "row-terminal",
                    IconName::SquareTerminal,
                    registry::PROJECT_TERMINAL.label(),
                )
                .xsmall()
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    perform(&registry::PROJECT_TERMINAL, Some(shell.clone()), window, cx);
                }),
            )
            .child(
                common::icon_button(
                    "favorite",
                    if favorite {
                        IconName::StarFill
                    } else {
                        IconName::Star
                    },
                    t!("desktop.home.favorite"),
                )
                .xsmall()
                .when(favorite, |this| this.text_color(theme.warning))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    perform(&registry::FAVORITE_PROJECT, Some(star.clone()), window, cx);
                }),
            )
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
            .on_drag(DraggedProjects(dragged), move |_, _, _, cx| {
                cx.new(|_| common::DragImage(shadow.clone()))
            })
            .context_menu(move |menu, _, cx| match owner.upgrade() {
                Some(owner) => owner.read(cx).menu(menu, cx),
                None => menu,
            })
            .into_any_element()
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

/// The branch in a column of its own, with how far it is from the one it tracks.
fn render_branch(branch: Option<String>, glance: Option<&Glance>, cx: &App) -> AnyElement {
    let (ahead, behind) = glance.map_or((0, 0), |glance| (glance.ahead, glance.behind));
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
