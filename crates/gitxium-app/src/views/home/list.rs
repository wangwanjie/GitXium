//! The repositories of the home page: favorites, groups and the recent ones that are not arranged.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
};

use gitxium_core::projects::Glance;
use gitxium_i18n::t;
use gpui_kit::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Focusable as _, InteractiveElement as _,
    IntoElement, KeyDownEvent, ListOffset, MouseButton, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        input::{self, Input},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem, ShowContextMenu},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    px, rems,
};

use super::{Home, HomeEvent, home_relative, sourcetree};
use crate::{
    actions::{
        Activate, Dismiss, ExtendFirst, ExtendLast, ExtendNext, ExtendPrevious, InvertSelection,
        LIST_CONTEXT, SelectAllRows, SelectFirst, SelectLast, SelectNext, SelectPrevious, item,
        keymap::is_repeat,
        perform, registry,
        target::{Object, Target},
    },
    commands::{arrange, folder_name, rename_group},
    icons::IconName,
    library::{Entry, Library},
    settings::{RecentRepo, settings},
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
const ROW_HEIGHT: f32 = 56.;
/// How far the content of a group is set in: its icons begin where the name of the group does.
const INDENT: f32 = 1.25;

/// What is being dragged: all selected repositories, or the one under the pointer.
#[derive(Clone)]
struct DraggedProjects(Rc<[PathBuf]>);

#[derive(Clone)]
struct DraggedGroup(String);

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

    /// Puts repositories in front of another one of this section.
    fn take(&self, library: &mut Library, paths: &[PathBuf], before: &Path) {
        match self {
            Self::Group(name) => library.place(paths, Some(name), Some(before)),
            Self::Favorites => library.place_favorites(paths, Some(before)),
            // The order there is that of last use
            Self::Recent => {}
        }
    }
}

/// A row on the page. The repository is what counts for the selection, as a favorite may be in a group as well.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Place {
    section: Section,
    path: PathBuf,
}

impl selection::Row for Place {
    type Id = PathBuf;

    fn id(&self) -> &PathBuf {
        &self.path
    }
}

/// A line of the page. Only those on screen are laid out, so a long list costs no more than a short one.
pub(super) enum Line {
    /// Everything above the repositories.
    Top,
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
            (Self::Top, Self::Top) => true,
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
    fn name(&self) -> String {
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
fn sections(library: &Library, recent: &[RecentRepo]) -> Vec<(Section, Vec<Row>)> {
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
        let mut lines = vec![Line::Top];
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
        self.show_lines(lines, cx);
        self.selected.prune(&self.places);
        self.selection_changed(cx);
    }

    /// Exchanges the lines. The one at the top of the window stays there if it is still on the page.
    fn show_lines(&mut self, lines: Vec<Line>, cx: &App) {
        let mut top = self.scroll.logical_scroll_top();
        if let Some(line) = self.lines.get(top.item_ix)
            && let Some(ix) = lines.iter().position(|new| new.is_same(line))
        {
            top.item_ix = ix;
        }
        // Keeps the scroll bar steady until each line has been measured
        self.scroll.reset_with_uniform_height(lines.len(), px(ROW_HEIGHT));
        // Stays in place while somebody types, even if it is scrolled away
        let filter = self.filter.read(cx).focus_handle(cx);
        self.scroll.splice_focusable(0..1, [Some(filter)]);
        self.scroll.scroll_to(top);
        self.lines = lines.into();
    }

    /// What a command acts on that is not started from a menu.
    pub fn selection(&self) -> Option<Object> {
        Object::of_projects(self.selected_paths.to_vec())
    }

    /// Gives the keyboard to the filter, from which the arrow leads to the rows and Enter opens what was found.
    pub fn focus_filter(&self, window: &mut Window, cx: &mut Context<Self>) {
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
        self.focus.focus(window, cx);
    }

    /// Changes the selection with the rows on the page at hand.
    fn select(&mut self, edit: impl FnOnce(&mut Selection<Place>, &[Place]), cx: &mut Context<Self>) {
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

    pub(super) fn render_filter(&self, cx: &mut Context<Self>) -> AnyElement {
        let is_running = self.updating.is_running();
        let has_groups = !settings(cx).desktop.library.groups.is_empty();
        h_flex()
            // Only the empty space of the page clears the selection
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .gap_2()
            .child(
                div()
                    .flex_1()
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
                            .cleanable(true),
                    ),
            )
            .when(has_groups, |this| {
                this.child(self.fold_button(false, cx))
                    .child(self.fold_button(true, cx))
            })
            .child(
                Button::new("home-scan")
                    .small()
                    .icon(Icon::new(IconName::FolderSearch))
                    .label(t!("desktop.home.scan_short"))
                    .on_click(|_, window, cx| perform(&registry::SCAN_FOLDER, None, window, cx)),
            )
            .when(sourcetree::is_offered(), |this| {
                this.child(
                    Button::new("home-import")
                        .small()
                        .icon(Icon::new(IconName::FolderTree))
                        .label(t!("import.short"))
                        .on_click(|_, window, cx| perform(&registry::IMPORT_SOURCETREE, None, window, cx)),
                )
            })
            .child(
                Button::new("home-new-group")
                    .small()
                    .icon(Icon::new(IconName::FolderPlus))
                    .label(t!("desktop.home.new_group_short"))
                    .on_click(|_, window, cx| perform(&registry::NEW_GROUP, None, window, cx)),
            )
            .when(is_running, |this| {
                this.child(
                    Button::new("stop-updating")
                        .small()
                        .label(t!("desktop.update.stop"))
                        .on_click(cx.listener(|this, _, _, cx| this.stop_updating(cx))),
                )
            })
            .into_any_element()
    }

    /// The whole page, which has the keyboard. Text typed into the filter is left alone by the keys of lists.
    pub(super) fn render_lines(&self, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity();
        let lines = gpui_kit::list(self.scroll.clone(), move |ix, _, cx| {
            view.update(cx, |this, cx| this.render_line(ix, cx))
        });
        div()
            .id("home-list")
            .test_support()
            .size_full()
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
            .child(lines.size_full())
            .into_any_element()
    }

    fn render_line(&self, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let lines = self.lines.clone();
        let content = match lines.get(ix) {
            Some(Line::Top) => {
                return centered(div().px_6().pt_10().child(self.render_top(cx)));
            }
            Some(Line::Head {
                section,
                paths,
                total,
                collapsed,
            }) => {
                let head = self.render_head(section, paths, *total, *collapsed, cx);
                div().pt_4().child(head)
            }
            Some(Line::Row { place, ix, row }) => div()
                .pt_1()
                .when(place.section.is_group(), |this| this.pl(rems(INDENT)))
                .child(self.render_row(place, *ix, row, cx)),
            Some(Line::Empty { section, filtered }) => {
                let hint = match section {
                    Section::Group(_) => t!("desktop.home.empty_group"),
                    _ if *filtered => t!("desktop.home.nothing_found"),
                    _ => t!("app.home.no_recent"),
                };
                div()
                    .px_3()
                    .when(section.is_group(), |this| this.ml(rems(INDENT)))
                    .py_2()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(hint)
            }
            None => return div().into_any_element(),
        };
        let is_last = ix + 1 == lines.len();
        // The rows carry their own padding for the hover color
        centered(div().px_3().when(is_last, |this| this.pb_10()).child(content))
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
        let title: SharedString = match section {
            Section::Favorites => t!("desktop.home.favorites").into(),
            Section::Group(name) => name.clone().into(),
            Section::Recent => t!("app.home.recent").into(),
        };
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
            .text_color(theme.muted_foreground);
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
        let (toggled, dropped, moved, menu) = (name.clone(), name.clone(), name.clone(), name.clone());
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
            .drag_over::<DraggedProjects>(move |style, _, _, _| style.bg(highlight))
            .drag_over::<DraggedGroup>(move |style, _, _, _| style.bg(highlight))
            .on_drop(move |dragged: &DraggedProjects, _, cx| {
                arrange(cx, |library| library.place(&dragged.0, Some(&dropped), None));
            })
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
        let highlight = theme.drop_target;
        let (into, before) = (section.clone(), path.clone());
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
            .child(Icon::new(IconName::FolderGit2).text_color(theme.muted_foreground))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(div().min_w_0().truncate().font_medium().child(name))
                            .when_some(branch, |this, branch| {
                                this.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(branch),
                                )
                            }),
                    )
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
            .children(badges)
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
            // Taking an arranged one off the page loses more, so that is only in its menu
            .when(!arranged, |this| {
                this.child(
                    common::icon_button("forget", IconName::Close, t!("app.home.forget"))
                        .xsmall()
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            perform(&registry::FORGET_PROJECT, Some(forget.clone()), window, cx);
                        }),
                )
            })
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
            .when(arranged, |this| {
                this.drag_over::<DraggedProjects>(move |style, _, _, _| style.bg(highlight))
                    .on_drop(move |dragged: &DraggedProjects, _, cx| {
                        arrange(cx, |library| into.take(library, &dragged.0, &before));
                    })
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
        if glance.ahead > 0 {
            badges.push(badge(
                t!("desktop.home.ahead", count = glance.ahead),
                theme.primary,
            ));
        }
        if glance.behind > 0 {
            badges.push(badge(
                t!("desktop.home.behind", count = glance.behind),
                theme.primary,
            ));
        }
        badges
    }
}

/// Puts a line into the middle of the page, where everything is.
fn centered(content: gpui_kit::Div) -> AnyElement {
    h_flex()
        .w_full()
        .justify_center()
        .child(content.w_full().max_w(rems(52.)))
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
