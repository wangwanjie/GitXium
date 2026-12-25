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
    KeyDownEvent, MouseButton, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
    component::{
        ActiveTheme as _, Icon, Sizable as _, StyledExt as _,
        button::Button,
        h_flex,
        input::{self, Input},
        menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem, ShowContextMenu},
        v_flex,
    },
    div,
    prelude::FluentBuilder as _,
    rems,
};

use super::{Home, HomeEvent, home_relative};
use crate::{
    actions::{
        Activate, Dismiss, ExtendNext, ExtendPrevious, InvertSelection, LIST_CONTEXT, SelectAllRows,
        SelectNext, SelectPrevious, item,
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
    &[&registry::REVEAL_PROJECT, &registry::COPY_PROJECT_PATH],
    &[&registry::FORGET_PROJECT],
];

/// What is being dragged: all selected repositories, or the one under the pointer.
#[derive(Clone)]
struct DraggedProjects(Rc<[PathBuf]>);

#[derive(Clone)]
struct DraggedGroup(String);

/// Follows the mouse.
struct Shadow(SharedString);

impl Render for Shadow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div()
            .px_3()
            .py_1()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.drag_border)
            .bg(theme.popover)
            .text_color(theme.popover_foreground)
            .text_sm()
            .child(self.0.clone())
    }
}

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

/// A section as it is shown.
struct Shown {
    section: Section,
    /// Those that match the filter.
    rows: Vec<Row>,
    total: usize,
    /// Only the heading is shown.
    collapsed: bool,
}

struct Row {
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
        let mut paths = Vec::new();
        for (_, rows) in sections(&settings.desktop.library, &settings.recent) {
            for row in rows {
                if !paths.contains(&row.entry.path) {
                    paths.push(row.entry.path);
                }
            }
        }
        paths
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

    /// The sections with what the filter leaves of them.
    fn shown(&self, cx: &App) -> Vec<Shown> {
        let settings = settings(cx);
        let library = &settings.desktop.library;
        let words = self.words(cx);
        let all = sections(library, &settings.recent);
        let is_empty = all.iter().all(|(_, rows)| rows.is_empty());
        all.into_iter()
            .filter_map(|(section, mut rows)| {
                let total = rows.len();
                rows.retain(|row| row.matches(&words));
                let hidden = match section {
                    // An empty group is still a place to drop something on
                    Section::Group(_) => !words.is_empty() && rows.is_empty(),
                    Section::Favorites => rows.is_empty(),
                    Section::Recent => rows.is_empty() && !is_empty,
                };
                let collapsed = words.is_empty()
                    && matches!(&section, Section::Group(name) if library.is_collapsed(name));
                (!hidden).then_some(Shown {
                    section,
                    rows,
                    total,
                    collapsed,
                })
            })
            .collect()
    }

    /// The rows on the page from top to bottom.
    fn places(&self, cx: &App) -> Vec<Place> {
        let shown = self.shown(cx).into_iter().filter(|shown| !shown.collapsed);
        shown
            .flat_map(|Shown { section, rows, .. }| {
                rows.into_iter().map(move |row| Place {
                    section: section.clone(),
                    path: row.entry.path,
                })
            })
            .collect()
    }

    /// The selected repositories, each once, in the order they are shown.
    fn selected_paths(&self, cx: &App) -> Vec<PathBuf> {
        if self.selected.is_empty() {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        self.places(cx)
            .into_iter()
            .map(|place| place.path)
            .filter(|path| self.selected.contains(path) && seen.insert(path.clone()))
            .collect()
    }

    /// What a command acts on that is not started from a menu.
    pub fn selection(&self, cx: &App) -> Option<Object> {
        Object::of_projects(self.selected_paths(cx))
    }

    /// Gives the keyboard to the list.
    pub fn focus_list(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    /// Changes the selection with the rows on the page at hand.
    fn select(&mut self, edit: impl FnOnce(&mut Selection<Place>, &[Place]), cx: &mut Context<Self>) {
        let places = self.places(cx);
        edit(&mut self.selected, &places);
        self.selection_changed(cx);
    }

    fn selection_changed(&self, cx: &mut Context<Self>) {
        cx.emit(HomeEvent::Selected);
        cx.notify();
    }

    pub(super) fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.selected.clear() {
            self.selection_changed(cx);
        }
    }

    /// Lets go of what is not on the page any more.
    pub(super) fn prune(&mut self, cx: &mut Context<Self>) {
        if self.selected.prune(&self.places(cx)) {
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
        let places = self.places(cx);
        self.selected.click(place, modifiers, || places, cx);
        self.selection_changed(cx);
        if opens {
            cx.emit(HomeEvent::Open(path));
        }
    }

    fn step(&mut self, forward: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Away from a button in some row, which would keep Enter
        self.focus.focus(window, cx);
        self.select(|selected, places| selected.step(forward, extend, places), cx);
        self.anchor.reveal(&self.scroll);
    }

    /// Commands for all selected repositories.
    fn menu(&self, menu: PopupMenu, cx: &App) -> PopupMenu {
        let Some(object) = self.selection(cx) else {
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

    pub(super) fn render_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let filtered = !self.words(cx).is_empty();
        let selected: Rc<[PathBuf]> = self.selected_paths(cx).into();
        let parts: Vec<_> = self
            .shown(cx)
            .into_iter()
            .map(|shown| self.render_section(shown, filtered, &selected, cx))
            .collect();
        let is_running = self.updating.is_running();
        v_flex()
            // The rows carry their own padding for the hover color
            .mx(rems(-0.75))
            .gap_4()
            .child(
                h_flex()
                    // Only the empty space of the page clears the selection
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .px_3()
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
                    .child(
                        Button::new("home-scan")
                            .small()
                            .icon(Icon::new(IconName::FolderSearch))
                            .label(t!("desktop.home.scan_short"))
                            .on_click(|_, window, cx| perform(&registry::SCAN_FOLDER, None, window, cx)),
                    )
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
                    }),
            )
            .child(self.render_rows(parts, cx))
            .into_any_element()
    }

    /// What has the keyboard. The filter is outside, so that letters stay text there.
    fn render_rows(&self, parts: Vec<AnyElement>, cx: &mut Context<Self>) -> AnyElement {
        v_flex()
            .id("home-list")
            .test_support()
            .gap_4()
            .track_focus(&self.focus)
            .key_context(LIST_CONTEXT)
            .role(gpui_kit::Role::List)
            .aria_label(t!("desktop.home.list"))
            .on_action(cx.listener(|this, _: &SelectNext, window, cx| this.step(true, false, window, cx)))
            .on_action(
                cx.listener(|this, _: &SelectPrevious, window, cx| this.step(false, false, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ExtendNext, window, cx| this.step(true, true, window, cx)))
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
                    && let Some(object) = this.selection(cx)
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
                    this.anchor.reveal(&this.scroll);
                    this.anchor.open_menu(window, cx);
                }
            }))
            .children(parts)
            .into_any_element()
    }

    fn render_section(
        &self,
        shown: Shown,
        filtered: bool,
        selected: &Rc<[PathBuf]>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Shown {
            section,
            rows,
            total,
            collapsed,
        } = shown;
        let head = self.render_head(&section, &rows, total, collapsed, cx);
        let is_empty = rows.is_empty();
        let rows: Vec<AnyElement> = if collapsed {
            Vec::new()
        } else {
            rows.iter()
                .enumerate()
                .map(|(ix, row)| self.render_row(&section, ix, row, selected, cx))
                .collect()
        };
        let hint = match &section {
            Section::Group(_) => t!("desktop.home.empty_group"),
            _ if filtered => t!("desktop.home.nothing_found"),
            _ => t!("app.home.no_recent"),
        };
        v_flex()
            .gap_1()
            .child(head)
            .when(is_empty && !collapsed, |this| {
                this.child(
                    div()
                        .px_3()
                        .py_2()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                )
            })
            .children(rows)
            .into_any_element()
    }

    fn render_head(
        &self,
        section: &Section,
        rows: &[Row],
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
        let update = (*section != Section::Recent && !rows.is_empty()).then(|| {
            let paths: Vec<PathBuf> = rows.iter().map(|row| row.entry.path.clone()).collect();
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
                cx.new(|_| Shadow(shadow.clone()))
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
            })
            .into_any_element()
    }

    fn render_row(
        &self,
        section: &Section,
        ix: usize,
        row: &Row,
        selected: &Rc<[PathBuf]>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let path = row.entry.path.clone();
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
        let (favorite, arranged) = (row.entry.favorite, *section != Section::Recent);
        let (star, forget) = (target.clone(), target);
        let place = Place {
            section: section.clone(),
            path: path.clone(),
        };
        let is_selected = self.selected.contains(&path);
        let is_current = self.selected.cursor() == Some(&place);
        let (dragged, shadow) = if is_selected && selected.len() > 1 {
            let count = t!("desktop.home.selected", count = selected.len());
            (selected.clone(), count.into())
        } else {
            (Rc::from([path.clone()]), name.clone())
        };
        let (clicked, pressed) = (place.clone(), place);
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
                cx.new(|_| Shadow(shadow.clone()))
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
